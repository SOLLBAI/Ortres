#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 947–1450 (#2419): the adapter,
//! the session state every part shares, its event queue, and the background shells.
//!
//! The TS closures of `openSession` become methods of [`CursorSession`]. Locks are taken turn
//! first, then session, and never held across an await; code that holds the session lock reads
//! only a turn's atomics.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use super::native_thread_id::{CursorModelRejection, CursorModelUnavailableError};
use super::resolve_user_message::CursorSessionRuntime;
use super::{ProviderSessionInput, cursor_provider_capabilities_v2, provider_session};
use crate::adapter_event::{
    AppThreadCreated, CommandOutputDelta, MessageUpdated, NodeUpdated, PlanUpdated,
    ProviderAdapterV2Event, ProviderSessionUpdated, ProviderThreadUpdated, ProviderTurnUpdated,
    SubagentUpdated, TurnItemUpdated,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::cursor_models::CursorSdkModel;
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2TurnInput,
};
use crate::provider_core::selection_transition::turn_scoped_selection_transition;
use crate::provider_core::server_library_assets::{LibraryMcpServer, read_library_mcp_selection};
use crate::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2EventStream,
    ProviderAdapterV2SessionRuntime, ProviderSelectionTransitionInput,
    ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, ProviderContinuationRequest, ProviderContinuationRequests,
};
use crate::provider_cursor::server_cursor_agent_sdk::{
    CURSOR_PROVIDER, CursorAgentSdkRun, CursorAgentSdkRunner, CursorAgentSdkRunnerError,
    CursorAgentSdkSession, CursorBackgroundShellEvent,
};
use crate::provider_cursor::server_transport_failure::CursorTransportFailure;
use crate::provider_cursor::server_workspace_mcp_servers::cursor_workspace_mcp_servers;
use crate::provider_failure::{encode_uri_component, turn_item_from_provider_item};
use crate::runtime_instructions::{
    t3_code_device_tool_instructions, t3_code_orchestration_instructions,
};
use crate::server_commands::ServerProviderSkill;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_notification::{
    BackgroundWorkReport, NotificationOutcome, background_work_notification,
};

/// `CursorProjectionTarget`.
#[derive(Debug, Clone)]
pub struct CursorProjectionTarget {
    pub thread_id: String,
    pub run_id: Option<String>,
    pub root_node_id: String,
    pub parent_node_id: String,
    pub provider_thread_id: Option<String>,
    pub provider_turn_id: Option<String>,
}

/// Cursor results can omit output; retain more streamed fallback than the persisted tail.
/// Counted in UTF-16 units, as JavaScript does.
pub const MAX_CURSOR_STREAMED_OUTPUT_CHARS: usize = 256 * 1024;

/// After a turn ends, a retryable stream error can make Cursor's SDK resume from an older
/// checkpoint inside the same run. When those resumes save nothing, it ends with either retry
/// limit even though the answer was already delivered.
pub const CURSOR_POST_TURN_RETRY_ERRORS: [&str; 2] = [
    "Agent turn stopped after repeated resume attempts made no progress",
    "Connection failed repeatedly",
];

pub const CURSOR_BACKGROUND_WAIT_INSTRUCTIONS: &str = "To wait for a background shell you started (tests, a build), call `t3_background_wait` with its shell ID or pid before you end your turn. It returns at once, and T3 wakes you when the shell exits. Do not mark work you leave running, or PRs.";

pub const BACKGROUND_SHELL_DETAIL_COMMAND_MAX_LENGTH: usize = 200;

/// How long an interrupted run has to settle before the turn is ended without it.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);

/// A JavaScript `Map` with string keys: iteration follows insertion.
#[derive(Debug, Clone)]
pub struct InsertionMap<V> {
    entries: Vec<(String, V)>,
}

impl<V> Default for InsertionMap<V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<V> InsertionMap<V> {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.iter().find(|(name, _)| *name == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// Replaces the value in place when the key exists.
    pub fn insert(&mut self, key: &str, value: V) {
        match self.get_mut(key) {
            Some(current) => *current = value,
            None => self.entries.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.entries.iter().position(|(name, _)| name == key)?;
        Some(self.entries.remove(index).1)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&str, &V)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut V> {
        self.entries.iter_mut().map(|(_, value)| value)
    }

    /// Empties the map and returns its values.
    pub fn take_values(&mut self) -> Vec<V> {
        std::mem::take(&mut self.entries)
            .into_iter()
            .map(|(_, value)| value)
            .collect()
    }
}

/// `ActiveCursorToolCall`.
#[derive(Debug, Clone)]
pub struct ActiveCursorToolCall {
    pub call_id: String,
    pub tool_call: Value,
    pub target: CursorProjectionTarget,
    pub ordinal: u64,
    pub started_at: String,
    pub streamed_output: String,
    /// The UTF-16 length of `streamed_output`.
    pub streamed_output_length: usize,
}

/// `ActiveCursorSubagent`.
#[derive(Debug)]
pub struct ActiveCursorSubagent {
    pub task: Value,
    pub tool_call: Value,
    pub call_id: String,
    pub child_thread_id: String,
    pub child_root_node_id: String,
    pub turn_item_id: String,
    pub turn_item_ordinal: u64,
    pub next_child_ordinal: u64,
    pub result_projected: bool,
    /// Nested tools and text Cursor streamed live; the completion transcript fills in only the
    /// rest.
    pub live_tool_call_ids: HashSet<String>,
    pub streamed_assistant_text: String,
    pub tools: InsertionMap<ActiveCursorToolCall>,
    pub assistant: ActiveCursorTextStream,
    pub reasoning: ActiveCursorTextStream,
}

/// `ActiveCursorTextSegment`.
#[derive(Debug, Clone)]
pub struct ActiveCursorTextSegment {
    pub native_item_id: String,
    pub started_at: String,
    pub ordinal: u64,
    pub text: String,
}

/// `ActiveCursorTextStream`.
#[derive(Debug, Clone, Default)]
pub struct ActiveCursorTextStream {
    pub current: Option<ActiveCursorTextSegment>,
    pub next_segment: u64,
}

/// `ActiveCursorTurn`: what is fixed for the turn, its flags, and its streamed rows.
pub struct ActiveCursorTurn {
    pub input: ProviderAdapterV2TurnInput,
    pub run: Arc<dyn CursorAgentSdkRun>,
    pub run_id: String,
    pub agent_id: String,
    pub provider_turn_id: String,
    pub started_at: String,
    /// `completed`: true once the turn is finalized.
    pub completed: watch::Sender<bool>,
    /// The user text this run sent, before runtime instructions; absent for /compress and resume.
    pub prompt: Option<String>,
    pub message: Value,
    pub runtime_instructions: Option<String>,
    pub session: Arc<dyn CursorAgentSdkSession>,
    /// The run only summarizes the conversation: `/compress`.
    pub summarize: bool,
    /// Whether the conversation was compacted, by this request or by Cursor during the run.
    pub compacted: AtomicBool,
    pub interrupted: AtomicBool,
    pub finalized: AtomicBool,
    /// The agent's latest turn ended and no new work has started since.
    pub turn_ended: AtomicBool,
    pub state: Mutex<ActiveCursorTurnState>,
}

/// The rows of a turn that are still being streamed.
#[derive(Default)]
pub struct ActiveCursorTurnState {
    pub item_ordinals: HashMap<String, u64>,
    pub tools: InsertionMap<ActiveCursorToolCall>,
    pub subagents: InsertionMap<ActiveCursorSubagent>,
    pub assistant: ActiveCursorTextStream,
    pub assistant_reply: CursorTransportFailure,
    pub reasoning: ActiveCursorTextStream,
    /// What Cursor billed for this run, summed over its turn-ended updates.
    pub usage: Option<CursorTurnUsage>,
}

impl ActiveCursorTurn {
    pub fn lock(&self) -> MutexGuard<'_, ActiveCursorTurnState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_finalized(&self) -> bool {
        self.finalized.load(Ordering::SeqCst)
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    pub fn is_compacted(&self) -> bool {
        self.compacted.load(Ordering::SeqCst)
    }

    pub fn has_turn_ended(&self) -> bool {
        self.turn_ended.load(Ordering::SeqCst)
    }

    pub fn provider_thread_id(&self) -> &str {
        id_of(&self.input.provider_thread)
    }
}

/// `CursorTurnUsage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorTurnUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: Option<i64>,
}

impl CursorTurnUsage {
    /// The `usage` of a turn-ended update.
    pub fn from_update(usage: &Value) -> Self {
        let count = |key: &str| usage.get(key).and_then(Value::as_i64);
        Self {
            input_tokens: count("inputTokens").unwrap_or_default(),
            output_tokens: count("outputTokens").unwrap_or_default(),
            cache_read_tokens: count("cacheReadTokens").unwrap_or_default(),
            cache_write_tokens: count("cacheWriteTokens").unwrap_or_default(),
            reasoning_tokens: count("reasoningTokens"),
        }
    }
}

/// `addCursorTurnUsage`.
pub fn add_cursor_turn_usage(
    total: Option<CursorTurnUsage>,
    usage: CursorTurnUsage,
) -> CursorTurnUsage {
    let Some(total) = total else {
        return usage;
    };
    CursorTurnUsage {
        input_tokens: total.input_tokens + usage.input_tokens,
        output_tokens: total.output_tokens + usage.output_tokens,
        cache_read_tokens: total.cache_read_tokens + usage.cache_read_tokens,
        cache_write_tokens: total.cache_write_tokens + usage.cache_write_tokens,
        reasoning_tokens: match (total.reasoning_tokens, usage.reasoning_tokens) {
            (None, None) => None,
            (total, usage) => Some(total.unwrap_or_default() + usage.unwrap_or_default()),
        },
    }
}

/// `cursorBackgroundShellDetail`.
pub fn cursor_background_shell_detail(
    command: &str,
    exit_code: Option<i64>,
    output_path: Option<&str>,
) -> String {
    let clipped = match command
        .char_indices()
        .nth(BACKGROUND_SHELL_DETAIL_COMMAND_MAX_LENGTH)
    {
        Some((end, _)) => format!("{}...", &command[..end]),
        None => command.to_owned(),
    };
    let exit_code = exit_code.map_or_else(String::new, |code| format!(" (exit {code})"));
    let header = format!("Background command completed{exit_code}: {clipped}");
    match output_path {
        None => header,
        Some(path) => format!("{header}\n\nOutput: {path}"),
    }
}

/// `CursorLiveAgent`.
#[derive(Clone)]
pub struct CursorLiveAgent {
    pub native_thread_id: String,
    pub store_cwd: String,
    pub session: Arc<dyn CursorAgentSdkSession>,
}

pub type GetModelsFn = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;
pub type GetSdkModelsFn = Arc<dyn Fn() -> Vec<CursorSdkModel> + Send + Sync>;

/// `CursorAdapterV2Options`.
#[derive(Clone)]
pub struct CursorAdapterV2Options {
    pub instance_id: String,
    pub environment: HashMap<String, String>,
    pub get_models: Option<GetModelsFn>,
    pub get_sdk_models: Option<GetSdkModelsFn>,
}

impl CursorAdapterV2Options {
    pub fn models(&self) -> Vec<Value> {
        self.get_models
            .as_ref()
            .map(|get| get())
            .unwrap_or_default()
    }

    pub fn sdk_models(&self) -> Vec<CursorSdkModel> {
        self.get_sdk_models
            .as_ref()
            .map(|get| get())
            .unwrap_or_default()
    }
}

/// A `ProviderHost` path lookup.
pub type ResolvePathFn<T> = Arc<dyn Fn(&T) -> Option<String> + Send + Sync>;

/// The parts of `ProviderHost` the adapter reads.
#[derive(Clone)]
pub struct CursorProviderHost {
    pub base_dir: String,
    pub resolve_attachment_path: ResolvePathFn<Value>,
    pub resolve_extracted_text_path: Option<ResolvePathFn<str>>,
}

/// The input of `t3OrchestrationPrompt`, without the `leanTools` this adapter never sets.
#[derive(Debug, Clone, Copy)]
pub struct T3OrchestrationPromptInput<'a> {
    pub prompt: &'a str,
    pub has_t3_mcp: bool,
    pub has_device_tools: bool,
    pub orchestration_delivered: bool,
    pub device_instructions_delivered: bool,
    pub provider_instructions: &'a str,
    pub provider_instructions_delivered: bool,
}

/// `t3OrchestrationPrompt` (`packages/provider-core/src/server/orchestrationInstructions.ts`,
/// #1143).
pub type T3OrchestrationPromptFn =
    Arc<dyn Fn(&T3OrchestrationPromptInput<'_>) -> String + Send + Sync>;

/// `t3OrchestrationPrompt` (`orchestrationInstructions.ts`).
pub fn t3_orchestration_prompt(input: &T3OrchestrationPromptInput<'_>) -> String {
    if !input.has_t3_mcp {
        return input.prompt.to_owned();
    }
    let orchestration = t3_code_orchestration_instructions();
    let device = t3_code_device_tool_instructions();
    let mut parts = Vec::new();
    if !input.orchestration_delivered {
        parts.push(orchestration);
        if input.has_device_tools {
            parts.push(device);
        }
    } else if input.has_device_tools && !input.device_instructions_delivered {
        parts.push(device);
    }
    if !input.provider_instructions_delivered {
        parts.push(input.provider_instructions.to_owned());
    }
    if parts.is_empty() {
        return input.prompt.to_owned();
    }
    let instructions: Vec<&str> = parts.iter().map(|part| part.trim()).collect();
    format!(
        "<t3_code_orchestration_instructions>{}</t3_code_orchestration_instructions>\n\n<user_request>\n{}\n</user_request>",
        instructions.join("\n\n"),
        input.prompt
    )
}

/// `cursorWorkspaceMcpServers`, given the cwd, the environment and `includeProject`.
pub type CursorWorkspaceMcpServersFn = Arc<
    dyn Fn(
            String,
            HashMap<String, String>,
            bool,
        ) -> BoxFuture<'static, Result<Map<String, Value>, String>>
        + Send
        + Sync,
>;

/// `Effect.logWarning`.
pub type LogWarningFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The services `makeCursorAdapterV2` takes from its context (`CursorAdapterV2DriverEnv`).
#[derive(Clone)]
pub struct CursorAdapterServices {
    pub runner: Arc<dyn CursorAgentSdkRunner>,
    pub provider_host: CursorProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    pub t3_orchestration_prompt: T3OrchestrationPromptFn,
    pub cursor_workspace_mcp_servers: CursorWorkspaceMcpServersFn,
    /// `HostProcess.Platform`.
    pub platform: String,
    pub interrupt_timeout: Duration,
    pub log_warning: LogWarningFn,
}

impl CursorAdapterServices {
    pub fn new(
        runner: Arc<dyn CursorAgentSdkRunner>,
        provider_host: CursorProviderHost,
        mcp_sessions: McpProviderSessions,
        continuation_requests: ProviderContinuationRequests,
        t3_orchestration_prompt: T3OrchestrationPromptFn,
    ) -> Self {
        Self {
            runner,
            provider_host,
            mcp_sessions,
            continuation_requests,
            t3_orchestration_prompt,
            cursor_workspace_mcp_servers: Arc::new(|cwd, environment, include_project| {
                Box::pin(async move {
                    cursor_workspace_mcp_servers(&cwd, &environment, include_project)
                        .await
                        .map_err(|error| error.to_string())
                })
            }),
            platform: ortres_shared::host_process::platform().to_owned(),
            interrupt_timeout: INTERRUPT_TIMEOUT,
            log_warning: Arc::new(|message, annotations| eprintln!("{message} {annotations}")),
        }
    }
}

/// `idAllocator` (`packages/provider-core/src/server/IdAllocator.ts`), the ids this adapter uses.
pub mod id_allocator {
    use super::*;

    fn join_id(prefix: &str, parts: &[&str]) -> String {
        let mut id = prefix.to_owned();
        for part in parts {
            id.push(':');
            id.push_str(&encode_uri_component(part));
        }
        id
    }

    fn native(prefix: &str, kind: &str, native_id: &str) -> String {
        join_id(prefix, &["provider", CURSOR_PROVIDER, kind, native_id])
    }

    pub fn node(native_item_id: &str) -> String {
        native("node", "native-item", native_item_id)
    }

    pub fn message(native_item_id: &str) -> String {
        native("message", "native-item", native_item_id)
    }

    pub fn turn_item(native_item_id: &str) -> String {
        turn_item_from_provider_item(CURSOR_PROVIDER, native_item_id)
    }

    pub fn provider_turn(native_turn_id: &str) -> String {
        native("provider-turn", "native-turn", native_turn_id)
    }

    pub fn provider_thread(driver: &str, native_thread_id: &str) -> String {
        join_id(
            "provider-thread",
            &["provider", driver, "native-thread", native_thread_id],
        )
    }

    pub fn subagent_thread(native_thread_id: &str) -> String {
        let legacy = native("thread", "native-thread", native_thread_id);
        let digest: String = Sha256::digest(legacy.as_bytes())
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("thread:subagent:{digest}")
    }

    pub fn allocate_plan(thread_id: &str, run_id: &str) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        join_id(
            "plan",
            &[
                "thread",
                thread_id,
                "provider",
                CURSOR_PROVIDER,
                "run",
                run_id,
                &uuid,
            ],
        )
    }
}

pub fn protocol_error(detail: impl Into<String>) -> ProviderAdapterV2Error {
    protocol_error_with(detail, None, None)
}

pub fn protocol_error_with(
    detail: impl Into<String>,
    reason: Option<ProviderAdapterFailureReason>,
    payload: Option<Value>,
) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: CURSOR_PROVIDER.to_owned(),
        detail: detail.into(),
        reason,
        payload: payload.map(Box::new),
        cause: None,
    }
}

pub fn now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    iso_from_epoch_ms(now)
}

pub fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn id_of(value: &Value) -> &str {
    str_field(value, "id").unwrap_or_default()
}

/// `{ ...base, ...patch }`.
pub fn spread(base: &Value, patch: Value) -> Value {
    let mut merged = base.as_object().cloned().unwrap_or_default();
    if let Value::Object(patch) = patch {
        merged.extend(patch);
    }
    Value::Object(merged)
}

/// A native reference of this driver.
pub fn native_ref(native_id: &str, strength: &str) -> Value {
    json!({ "driver": CURSOR_PROVIDER, "nativeId": native_id, "strength": strength })
}

/// What a session operation can fail with before it is wrapped in the adapter's own error.
#[derive(Debug, Clone)]
pub enum CursorFailure {
    Adapter(ProviderAdapterV2Error),
    Runner(CursorAgentSdkRunnerError),
    ModelUnavailable(CursorModelUnavailableError),
}

impl From<ProviderAdapterV2Error> for CursorFailure {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self::Adapter(error)
    }
}

impl From<CursorAgentSdkRunnerError> for CursorFailure {
    fn from(error: CursorAgentSdkRunnerError) -> Self {
        Self::Runner(error)
    }
}

impl From<CursorModelRejection> for CursorFailure {
    fn from(rejection: CursorModelRejection) -> Self {
        match rejection {
            CursorModelRejection::ModelUnavailable(error) => Self::ModelUnavailable(error),
            CursorModelRejection::Runner(error) => Self::Runner(error),
        }
    }
}

/// A runner error as the tagged error TypeScript throws.
pub fn runner_error_cause(error: &CursorAgentSdkRunnerError) -> Value {
    json!({
        "_tag": "CursorAgentSdkRunnerError",
        "method": error.method,
        "cause": error.cause_value.clone().unwrap_or_else(|| json!(error.cause)),
        "message": error.message(),
    })
}

impl CursorFailure {
    /// This failure as the `cause` of the adapter's error.
    pub fn to_cause(&self) -> Value {
        match self {
            Self::Adapter(error) => error.to_cause(),
            Self::Runner(error) => runner_error_cause(error),
            Self::ModelUnavailable(error) => json!({
                "_tag": "CursorModelUnavailableError",
                "model": error.model,
                "cause": error.cause,
                "message": error.to_string(),
            }),
        }
    }
}

/// `events`: the session's one event queue. It never ends while the session lives.
pub struct CursorEventSink {
    sender: mpsc::UnboundedSender<ProviderAdapterV2Event>,
    receiver: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<ProviderAdapterV2Event>>>,
}

impl CursorEventSink {
    fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender,
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
        }
    }

    /// `emitProviderEvent`.
    pub fn emit(&self, event: ProviderAdapterV2Event) {
        let _ = self.sender.send(event);
    }

    /// `Stream.fromEffectRepeat(Queue.take(events))`: several streams share the one queue.
    pub fn stream(&self) -> ProviderAdapterV2EventStream {
        futures::stream::unfold(Arc::clone(&self.receiver), |receiver| async move {
            let event = receiver.lock().await.recv().await?;
            Some((Ok(event), receiver))
        })
        .boxed()
    }

    fn session(&self, provider_session: Value) {
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_session,
            },
        ));
    }

    fn thread(&self, provider_thread: Value, session_scoped: bool) {
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_thread,
                pending_background_work: None,
                session_scoped: session_scoped.then_some(true),
                retained_native_turn_ids: None,
            },
        ));
    }

    pub fn turn(&self, provider_turn: Value) {
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: CURSOR_PROVIDER.to_owned(),
                thread_id: None,
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
    }

    pub fn node(&self, node: Value) {
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: CURSOR_PROVIDER.to_owned(),
            node,
        }));
    }

    pub fn message(&self, message: Value) {
        self.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
            driver: CURSOR_PROVIDER.to_owned(),
            message,
        }));
    }

    pub fn turn_item(&self, turn_item: Value) {
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: CURSOR_PROVIDER.to_owned(),
            turn_item,
            session_scoped: None,
        }));
    }

    pub fn plan(&self, plan: Value) {
        self.emit(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
            driver: CURSOR_PROVIDER.to_owned(),
            plan,
        }));
    }

    pub fn subagent(&self, subagent: Value) {
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: CURSOR_PROVIDER.to_owned(),
            subagent,
        }));
    }

    pub fn app_thread_created(&self, app_thread: Value) {
        self.emit(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
            driver: CURSOR_PROVIDER.to_owned(),
            app_thread,
            create_only: None,
        }));
    }

    pub fn command_output(&self, thread_id: &str, item_id: String, chunk: &str) {
        self.emit(ProviderAdapterV2Event::CommandOutputDelta(
            CommandOutputDelta {
                driver: CURSOR_PROVIDER.to_owned(),
                thread_id: thread_id.to_owned(),
                item_id,
                chunk: chunk.to_owned(),
            },
        ));
    }
}

/// What the native conversation was told since it started or was last compacted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorDelivered {
    pub orchestration: bool,
    pub device: bool,
    pub background_wait: bool,
    pub runtime: Option<String>,
}

/// `told`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorTold {
    pub agent: String,
    pub delivered: CursorDelivered,
}

/// `interruptedPrompt`.
#[derive(Debug, Clone)]
pub struct CursorInterruptedPrompt {
    pub agent: String,
    pub run_id: String,
    pub text: String,
    pub message: Value,
    pub runtime_instructions: Option<String>,
}

/// A background shell the agent left running.
#[derive(Clone)]
pub struct CursorBackgroundShell {
    pub provider_thread_id: String,
    pub run_id: String,
    pub pid: Option<i64>,
    pub command: String,
    pub stop: Arc<dyn Fn() + Send + Sync>,
    pub awaited: bool,
}

/// The `Ref`s and variables of `openSession`.
#[derive(Default)]
pub struct CursorSessionState {
    pub live_agent: Option<CursorLiveAgent>,
    pub told: Option<CursorTold>,
    /// Cursor drops a run cancelled before its first checkpoint, so the next message carries its
    /// prompt.
    pub interrupted_prompt: Option<CursorInterruptedPrompt>,
    /// A native resume's own run may stop before it checkpoints; the request is still in history.
    pub resumed_agent: Option<String>,
    pub warned_unsupported_sandbox: bool,
    pub active_turn: Option<Arc<ActiveCursorTurn>>,
    /// Background shells the agent left running, by the shell id Cursor gave it.
    pub background_shells: InsertionMap<CursorBackgroundShell>,
    /// Runs a Stop ended; a shell they started that is reported only afterwards is stopped too.
    pub stopped_runs: HashSet<String>,
    pub latest_run_id: Option<String>,
    pub published_provider_thread: Option<Value>,
    pub plan_ids: HashMap<String, String>,
    pub startup_phase: Option<String>,
    pub cursor_skills: Option<Arc<HashMap<String, ServerProviderSkill>>>,
    /// The session's scope ended; an agent opened after that is closed again.
    pub closed: bool,
    pub tasks: Vec<AbortHandle>,
}

/// What the closures of `openSession` share.
pub struct CursorSession {
    pub options: CursorAdapterV2Options,
    pub services: CursorAdapterServices,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub api_key: Option<String>,
    pub provider_session: Value,
    pub events: CursorEventSink,
    /// A Stop or rollback bumps this, which drops wakes still queued behind another run.
    pub wake_generation: Arc<AtomicU64>,
    /// Held while a turn starts or the conversation is rolled back.
    pub turn_permit: tokio::sync::Mutex<()>,
    /// Held while the live agent is replaced.
    pub agent_permit: tokio::sync::Mutex<()>,
    pub closing: OnceCell<()>,
    state: Mutex<CursorSessionState>,
}

/// `makeCursorAdapterV2`'s adapter.
pub struct CursorAdapterV2 {
    options: CursorAdapterV2Options,
    services: CursorAdapterServices,
}

/// `makeCursorAdapterV2`.
pub fn make_cursor_adapter_v2(
    options: CursorAdapterV2Options,
    services: CursorAdapterServices,
) -> CursorAdapterV2 {
    CursorAdapterV2 { options, services }
}

impl CursorAdapterV2 {
    /// `openSession`, with the concrete runtime: `close` is the TS scope's end.
    pub fn open_cursor_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Arc<CursorSessionRuntime> {
        let provider_session = provider_session(&ProviderSessionInput {
            provider_session_id: &input.provider_session_id,
            provider_instance_id: &self.options.instance_id,
            cwd: input.runtime_policy.cwd.as_deref(),
            model: &input.model_selection.model,
            now: &now_iso(),
        });
        let api_key = self
            .options
            .environment
            .get("CURSOR_API_KEY")
            .map(|key| js_trim(key).to_owned())
            .filter(|key| !key.is_empty());
        Arc::new(CursorSessionRuntime::new(Arc::new(CursorSession {
            options: self.options.clone(),
            services: self.services.clone(),
            input,
            api_key,
            provider_session,
            events: CursorEventSink::new(),
            wake_generation: Arc::default(),
            turn_permit: tokio::sync::Mutex::new(()),
            agent_permit: tokio::sync::Mutex::new(()),
            closing: OnceCell::new(),
            state: Mutex::default(),
        })))
    }
}

impl ProviderAdapterV2 for CursorAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    fn driver(&self) -> &str {
        CURSOR_PROVIDER
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        Box::pin(async { Ok(cursor_provider_capabilities_v2()) })
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        Box::pin(async {
            serde_json::to_value(turn_scoped_selection_transition())
                .map_err(|error| protocol_error(error.to_string()))
        })
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let runtime: Arc<dyn ProviderAdapterV2SessionRuntime> = self.open_cursor_session(input);
        Box::pin(async move { Ok(runtime) })
    }
}

impl CursorSession {
    pub fn state(&self) -> MutexGuard<'_, CursorSessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Effect.forkIn(sessionScope)`; nothing starts once the session closed.
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Option<JoinHandle<()>> {
        let mut state = self.state();
        if state.closed {
            return None;
        }
        state.tasks.retain(|task| !task.is_finished());
        let handle = tokio::spawn(task);
        state.tasks.push(handle.abort_handle());
        Some(handle)
    }

    pub fn log_warning(&self, message: &str, annotations: Value) {
        (self.services.log_warning)(message, annotations);
    }

    /// `readLibraryServers`.
    pub async fn read_library_servers(&self, thread_id: &str) -> Vec<LibraryMcpServer> {
        let scope =
            self.services
                .mcp_sessions
                .read(thread_id)
                .map(|session| MarketplaceMcpSessionScope {
                    project_id: session.project_id,
                    provider_instance_id: Some(session.provider_instance_id),
                    agent_profile_id: session.agent_profile_id,
                });
        read_library_mcp_selection(&self.services.provider_host.base_dir, scope.as_ref())
            .await
            .servers
    }

    /// `emitStartupPhase`. A phase the SDK reports once `starting` ended is dropped.
    pub fn emit_startup_phase(&self, phase: Option<String>, starting: &AtomicBool) {
        let mut state = self.state();
        if phase.is_none() {
            starting.store(false, Ordering::SeqCst);
        } else if !starting.load(Ordering::SeqCst) {
            return;
        }
        if phase == state.startup_phase {
            return;
        }
        state.startup_phase.clone_from(&phase);
        let mut patch = Map::new();
        if let Some(phase) = phase {
            patch.insert("startupPhase".to_owned(), json!(phase));
        }
        patch.insert("updatedAt".to_owned(), json!(now_iso()));
        self.events
            .session(spread(&self.provider_session, Value::Object(patch)));
    }

    /// `emitProviderThread`.
    pub fn emit_provider_thread(
        &self,
        state: &mut CursorSessionState,
        provider_thread: &Value,
        session_scoped: bool,
    ) {
        let listed = with_background_shells(&state.background_shells, provider_thread);
        state.published_provider_thread = Some(listed.clone());
        self.events.thread(listed, session_scoped);
    }

    /// `publishBackgroundShells`.
    pub fn publish_background_shells(
        &self,
        state: &mut CursorSessionState,
        provider_thread_id: &str,
    ) {
        let Some(published) = state
            .published_provider_thread
            .as_ref()
            .filter(|published| id_of(published) == provider_thread_id)
        else {
            return;
        };
        let updated = spread(published, json!({ "updatedAt": now_iso() }));
        // No run reads this stream between turns, so the session stores the snapshot itself.
        let between_turns = state
            .active_turn
            .as_ref()
            .is_none_or(|turn| turn.is_finalized());
        self.emit_provider_thread(state, &updated, between_turns);
    }

    /// `onBackgroundShell`.
    pub fn on_background_shell(
        &self,
        turn_input: &ProviderAdapterV2TurnInput,
        shell: CursorBackgroundShellEvent,
    ) {
        let provider_thread_id = id_of(&turn_input.provider_thread);
        let (id, command, stopped, exit_code, output_path) = match shell {
            CursorBackgroundShellEvent::Started {
                id,
                pid,
                command,
                stop,
            } => {
                let mut state = self.state();
                if state.stopped_runs.contains(&turn_input.run_id) {
                    drop(state);
                    return stop();
                }
                state.background_shells.insert(
                    &id,
                    CursorBackgroundShell {
                        provider_thread_id: provider_thread_id.to_owned(),
                        run_id: turn_input.run_id.clone(),
                        pid,
                        command,
                        stop,
                        awaited: false,
                    },
                );
                return self.publish_background_shells(&mut state, provider_thread_id);
            }
            CursorBackgroundShellEvent::Ended {
                id,
                command,
                stopped,
                exit_code,
                output_path,
                ..
            } => (id, command, stopped, exit_code, output_path),
        };
        let generation = {
            let mut state = self.state();
            let Some(started) = state.background_shells.remove(&id) else {
                return;
            };
            self.publish_background_shells(&mut state, provider_thread_id);
            // Nobody waits to hear about a shell the agent or a Stop killed.
            if stopped {
                return;
            }
            // The run that started it is still working, so the agent can read the result itself.
            if state.active_turn.as_ref().is_some_and(|turn| {
                !turn.is_finalized()
                    && !turn.has_turn_ended()
                    && turn.input.run_id == started.run_id
            }) {
                return;
            }
            self.wake_generation.load(Ordering::SeqCst)
        };
        let outcome = match exit_code {
            Some(0) => NotificationOutcome::Completed,
            None => NotificationOutcome::Unknown,
            Some(_) => NotificationOutcome::Failed,
        };
        let notification = background_work_notification(&[BackgroundWorkReport {
            kind: "command".to_owned(),
            label: Some(command.clone()),
            child_thread_id: None,
            exit_code,
            outcome,
        }]);
        let mut request = ProviderContinuationRequest::new(
            &turn_input.thread_id,
            provider_thread_id,
            CURSOR_PROVIDER,
            Some(cursor_background_shell_detail(
                &command,
                exit_code,
                output_path.as_deref(),
            )),
        );
        let wake_generation = Arc::clone(&self.wake_generation);
        request.dispatch_if_current = Some(Arc::new(move |dispatch| {
            let wake_generation = Arc::clone(&wake_generation);
            Box::pin(async move {
                if generation == wake_generation.load(Ordering::SeqCst) {
                    Some(dispatch.await)
                } else {
                    None
                }
            })
        }));
        // Cursor starts a new run from this text, so nothing is buffered.
        request.delivery = Some(ContinuationDelivery::MessageText);
        request.notification = Some(spread(
            &notification.unwrap_or_default(),
            json!({ "detail": command }),
        ));
        self.services.continuation_requests.offer(request);
    }

    /// `stopBackgroundShells`: those of one provider thread, or all of them.
    pub fn stop_background_shells(&self, provider_thread_id: Option<&str>) {
        self.wake_generation.fetch_add(1, Ordering::SeqCst);
        let stops: Vec<_> = self
            .state()
            .background_shells
            .values()
            .filter(|shell| provider_thread_id.is_none_or(|id| shell.provider_thread_id == id))
            .map(|shell| Arc::clone(&shell.stop))
            .collect();
        for stop in stops {
            stop();
        }
    }

    /// `resolvePlanId`.
    pub fn resolve_plan_id(&self, turn: &ActiveCursorTurn, native_item_id: &str) -> String {
        self.state()
            .plan_ids
            .entry(native_item_id.to_owned())
            .or_insert_with(|| {
                id_allocator::allocate_plan(&turn.input.thread_id, &turn.input.run_id)
            })
            .clone()
    }

    /// `emitAssistant`.
    pub fn emit_assistant(
        &self,
        target: &CursorProjectionTarget,
        segment: Option<&ActiveCursorTextSegment>,
        completed: bool,
    ) {
        let Some(segment) = segment.filter(|segment| !segment.text.is_empty()) else {
            return;
        };
        let row = TextRow::new(target, segment, completed);
        let message_id = id_allocator::message(&segment.native_item_id);
        self.events.node(row.node("assistant_message"));
        self.events.message(json!({
            "createdBy": "agent",
            "creationSource": "provider",
            "id": message_id,
            "threadId": target.thread_id,
            "runId": target.run_id,
            "nodeId": row.node_id,
            "role": "assistant",
            "text": segment.text,
            "attachments": [],
            "streaming": !completed,
            "createdAt": segment.started_at,
            "updatedAt": row.now,
        }));
        self.events.turn_item(row.turn_item(json!({
            "type": "assistant_message",
            "messageId": message_id,
            "text": segment.text,
            "streaming": !completed,
        })));
    }
}

/// `withBackgroundShells`.
fn with_background_shells(
    shells: &InsertionMap<CursorBackgroundShell>,
    provider_thread: &Value,
) -> Value {
    let provider_thread_id = id_of(provider_thread);
    let tasks: Vec<Value> = shells
        .iter()
        .filter(|(_, shell)| shell.provider_thread_id == provider_thread_id)
        .map(|(task_id, shell)| {
            let mut task = Map::new();
            task.insert("taskId".to_owned(), json!(task_id));
            task.insert("kind".to_owned(), json!("command"));
            task.insert("command".to_owned(), json!(shell.command));
            let description = js_trim(&shell.command);
            if !description.is_empty() {
                task.insert("description".to_owned(), json!(description));
            }
            if shell.awaited {
                task.insert("awaited".to_owned(), json!(true));
            }
            Value::Object(task)
        })
        .collect();
    spread(provider_thread, json!({ "pendingBackgroundTasks": tasks }))
}

/// The node and turn item an assistant or reasoning segment shares.
pub struct TextRow<'a> {
    target: &'a CursorProjectionTarget,
    segment: &'a ActiveCursorTextSegment,
    completed: bool,
    pub node_id: String,
    native_item_ref: Value,
    pub now: String,
}

impl<'a> TextRow<'a> {
    pub fn new(
        target: &'a CursorProjectionTarget,
        segment: &'a ActiveCursorTextSegment,
        completed: bool,
    ) -> Self {
        Self {
            target,
            segment,
            completed,
            node_id: id_allocator::node(&segment.native_item_id),
            native_item_ref: native_ref(&segment.native_item_id, "weak"),
            now: now_iso(),
        }
    }

    fn status(&self) -> &'static str {
        if self.completed {
            "completed"
        } else {
            "running"
        }
    }

    fn completed_at(&self) -> Option<&str> {
        self.completed.then_some(self.now.as_str())
    }

    pub fn node(&self, kind: &str) -> Value {
        json!({
            "id": self.node_id,
            "threadId": self.target.thread_id,
            "runId": self.target.run_id,
            "parentNodeId": self.target.parent_node_id,
            "rootNodeId": self.target.root_node_id,
            "kind": kind,
            "status": self.status(),
            "countsForRun": false,
            "providerThreadId": self.target.provider_thread_id,
            "providerTurnId": self.target.provider_turn_id,
            "nativeItemRef": self.native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": self.segment.started_at,
            "completedAt": self.completed_at(),
        })
    }

    pub fn turn_item(&self, fields: Value) -> Value {
        let base = json!({
            "id": id_allocator::turn_item(&self.segment.native_item_id),
            "threadId": self.target.thread_id,
            "runId": self.target.run_id,
            "nodeId": self.node_id,
            "providerThreadId": self.target.provider_thread_id,
            "providerTurnId": self.target.provider_turn_id,
            "nativeItemRef": self.native_item_ref,
            "parentItemId": null,
            "ordinal": self.segment.ordinal,
            "status": self.status(),
            "title": null,
            "startedAt": self.segment.started_at,
            "completedAt": self.completed_at(),
            "updatedAt": self.now,
        });
        spread(&base, fields)
    }
}

/// `resolveItemOrdinal`.
pub fn resolve_item_ordinal(
    turn: &ActiveCursorTurn,
    state: &mut ActiveCursorTurnState,
    native_item_id: &str,
) -> u64 {
    if let Some(ordinal) = state.item_ordinals.get(native_item_id) {
        return *ordinal;
    }
    let ordinal = turn.input.provider_turn_ordinal * 100 + state.item_ordinals.len() as u64 + 1;
    state
        .item_ordinals
        .insert(native_item_id.to_owned(), ordinal);
    ordinal
}

/// `parentTarget`.
pub fn parent_target(turn: &ActiveCursorTurn) -> CursorProjectionTarget {
    CursorProjectionTarget {
        thread_id: turn.input.thread_id.clone(),
        run_id: Some(turn.input.run_id.clone()),
        root_node_id: turn.input.root_node_id.clone(),
        parent_node_id: turn.input.root_node_id.clone(),
        provider_thread_id: Some(turn.provider_thread_id().to_owned()),
        provider_turn_id: Some(turn.provider_turn_id.clone()),
    }
}

/// `childProjectionTarget`.
pub fn child_projection_target(subagent: &ActiveCursorSubagent) -> CursorProjectionTarget {
    CursorProjectionTarget {
        thread_id: subagent.child_thread_id.clone(),
        run_id: None,
        root_node_id: subagent.child_root_node_id.clone(),
        parent_node_id: subagent.child_root_node_id.clone(),
        provider_thread_id: None,
        provider_turn_id: None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_shell_detail_clips_long_commands_by_code_point() {
        let long = "é".repeat(201);
        assert_eq!(
            cursor_background_shell_detail(&long, None, None),
            format!("Background command completed: {}...", "é".repeat(200))
        );
        assert_eq!(
            cursor_background_shell_detail("sleep 8", Some(1), Some("/terminals/8.txt")),
            "Background command completed (exit 1): sleep 8\n\nOutput: /terminals/8.txt"
        );
    }

    #[test]
    fn turn_usage_adds_up_and_keeps_missing_reasoning_missing() {
        let usage = |reasoning_tokens| CursorTurnUsage {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_tokens: 3,
            cache_write_tokens: 4,
            reasoning_tokens,
        };
        let total = add_cursor_turn_usage(Some(usage(None)), usage(None));
        assert_eq!(total.reasoning_tokens, None);
        assert_eq!(total.cache_write_tokens, 8);
        assert_eq!(
            add_cursor_turn_usage(Some(total), usage(Some(5))).reasoning_tokens,
            Some(5)
        );
        assert_eq!(add_cursor_turn_usage(None, usage(Some(5))), usage(Some(5)));
    }

    #[test]
    fn an_insertion_map_keeps_its_order_when_a_value_is_replaced() {
        let mut map = InsertionMap::default();
        map.insert("a", 1);
        map.insert("b", 2);
        map.insert("a", 3);
        assert_eq!(map.iter().collect::<Vec<_>>(), [("a", &3), ("b", &2)]);
        assert_eq!(map.remove("a"), Some(3));
        assert_eq!(map.take_values(), [2]);
        assert!(map.is_empty());
    }
}

#![allow(dead_code)]
// The errors are those of the adapter trait, whose size this module does not decide.
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `packages/provider-pi/src/server/adapter.ts` (part 1, #2577): the constants, the
//! capabilities and the state every part shares. The closures of `openSession` are methods of
//! [`PiSession`].
//!
//! Objects TypeScript compares with `===` are `Arc`s, compared with `Arc::ptr_eq`. Each keeps what
//! changes behind its own short lock. No such lock is held while another is taken or across an
//! `.await`; [`PiSession::session_event_permit`] is what orders whole operations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream;
use ortres_shared::agent_scope::AgentScopeShape;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderRetry, ProviderAdapterV2Event,
    ProviderSessionUpdated,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2TurnInput,
};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_pi::settings::PiSettings;
use crate::server_adapter_extension_ui::{ExtensionStatus, PiCustomAnswerRoute};
use crate::server_adapter_prompt_resolution::{PiPromptSend, PiPromptSendKind};
use crate::server_adapter_stream::{PiCompactionState, PiStreamItemState};
use crate::server_gateway::PiGatewaySourceTrait;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_rpc::{
    PiRpcConnection, PiRpcError, PiRpcRecord, PiRpcRequestError, PiRpcTimeoutError,
    ResolveSpawnCommandFn,
};

pub mod adopt_live_session_file;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod compaction_tests;
pub mod decode_session_line;
pub mod discover_models;
pub mod emitted_at;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub mod fake_pi;
pub mod pi_thinking_levels;
pub mod rpiv_decoded;
pub mod run_status;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod run_status_tests;
pub mod runtime;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod runtime_tests;
pub mod update_provider_session;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod update_provider_session_tests;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod wake_tests;

/// `PI_PROVIDER`.
pub const PI_PROVIDER: &str = "pi";
/// `PI_INHERIT_MODEL_SLUG`: inherit Pi's configured default model without calling `set_model`.
pub const PI_INHERIT_MODEL_SLUG: &str = "default";
/// `SETTLE_PROBE_MAX_ATTEMPTS`.
pub const SETTLE_PROBE_MAX_ATTEMPTS: u64 = 3;

/// `PiProviderCapabilitiesV2`.
pub static PI_PROVIDER_CAPABILITIES_V2: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "runtimePolicy": { "enforcement": "client-boundary" },
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            // Restart on mode changes so the permission hook retains one immutable lifetime policy.
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": false,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": false,
            "supportsActiveSteering": true,
            "supportsSteeringByInterruptRestart": false,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": false,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": false,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": false,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": false,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": false,
        },
        "planning": {
            "emitsPlanUpdated": false,
            "emitsTodoList": false,
            "emitsProposedPlan": false,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": false,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": false,
            "canCloseSubagents": false,
            "canForkSubagentThread": false,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": false,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": false,
            "providerCanRollbackConversation": true,
            // CommandPolicy requires a snapshot for rollback; rollback_thread returns the thread.
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "weak",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
    })
});

/// `PiAdapterV2Options`. The environment and the gateway hold secrets, so this has no `Debug`.
#[derive(Clone)]
pub struct PiAdapterV2Options {
    pub instance_id: String,
    pub settings: PiSettings,
    pub environment: HashMap<String, String>,
    /// Routes a linked inference server through T3's gateway; absent means unmanaged.
    pub gateway: Option<Arc<dyn PiGatewaySourceTrait>>,
    pub linked_to_inference_server: bool,
    pub driver_kind: Option<String>,
    pub default_binary: Option<String>,
    pub continuation_requests: Option<ProviderContinuationRequests>,
}

pub type ResolvePathFn<T> = Arc<dyn Fn(&T) -> Option<String> + Send + Sync>;

/// The parts of `ProviderHost` the adapter reads.
#[derive(Clone)]
pub struct PiProviderHost {
    pub cwd: String,
    pub provider_status_cache_dir: String,
    pub resolve_attachment_path: ResolvePathFn<Value>,
    pub resolve_extracted_text_path: Option<ResolvePathFn<str>>,
    /// Counts a running agent for local server discovery; the returned function stops it.
    pub track_agent: Option<Arc<dyn Fn() -> Box<dyn FnOnce() + Send> + Send + Sync>>,
}

/// The services `makePiAdapterV2` takes from its context.
#[derive(Clone)]
pub struct PiAdapterServices {
    pub resolve_spawn: ResolveSpawnCommandFn,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub host: PiProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub log_warning: PiLogWarning,
    pub timeouts: PiTimeouts,
}

/// `Effect.logWarning`, with its annotations.
pub type PiLogWarning = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// How long the session waits. [`Default`] gives the constants of `adapter.ts`.
#[derive(Debug, Clone, Copy)]
pub struct PiTimeouts {
    /// `STREAM_FLUSH_MS`.
    pub stream_flush: Duration,
    /// `PI_REQUEST_TIMEOUT_MS`.
    pub request: Duration,
    /// `PI_SESSION_TIMEOUT_MS`.
    pub session: Duration,
    /// Of the reads and stops that must not hold a turn.
    pub short_request: Duration,
    /// `SETTLE_PROBE_RETRY_DELAY`.
    pub settle_probe_retry_delay: Duration,
}

impl Default for PiTimeouts {
    fn default() -> Self {
        Self {
            stream_flush: Duration::from_millis(50),
            request: Duration::from_secs(15),
            session: Duration::from_secs(60),
            short_request: Duration::from_secs(2),
            settle_probe_retry_delay: Duration::from_millis(100),
        }
    }
}

/// What a call of this adapter can fail with before it becomes the adapter's own error.
#[derive(Debug, Clone, PartialEq)]
pub enum PiFailure {
    Adapter(ProviderAdapterV2Error),
    Rpc(PiRpcError),
    Timeout(PiRpcTimeoutError),
    /// `PlatformError`, with its message.
    Platform(String),
}

impl From<ProviderAdapterV2Error> for PiFailure {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self::Adapter(error)
    }
}

impl From<PiRpcError> for PiFailure {
    fn from(error: PiRpcError) -> Self {
        Self::Rpc(error)
    }
}

impl From<PiRpcRequestError> for PiFailure {
    fn from(error: PiRpcRequestError) -> Self {
        match error {
            PiRpcRequestError::Rpc(error) => Self::Rpc(error),
            PiRpcRequestError::Timeout(error) => Self::Timeout(error),
        }
    }
}

impl From<std::io::Error> for PiFailure {
    fn from(error: std::io::Error) -> Self {
        Self::Platform(error.to_string())
    }
}

impl PiFailure {
    /// The error's `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Adapter(error) => error.tag(),
            Self::Rpc(_) => "PiRpcError",
            Self::Timeout(_) => "PiRpcTimeoutError",
            Self::Platform(_) => "PlatformError",
        }
    }

    /// This failure as the `cause` of another error.
    pub fn to_cause(&self) -> Value {
        match self {
            Self::Adapter(error) => error.to_cause(),
            Self::Rpc(error) => rpc_error_cause(error),
            Self::Timeout(error) => json!({
                "_tag": "PiRpcTimeoutError",
                "operation": error.operation,
                "timeoutMs": error.timeout_ms,
                "message": error.to_string(),
            }),
            Self::Platform(message) => json!({ "_tag": "PlatformError", "message": message }),
        }
    }
}

fn rpc_error_cause(error: &PiRpcError) -> Value {
    let mut cause = Map::new();
    cause.insert("_tag".to_owned(), json!("PiRpcError"));
    cause.insert("operation".to_owned(), json!(error.operation));
    if let Some(detail) = &error.detail {
        cause.insert("detail".to_owned(), json!(detail));
    }
    if let Some(inner) = &error.cause {
        cause.insert("cause".to_owned(), inner.clone());
    }
    cause.insert("message".to_owned(), json!(error.to_string()));
    Value::Object(cause)
}

/// A `Deferred.Deferred<void, ProviderAdapterProtocolError>`; the first result stands.
pub struct PiGate(watch::Sender<Option<Result<(), ProviderAdapterV2Error>>>);

impl PiGate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(watch::Sender::new(None)))
    }

    fn complete(&self, result: Result<(), ProviderAdapterV2Error>) {
        self.0.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(result);
            }
            first
        });
    }

    pub fn succeed(&self) {
        self.complete(Ok(()));
    }

    pub fn fail(&self, error: ProviderAdapterV2Error) {
        self.complete(Err(error));
    }

    pub async fn wait(&self) -> Result<(), ProviderAdapterV2Error> {
        let mut result = self.0.subscribe();
        loop {
            if let Some(result) = result.borrow_and_update().clone() {
                return result;
            }
            // `self` keeps the sender, so this only fails when it is gone with its waiters.
            if result.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }
}

/// `PiProviderRetryState`.
#[derive(Debug, Clone, PartialEq)]
pub struct PiProviderRetryState {
    pub retry: OrchestrationV2ProviderRetry,
    pub failure: OrchestrationV2ProviderFailure,
    pub started_at: String,
    pub item_ordinal: u64,
}

/// `PiTurnTreeRefs`.
#[derive(Debug, Clone, PartialEq)]
pub struct PiTurnTreeRefs {
    /// `None` keeps the synthetic ref; `Some(None)` means the turn left nothing on the active
    /// branch.
    pub native_turn_ref: Option<Option<Value>>,
    pub leaf_id: Option<String>,
    pub retained_native_turn_ids: Option<Vec<String>>,
}

/// `ActivePiTurn`.
pub struct ActivePiTurn {
    pub turn_input: ProviderAdapterV2TurnInput,
    pub provider_turn: Value,
    pub started_at: String,
    pub fields: Mutex<ActivePiTurnFields>,
}

/// What changes in an `ActivePiTurn`.
#[derive(Default)]
pub struct ActivePiTurnFields {
    pub item_ordinals: HashMap<String, u64>,
    pub next_item_ordinal: u64,
    pub message_ordinal: u64,
    /// In the order the items started.
    pub stream_items: Vec<PiStreamItemState>,
    /// In the order the calls started, which is the order a dialog's question is searched in.
    pub tool_args: Map<String, Value>,
    pub tool_started_at: HashMap<String, String>,
    pub command_output_bytes: HashMap<String, u64>,
    pub interrupted: bool,
    pub native_aborted: bool,
    pub saw_agent_activity: bool,
    pub adopted_wake: bool,
    pub prompt_may_be_command_only: bool,
    pub latest_compaction_after_tokens: Option<i64>,
    pub last_live_used_tokens: Option<i64>,
    /// The fields of `PiMessageTokenUsage`.
    pub last_message_usage: Option<Value>,
    pub settle_probe_generation: u64,
    /// An extension may start compaction immediately after Pi emits agent_settled.
    pub settle_when_idle: bool,
    /// Pi fails a cancelled compact's response too; that is a stop, not a turn failure.
    pub compaction_cancelled: bool,
    pub manual_compact_in_flight: bool,
    pub active_compaction: Option<PiCompactionState>,
    pub active_provider_retry: Option<PiProviderRetryState>,
    pub failure: Option<OrchestrationV2ProviderFailure>,
    pub rejected_prompt_failure: Option<OrchestrationV2ProviderFailure>,
    /// Steers Pi queued in send order; it reads them at a step boundary, after running tools
    /// return.
    pub unread_steers: VecDeque<String>,
    /// `Some(None)` is `null`: they were read for a stop, and could not be.
    pub stop_tree_refs: Option<Option<PiTurnTreeRefs>>,
    /// The provider/model Pi reported on its latest assistant message.
    pub reported_model: Option<String>,
}

impl ActivePiTurn {
    pub fn fields(&self) -> MutexGuard<'_, ActivePiTurnFields> {
        lock(&self.fields)
    }

    /// `turn.providerTurn.id`.
    pub fn provider_turn_id(&self) -> &str {
        self.provider_turn["id"].as_str().unwrap_or_default()
    }

    /// `turn.turnInput.providerThread.id`.
    pub fn provider_thread_id(&self) -> &str {
        self.turn_input.provider_thread["id"]
            .as_str()
            .unwrap_or_default()
    }

    /// `compactionNativeItemId`.
    pub fn compaction_native_item_id(&self) -> String {
        format!(
            "compaction:{}:{}",
            self.provider_turn_id(),
            self.fields().next_item_ordinal
        )
    }

    /// `streamItemId`.
    pub fn stream_item_id(&self, content_index: i64) -> String {
        format!(
            "{}:m{}:c{content_index}",
            self.provider_turn_id(),
            self.fields().message_ordinal
        )
    }

    /// `itemOrdinal`.
    pub fn item_ordinal(&self, native_item_id: &str) -> u64 {
        let mut fields = self.fields();
        if let Some(ordinal) = fields.item_ordinals.get(native_item_id) {
            return *ordinal;
        }
        let ordinal = fields.next_item_ordinal;
        fields.next_item_ordinal += 1;
        fields
            .item_ordinals
            .insert(native_item_id.to_owned(), ordinal);
        ordinal
    }
}

/// `PendingPiPrompt["method"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiPromptMethod {
    Select,
    Confirm,
    Input,
    Editor,
}

impl PiPromptMethod {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "select" => Some(Self::Select),
            "confirm" => Some(Self::Confirm),
            "input" => Some(Self::Input),
            "editor" => Some(Self::Editor),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Confirm => "confirm",
            Self::Input => "input",
            Self::Editor => "editor",
        }
    }
}

/// `PendingPiPrompt`.
pub struct PendingPiPrompt {
    pub native_request_id: String,
    pub method: PiPromptMethod,
    pub question_id: String,
    pub approval_key: String,
    /// Epoch milliseconds.
    pub expires_at: Option<i64>,
    pub expiration_task: Mutex<Option<AbortHandle>>,
    pub runtime_request: Mutex<Value>,
    pub node: Value,
    pub turn_item: Value,
    pub custom_answer_route: Option<PiCustomAnswerRoute>,
}

impl PendingPiPrompt {
    /// `Fiber.interrupt(pending.expirationFiber)`.
    pub fn stop_expiration(&self) {
        if let Some(task) = lock(&self.expiration_task).take() {
            task.abort();
        }
    }
}

/// `PiThreadState`.
pub struct PiThreadState {
    pub fields: Mutex<PiThreadFields>,
}

/// What changes in a `PiThreadState`.
pub struct PiThreadFields {
    pub provider_thread: Value,
    pub active_turn: Option<Arc<ActivePiTurn>>,
    /// The turn Pi last settled; extension output after it still belongs to the session.
    pub settled_turn: Option<Arc<ActivePiTurn>>,
    /// Files an extension moved this thread off (ctx.newSession); queued turns may still name them.
    pub superseded_session_files: HashSet<String>,
}

impl PiThreadState {
    pub fn new(provider_thread: Value) -> Arc<Self> {
        Arc::new(Self {
            fields: Mutex::new(PiThreadFields {
                provider_thread,
                active_turn: None,
                settled_turn: None,
                superseded_session_files: HashSet::new(),
            }),
        })
    }

    pub fn fields(&self) -> MutexGuard<'_, PiThreadFields> {
        lock(&self.fields)
    }

    pub fn provider_thread(&self) -> Value {
        self.fields().provider_thread.clone()
    }

    /// `state.providerThread.id`.
    pub fn provider_thread_id(&self) -> String {
        text_at(&self.fields().provider_thread, "id")
    }

    /// `state.providerThread.appThreadId`.
    pub fn app_thread_id(&self) -> Option<String> {
        self.fields().provider_thread["appThreadId"]
            .as_str()
            .map(str::to_owned)
    }

    /// `state.activeTurn`.
    pub fn active_turn(&self) -> Option<Arc<ActivePiTurn>> {
        self.fields().active_turn.clone()
    }

    /// `state.activeTurn ?? state.settledTurn`: where extension output belongs.
    pub fn extension_output_turn(&self) -> Option<Arc<ActivePiTurn>> {
        let fields = self.fields();
        fields
            .active_turn
            .clone()
            .or_else(|| fields.settled_turn.clone())
    }

    /// `state.activeTurn === turn`.
    pub fn is_active(&self, turn: &Arc<ActivePiTurn>) -> bool {
        self.active_turn()
            .is_some_and(|active| Arc::ptr_eq(&active, turn))
    }

    /// `isLiveSessionOf`.
    pub fn is_live_session_of(&self, native_id: Option<&str>) -> bool {
        let fields = self.fields();
        native_id == native_thread_id(&fields.provider_thread)
            || native_id.is_some_and(|id| fields.superseded_session_files.contains(id))
    }
}

/// `PiWake`.
pub struct PiWake {
    pub state: Arc<PiThreadState>,
    pub events: Mutex<Vec<Value>>,
}

/// What the pump takes from the connection's queue.
pub enum PumpEvent {
    /// A record Pi sent.
    Native(Value),
    /// `t3.extension_status_reset`, with the reset's `ready`.
    ExtensionStatusReset(Arc<PiGate>),
    /// `t3.ui_request_expired`.
    UiRequestExpired {
        request_id: String,
        pending: Arc<PendingPiPrompt>,
    },
    /// `t3.settle_probe`.
    SettleProbe {
        provider_turn_id: String,
        settle_after_agent_activity: bool,
        settle_probe_generation: u64,
        attempt: u64,
        /// The `get_state` answer; `None` when the probe failed.
        data: Option<Value>,
    },
    /// `t3.flush_extension_errors`.
    FlushExtensionErrors,
    /// `t3.rollback_barrier`.
    RollbackBarrier(Arc<PiGate>),
}

/// The `type` of the record that keeps a [`PumpEvent`]'s place among the records of Pi.
const PLACED_EVENT_TYPE: &str = "t3.pump_event";

/// `extensionStatusReset`; `ready` is its identity.
pub struct ExtensionStatusReset {
    pub previous: Vec<ExtensionStatus>,
    pub touched: HashSet<String>,
    pub ready: Arc<PiGate>,
}

/// An entry of `piAsyncRuns`.
#[derive(Clone)]
pub struct PiAsyncRun {
    pub turn: Arc<ActivePiTurn>,
    pub tool_call_id: String,
    pub emitted: HashMap<String, String>,
}

/// An entry of `pendingPromptResponses`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingPromptResponse {
    pub id: String,
    pub prompt: PiPromptSend,
}

/// An entry of `pendingCompactResponses`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCompactResponse {
    pub provider_turn_id: String,
    pub kind: PiPromptSendKind,
}

/// `baselineModel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineModel {
    pub provider: String,
    pub model_id: String,
}

/// What `startConnection` returns.
#[derive(Clone)]
pub struct StartedPi {
    pub connection: Arc<PiRpcConnection>,
    /// `Scope.close(started.scope)`.
    pub close: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    pub t3_extension: bool,
}

/// The variables of `openSession`.
pub struct PiSessionState {
    /// Replaced when activation recovers from an unusable session.
    pub started: StartedPi,
    pub initial_activation_pending: bool,
    pub initial_request_started: bool,
    /// `sessionEntity`, with its `extensionStatuses` kept in `extension_statuses`.
    pub session_entity: Value,
    pub extension_statuses: Vec<ExtensionStatus>,
    /// By request id, in the order they were asked.
    pub pending_prompts: Vec<(String, Arc<PendingPiPrompt>)>,
    /// Custom answers waiting for their follow-up input, by title prefix in the order they were
    /// first set. FIFO per prefix: the extension asks each follow-up right after its own select is
    /// answered.
    pub custom_answer_follow_ups: Vec<(String, VecDeque<String>)>,
    pub session_approvals: HashSet<String>,
    /// Async pi-subagents runs launched in this session, by async id, until they settle.
    pub pi_async_runs: HashMap<String, PiAsyncRun>,
    /// The launch snapshot arrives before the tool result that names its run.
    pub latest_async_snapshot_runs: Vec<Value>,
    pub thread_state: Option<Arc<PiThreadState>>,
    pub registration_attempted: bool,
    pub registration_in_progress: bool,
    pub last_native_thread_id: Option<String>,
    pub stop_requested: bool,
    pub unsolicited_activity_detected: bool,
    /// Turn failures can leave Pi alive; pump termination retires the runtime.
    pub runtime_retired: bool,
    pub pending_wake: Option<Arc<PiWake>>,
    pub extension_status_reset: Option<ExtensionStatusReset>,
    pub rollback_barrier: Option<Arc<PiGate>>,
    pub pending_prompt_responses_drained: Option<Arc<PiGate>>,
    pub closed: bool,
    pub applied_model: Option<String>,
    pub applied_thinking: Option<String>,
    /// Pi reloads extensions (resetting the tier) on paths the adapter cannot see, so a chosen
    /// tier is resent every turn; Standard sends a clear only when an earlier tier may still be set.
    pub service_tier_may_be_set: bool,
    /// The T3 extension forgets the profile with each session, so a set profile is resent every
    /// turn.
    pub agent_instructions_may_be_set: bool,
    pub applied_session_name: Option<String>,
    pub out_of_turn_extension_errors: Vec<Value>,
    pub last_known_leaf: Option<String>,
    /// Failed get_entries leaves an untrustworthy turn boundary; re-sync the cursor on next
    /// capture.
    pub leaf_cursor_stale: bool,
    /// Pi has no unset commands; capture initial defaults so Pi default can replay them.
    pub baseline_model: Option<BaselineModel>,
    pub baseline_thinking: Option<String>,
    pub context_window: Option<i64>,
    pub model_context_windows: HashMap<String, i64>,
    /// The `models` array.
    pub discovered_models: Option<Value>,
    pub next_prompt_id: u64,
    pub pending_prompt_responses: Vec<PendingPromptResponse>,
    pub pending_compact_responses: VecDeque<PendingCompactResponse>,
    /// Pi rejects every prompt while it compacts, including compaction an extension starts after
    /// the turn settled. Prompts are held until it ends.
    pub native_compacting: bool,
    pub held_prompts: Vec<PiPromptSend>,
    /// Prompts sent before the pump observed compaction_start are rejected after it; they precede
    /// every prompt held since.
    pub rejected_held_count: usize,
    /// A just-released prompt has not started its run yet, so a settle probe racing it would see Pi
    /// idle. Its ack re-arms the probe instead.
    pub released_prompt_turn_id: Option<String>,
    placed_events: HashMap<u64, PumpEvent>,
    tasks: Vec<AbortHandle>,
}

impl PiSessionState {
    /// `sessionEntity`, whole.
    pub fn provider_session(&self) -> Value {
        let statuses: Vec<Value> = self
            .extension_statuses
            .iter()
            .map(|status| json!({ "key": status.key, "text": status.text }))
            .collect();
        patched(
            self.session_entity.clone(),
            json!({ "extensionStatuses": statuses }),
        )
    }
}

/// `events`: the session's one event queue.
pub struct PiEventQueue {
    /// `None` once the queue ended or failed.
    sender: Mutex<
        Option<mpsc::UnboundedSender<Result<ProviderAdapterV2Event, ProviderAdapterV2Error>>>,
    >,
    receiver: Arc<
        tokio::sync::Mutex<
            mpsc::UnboundedReceiver<Result<ProviderAdapterV2Event, ProviderAdapterV2Error>>,
        >,
    >,
}

impl Default for PiEventQueue {
    fn default() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender: Mutex::new(Some(sender)),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
        }
    }
}

impl PiEventQueue {
    pub fn offer(&self, event: ProviderAdapterV2Event) {
        if let Some(sender) = lock(&self.sender).as_ref() {
            let _ = sender.send(Ok(event));
        }
    }

    /// `Queue.end(events)`: the queued events are still delivered.
    pub fn end(&self) {
        lock(&self.sender).take();
    }

    /// `Queue.fail(events, error)`.
    pub fn fail(&self, error: ProviderAdapterV2Error) {
        if let Some(sender) = lock(&self.sender).take() {
            let _ = sender.send(Err(error));
        }
    }

    /// `Stream.fromQueue(events)`: several streams share the one queue.
    pub fn stream(&self) -> ProviderAdapterV2EventStream {
        stream::unfold(Arc::clone(&self.receiver), |receiver| async move {
            let event = receiver.lock().await.recv().await?;
            Some((event, receiver))
        })
        .boxed()
    }
}

/// What `openSession` has set up when it builds the session.
pub struct PiSessionContext {
    pub options: Arc<PiAdapterV2Options>,
    pub services: PiAdapterServices,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub cwd: String,
    /// `resolvedLaunchArgs.args`.
    pub resolved_launch_args: Vec<String>,
    /// `initialSessionPath`.
    pub initial_session_path: Option<String>,
    pub started: StartedPi,
    pub launch: Arc<pi_thinking_levels::PiLaunchPlan>,
}

/// What the closures of `openSession` share.
pub struct PiSession {
    pub options: Arc<PiAdapterV2Options>,
    pub services: PiAdapterServices,
    pub input: ProviderAdapterV2OpenSessionInput,
    /// `PI_PROVIDER`, which a flavor can rename.
    pub driver: String,
    pub cwd: String,
    pub resolved_launch_args: Vec<String>,
    pub launch: Arc<pi_thinking_levels::PiLaunchPlan>,
    pub events: PiEventQueue,
    /// Pi can settle immediately after a dialog response; this orders them so that the terminal
    /// event cannot overtake the request's resolution.
    pub session_event_permit: tokio::sync::Mutex<()>,
    pub initial_activation_done: Arc<PiGate>,
    next_placed_event: AtomicU64,
    state: Mutex<PiSessionState>,
}

impl PiSession {
    pub fn new(context: PiSessionContext) -> Arc<Self> {
        let PiSessionContext {
            options,
            services,
            input,
            cwd,
            resolved_launch_args,
            initial_session_path,
            started,
            launch,
        } = context;
        let driver = options
            .driver_kind
            .clone()
            .unwrap_or_else(|| PI_PROVIDER.to_owned());
        let now = now_iso();
        let session_entity = json!({
            "id": input.provider_session_id,
            "driver": driver,
            "providerInstanceId": options.instance_id,
            "status": "ready",
            "cwd": cwd,
            "model": input.model_selection.model,
            "capabilities": *PI_PROVIDER_CAPABILITIES_V2,
            "extensionStatuses": [],
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        });
        let has_initial_session = initial_session_path.is_some();
        Arc::new(Self {
            state: Mutex::new(PiSessionState {
                started,
                initial_activation_pending: has_initial_session,
                initial_request_started: false,
                session_entity,
                extension_statuses: Vec::new(),
                pending_prompts: Vec::new(),
                custom_answer_follow_ups: Vec::new(),
                session_approvals: HashSet::new(),
                pi_async_runs: HashMap::new(),
                latest_async_snapshot_runs: Vec::new(),
                thread_state: None,
                registration_attempted: has_initial_session,
                registration_in_progress: false,
                last_native_thread_id: initial_session_path,
                stop_requested: false,
                unsolicited_activity_detected: false,
                runtime_retired: false,
                pending_wake: None,
                extension_status_reset: None,
                rollback_barrier: None,
                pending_prompt_responses_drained: None,
                closed: false,
                applied_model: None,
                applied_thinking: None,
                service_tier_may_be_set: false,
                agent_instructions_may_be_set: false,
                applied_session_name: None,
                out_of_turn_extension_errors: Vec::new(),
                last_known_leaf: None,
                leaf_cursor_stale: false,
                baseline_model: None,
                baseline_thinking: None,
                context_window: None,
                model_context_windows: HashMap::new(),
                discovered_models: None,
                next_prompt_id: 0,
                pending_prompt_responses: Vec::new(),
                pending_compact_responses: VecDeque::new(),
                native_compacting: false,
                held_prompts: Vec::new(),
                rejected_held_count: 0,
                released_prompt_turn_id: None,
                placed_events: HashMap::new(),
                tasks: Vec::new(),
            }),
            options,
            services,
            input,
            driver,
            cwd,
            resolved_launch_args,
            launch,
            events: PiEventQueue::default(),
            session_event_permit: tokio::sync::Mutex::new(()),
            initial_activation_done: PiGate::new(),
            next_placed_event: AtomicU64::new(0),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, PiSessionState> {
        lock(&self.state)
    }

    pub fn connection(&self) -> Arc<PiRpcConnection> {
        Arc::clone(&self.state().started.connection)
    }

    /// `connection === other`.
    pub fn is_connection(&self, other: &Arc<PiRpcConnection>) -> bool {
        Arc::ptr_eq(&self.state().started.connection, other)
    }

    pub fn thread_state(&self) -> Option<Arc<PiThreadState>> {
        self.state().thread_state.clone()
    }

    /// `threadState?.activeTurn ?? null`.
    pub fn active_turn(&self) -> Option<Arc<ActivePiTurn>> {
        self.thread_state()?.active_turn()
    }

    /// `threadState === state`.
    pub fn is_thread_state(&self, state: &Arc<PiThreadState>) -> bool {
        self.thread_state()
            .is_some_and(|current| Arc::ptr_eq(&current, state))
    }

    /// `emit`.
    pub fn emit(&self, event: ProviderAdapterV2Event) {
        self.events.offer(event);
    }

    /// `provider_session.updated` with the session as it is now.
    pub fn emit_provider_session(&self) {
        let provider_session = self.state().provider_session();
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: self.driver.clone(),
                provider_session,
            },
        ));
    }

    /// `providerRef`, with its default strength.
    pub fn provider_ref(&self, native_id: &str) -> Value {
        json!({ "driver": self.driver, "nativeId": native_id, "strength": "strong" })
    }

    pub fn weak_provider_ref(&self, native_id: &str) -> Value {
        json!({ "driver": self.driver, "nativeId": native_id, "strength": "weak" })
    }

    /// `protocolError`.
    pub fn protocol_error(&self, detail: impl Into<String>) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::Protocol {
            driver: self.driver.clone(),
            detail: detail.into(),
            reason: None,
            payload: None,
            cause: None,
        }
    }

    pub fn log_warning(&self, message: &str, annotations: Value) {
        (self.services.log_warning)(message, annotations);
    }

    /// `Queue.offer(connection.events, …)`: the event waits behind the records Pi already sent.
    /// False once the transport failed.
    pub fn offer_to_pump(&self, event: PumpEvent) -> bool {
        let id = self.next_placed_event.fetch_add(1, Ordering::Relaxed);
        let connection = {
            let mut state = self.state();
            state.placed_events.insert(id, event);
            Arc::clone(&state.started.connection)
        };
        let mut place = PiRpcRecord::new();
        place.insert("type".to_owned(), json!(PLACED_EVENT_TYPE));
        place.insert("id".to_owned(), json!(id));
        let offered = connection.offer_event(place);
        if !offered {
            let refused = self.state().placed_events.remove(&id);
            drop(refused);
        }
        offered
    }

    /// The event a record of the connection's queue stands for; `None` for a place nothing is kept
    /// at.
    pub fn pump_event(&self, record: PiRpcRecord) -> Option<PumpEvent> {
        if record.get("type").and_then(Value::as_str) != Some(PLACED_EVENT_TYPE) {
            return Some(PumpEvent::Native(Value::Object(record)));
        }
        let id = record.get("id")?.as_u64()?;
        self.state().placed_events.remove(&id)
    }

    /// `Effect.forkIn(scope)`; nothing starts once the session's scope closed.
    pub fn spawn<T: Send + 'static>(
        &self,
        task: impl Future<Output = T> + Send + 'static,
    ) -> Option<JoinHandle<T>> {
        let mut state = self.state();
        if state.closed {
            return None;
        }
        state.tasks.retain(|task| !task.is_finished());
        let handle = tokio::spawn(task);
        state.tasks.push(handle.abort_handle());
        Some(handle)
    }

    /// The finalizers of the session's scope: fails who still waits, ends the session's tasks and
    /// closes Pi.
    pub async fn release(&self) {
        let (tasks, waiting, close, unlinked) = {
            let mut state = self.state();
            state.closed = true;
            state.extension_statuses.clear();
            let waiting = [
                (
                    state.pending_prompt_responses_drained.clone(),
                    "Pi session closed while awaiting prompt acknowledgment",
                ),
                (
                    state
                        .extension_status_reset
                        .as_ref()
                        .map(|reset| Arc::clone(&reset.ready)),
                    "Pi session closed during status reset",
                ),
                (
                    state.rollback_barrier.clone(),
                    "Pi session closed during rollback",
                ),
            ];
            (
                std::mem::take(&mut state.tasks),
                waiting,
                Arc::clone(&state.started.close),
                (
                    std::mem::take(&mut state.placed_events),
                    std::mem::take(&mut state.pi_async_runs),
                    std::mem::take(&mut state.pending_prompts),
                    state.pending_wake.take(),
                ),
            )
        };
        for (gate, detail) in waiting {
            if let Some(gate) = gate {
                gate.fail(self.protocol_error(detail));
            }
        }
        for task in tasks {
            task.abort();
        }
        for (_, pending) in &unlinked.2 {
            pending.stop_expiration();
        }
        drop(unlinked);
        close().await;
    }
}

/// `Effect.onInterrupt(() => connection.terminate)`: stops Pi when the operation that holds this is
/// dropped before it calls [`TerminateOnDrop::finished`].
pub struct TerminateOnDrop(Option<Arc<PiRpcConnection>>);

impl TerminateOnDrop {
    pub fn new(connection: Arc<PiRpcConnection>) -> Self {
        Self(Some(connection))
    }

    pub fn finished(mut self) {
        self.0 = None;
    }
}

impl Drop for TerminateOnDrop {
    fn drop(&mut self) {
        let Some(connection) = self.0.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { connection.terminate().await });
        }
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// `DateTime.now`, as the ISO text the events carry.
pub fn now_iso() -> String {
    iso_from_epoch_ms(epoch_ms())
}

/// `{ ...base, ...patch }`.
pub fn patched(mut base: Value, patch: Value) -> Value {
    if let (Value::Object(base), Value::Object(patch)) = (&mut base, patch) {
        base.extend(patch);
    }
    base
}

/// A string field, empty when it is missing.
pub fn text_at(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// `providerThread.nativeThreadRef?.nativeId`, or the same of a provider turn.
pub fn native_thread_id(owner: &Value) -> Option<&str> {
    owner["nativeThreadRef"]["nativeId"].as_str()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_gate_keeps_its_first_result() {
        let gate = PiGate::new();
        let error = ProviderAdapterV2Error::SessionStopped {
            driver: PI_PROVIDER.to_owned(),
        };
        let (waited, ()) = tokio::join!(gate.wait(), async { gate.fail(error.clone()) });
        assert_eq!(waited, Err(error.clone()));
        gate.succeed();
        assert_eq!(gate.wait().await, Err(error));
    }

    #[tokio::test]
    async fn a_failed_queue_still_delivers_what_it_held() {
        let queue = PiEventQueue::default();
        let event = |pending| {
            ProviderAdapterV2Event::BackgroundWorkUpdated(
                crate::adapter_event::BackgroundWorkUpdated {
                    driver: PI_PROVIDER.to_owned(),
                    provider_turn_id: "turn".to_owned(),
                    pending,
                },
            )
        };
        queue.offer(event(true));
        let error = ProviderAdapterV2Error::SessionStopped {
            driver: PI_PROVIDER.to_owned(),
        };
        queue.fail(error.clone());
        queue.offer(event(false));
        let delivered: Vec<_> = queue.stream().collect().await;
        assert_eq!(delivered, vec![Ok(event(true)), Err(error)]);
    }

    #[test]
    fn a_superseded_file_still_names_the_live_session() {
        let state = PiThreadState::new(json!({ "nativeThreadRef": { "nativeId": "new" } }));
        state
            .fields()
            .superseded_session_files
            .insert("old".to_owned());
        assert!(state.is_live_session_of(Some("new")));
        assert!(state.is_live_session_of(Some("old")));
        assert!(!state.is_live_session_of(Some("other")));
        assert!(!state.is_live_session_of(None));
    }
}

#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 1365–1908 (part 5, #2568): the
//! session state every later part shares, its event queue, and the text and subagent rows.
//!
//! The TS closures of `openSession` become methods of [`OpenCodeSession`]. Locks are taken session,
//! thread, turn, then subagent or admission, and never held across an await.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream;
use serde_json::{Value, json};
use tokio::sync::{OnceCell, Semaphore, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use super::active_open_code_turn::{
    ActiveOpenCodeTurn, ActiveOpenCodeTurnState, OpenCodeAdapterV2Options, OpenCodeFlavor,
    OpenCodeLogWarning, OpenCodePromptAdmission, OpenCodeProtocolLogEvent, OpenCodeProtocolLogger,
    OpenCodeSubagentContext, OpenCodeSubagentState, OpenCodeThreadFields, OpenCodeThreadState,
    PendingOpenCodeRequest, date_time_from_epoch, now_iso, record_string,
};
use super::sdk_response_for_raw_log::{
    sdk_response_for_raw_log, tool_completed_at, tool_input, tool_model, tool_output,
    tool_started_at, tool_status, tool_title,
};
use super::task_session_id::{
    OpenCodeProviderHost, OpenCodeSessionContext, is_open_code_not_found, make_provider_ref,
    open_code_provider_thread_id, task_session_id, unwrap_data,
};
use super::{
    OpenCodeAssistantOwnership, OpenCodeMessageClock, TerminalTurnStatus, open_code_context_usage,
};
use crate::adapter_event::{
    AppThreadCreated, MessageUpdated, NodeUpdated, OrchestrationV2ProviderFailure, PlanUpdated,
    ProviderAdapterV2Event, ProviderSessionUpdated, ProviderThreadUpdated, ProviderTurnUpdated,
    RuntimeRequestUpdated, SubagentUpdated, TurnItemUpdated, TurnTerminal,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_core::server_subagent_projection::{
    MakeSubagentChildThreadInput, SubagentThreadTitleInput, make_subagent_child_thread,
    subagent_thread_title,
};
use crate::provider_failure::{encode_uri_component, turn_item_from_provider_item};
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::resolve_open_code_variant;
use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeRuntimeError, ParsedOpenCodeModelSlug,
};
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeVariantCache, SdkCallFn, read_open_code_catalog_model,
};
use crate::provider_opencode::server_open_code_runtime_permissions::{
    PermissionRule, open_code_child_permission_rules, open_code_permission_rules,
};
use crate::provider_options::ModelSelection;

/// `IdAllocatorV2` (`packages/provider-core/src/server/IdAllocator.ts`), the ids this adapter uses.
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

    pub fn node(driver: &str, native_item_id: &str) -> String {
        join_id("node", &["provider", driver, "native-item", native_item_id])
    }

    pub fn message(driver: &str, native_item_id: &str) -> String {
        join_id(
            "message",
            &["provider", driver, "native-item", native_item_id],
        )
    }

    pub fn turn_item(driver: &str, native_item_id: &str) -> String {
        turn_item_from_provider_item(driver, native_item_id)
    }

    pub fn provider_turn(driver: &str, native_turn_id: &str) -> String {
        join_id(
            "provider-turn",
            &["provider", driver, "native-turn", native_turn_id],
        )
    }

    pub fn approval_node(request_id: &str) -> String {
        join_id("node", &["runtime-request", request_id])
    }

    pub fn approval_turn_item(request_id: &str) -> String {
        join_id("turn-item", &["runtime-request", request_id])
    }

    pub fn allocate_runtime_request(
        driver: &str,
        provider_turn_id: &str,
        native_request_id: &str,
    ) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        join_id(
            "runtime-request",
            &[
                "provider",
                driver,
                "provider-turn",
                provider_turn_id,
                "native-request",
                native_request_id,
                &uuid,
            ],
        )
    }

    pub fn allocate_plan(driver: &str, thread_id: &str, run_id: Option<&str>) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        let mut parts = vec!["thread", thread_id, "provider", driver];
        if let Some(run_id) = run_id {
            parts.extend(["run", run_id]);
        }
        parts.push(&uuid);
        join_id("plan", &parts)
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Deferred.succeed(deferred, undefined)`.
pub fn settle(deferred: &watch::Sender<bool>) {
    deferred.send_replace(true);
}

/// `Deferred.await`, or the wait for an abort signal.
pub async fn settled(deferred: &watch::Sender<bool>) {
    // The sender is borrowed, so the channel stays open and this cannot fail.
    let _ = deferred.subscribe().wait_for(|done| *done).await;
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

/// `map.set(value.id, value)`: an existing entry keeps its place.
pub fn set_by_id(entries: &mut Vec<Value>, value: Value) {
    match entries
        .iter_mut()
        .find(|entry| id_of(entry) == id_of(&value))
    {
        Some(entry) => *entry = value,
        None => entries.push(value),
    }
}

/// A `PermissionRuleset` of the SDK.
pub fn permission_ruleset(value: Option<&Value>) -> Option<Vec<PermissionRule>> {
    let text = |rule: &Value, key| str_field(rule, key).unwrap_or_default().to_owned();
    let rules = value?.as_array()?.iter().map(|rule| PermissionRule {
        permission: text(rule, "permission"),
        pattern: text(rule, "pattern"),
        action: text(rule, "action"),
    });
    Some(rules.collect())
}

pub fn permission_json(rules: &[PermissionRule]) -> Value {
    rules.iter().map(PermissionRule::to_json).collect()
}

/// Runs its action when dropped: `Effect.ensuring` around an await that a timeout may cut short.
pub struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    pub fn new(action: F) -> Self {
        Self(Some(action))
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(action) = self.0.take() {
            action();
        }
    }
}

/// What a session operation can fail with before it is wrapped in the adapter's own error.
#[derive(Debug, Clone)]
pub enum OpenCodeFailure {
    Adapter(ProviderAdapterV2Error),
    Runtime(OpenCodeRuntimeError),
    /// `Cause.TimeoutError`.
    Timeout,
}

impl From<ProviderAdapterV2Error> for OpenCodeFailure {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self::Adapter(error)
    }
}

impl From<OpenCodeRuntimeError> for OpenCodeFailure {
    fn from(error: OpenCodeRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl From<tokio::time::error::Elapsed> for OpenCodeFailure {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::Timeout
    }
}

/// The tagged error TypeScript throws. Its `message` is empty, so the user reads the default text
/// instead of `detail`.
pub fn runtime_error_cause(error: &OpenCodeRuntimeError) -> Value {
    let mut cause = json!({
        "_tag": "OpenCodeRuntimeError",
        "operation": error.operation,
        "detail": error.detail,
        "message": "",
    });
    let thrown = error.cause_value.as_deref().cloned();
    if let Some(thrown) = thrown.or_else(|| error.cause.clone().map(Value::String)) {
        cause["cause"] = thrown;
    }
    if let Some(reason) = &error.reason {
        cause["reason"] = json!(reason);
    }
    cause
}

impl OpenCodeFailure {
    /// This failure as the `cause` of another error.
    pub fn to_cause(&self) -> Value {
        match self {
            Self::Adapter(error) => error.to_cause(),
            Self::Runtime(error) => runtime_error_cause(error),
            Self::Timeout => json!({ "_tag": "TimeoutError", "message": "Operation timed out" }),
        }
    }
}

/// How long the session waits for OpenCode.
#[derive(Debug, Clone, Copy)]
pub struct OpenCodeSessionTimeouts {
    /// A Stop, a wake's decision, a prompt's admission, an answer and a held event.
    pub native_call: Duration,
    pub abort_descendants: Duration,
    /// Each step of stopping the native work of a closing session.
    pub close: Duration,
    pub mcp_status: Duration,
    /// Between two reads of an unknown admission status.
    pub admission_retry: Duration,
    /// How long an idle session has to start on a prompt that waits in its queue.
    pub queued_prompt: Duration,
    /// The first pause before a request of a still unknown session is routed again; it doubles.
    pub route_retry: Duration,
}

impl Default for OpenCodeSessionTimeouts {
    fn default() -> Self {
        Self {
            native_call: super::OPENCODE_STOP_CONFIRM_TIMEOUT,
            abort_descendants: Duration::from_secs(15),
            close: Duration::from_secs(1),
            mcp_status: Duration::from_secs(1),
            admission_retry: Duration::from_millis(250),
            queued_prompt: Duration::from_secs(5),
            route_retry: Duration::from_millis(200),
        }
    }
}

/// `events`: the session's one event queue.
pub struct OpenCodeEventSink {
    driver: String,
    /// `None` once the native event stream ended.
    sender: Mutex<Option<mpsc::UnboundedSender<ProviderAdapterV2Event>>>,
    receiver: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<ProviderAdapterV2Event>>>,
}

impl OpenCodeEventSink {
    pub fn new(driver: &str) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            driver: driver.to_owned(),
            sender: Mutex::new(Some(sender)),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
        }
    }

    /// `emitProviderEvent`.
    pub fn emit(&self, event: ProviderAdapterV2Event) {
        if let Some(sender) = lock(&self.sender).as_ref() {
            let _ = sender.send(event);
        }
    }

    /// `Queue.end(events)`: the queued events are still delivered.
    pub fn end(&self) {
        lock(&self.sender).take();
    }

    /// `Stream.fromEffectRepeat(Queue.take(events))`: several streams share the one queue.
    pub fn stream(&self) -> ProviderAdapterV2EventStream {
        stream::unfold(Arc::clone(&self.receiver), |receiver| async move {
            let event = receiver.lock().await.recv().await?;
            Some((Ok(event), receiver))
        })
        .boxed()
    }

    fn session(&self, provider_session: Value) {
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: self.driver.clone(),
                provider_session,
            },
        ));
    }

    pub fn thread(&self, provider_thread: Value) {
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: self.driver.clone(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
    }

    fn turn(&self, thread_id: &str, provider_turn: Value) {
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: self.driver.clone(),
                thread_id: Some(thread_id.to_owned()),
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
    }

    pub fn node(&self, node: Value) {
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver.clone(),
            node,
        }));
    }

    pub fn message(&self, message: Value) {
        self.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
            driver: self.driver.clone(),
            message,
        }));
    }

    pub fn turn_item(&self, turn_item: Value) {
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: self.driver.clone(),
            turn_item,
            session_scoped: None,
        }));
    }

    pub fn plan(&self, plan: Value) {
        self.emit(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
            driver: self.driver.clone(),
            plan,
        }));
    }

    fn subagent(&self, subagent: Value) {
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: self.driver.clone(),
            subagent,
        }));
    }

    fn app_thread_created(&self, app_thread: Value) {
        self.emit(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
            driver: self.driver.clone(),
            app_thread,
            create_only: None,
        }));
    }

    pub fn runtime_request(&self, thread_id: &str, runtime_request: Value) {
        self.emit(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: self.driver.clone(),
                thread_id: Some(thread_id.to_owned()),
                runtime_request,
            },
        ));
    }

    pub fn terminal(&self, terminal: TurnTerminal) {
        self.emit(ProviderAdapterV2Event::TurnTerminal(terminal));
    }
}

/// The maps and variables of `openSession`.
#[derive(Default)]
pub struct OpenCodeSessionState {
    pub session_entity: Value,
    pub native_stream_failure: Option<OrchestrationV2ProviderFailure>,
    /// Each native session once, in the order they were first seen.
    pub threads: Vec<Arc<OpenCodeThreadState>>,
    pub command_receipts: HashMap<String, watch::Sender<bool>>,
    /// The abort signals of the commands still generating, by native session.
    pub command_controllers: HashMap<String, Vec<watch::Sender<bool>>>,
    pub pending_requests: Vec<Arc<PendingOpenCodeRequest>>,
    /// Each native item once, in the order they were first seen.
    pub subagents: Vec<Arc<OpenCodeSubagentContext>>,
    pub subagents_by_child_session_id: HashMap<String, Arc<OpenCodeSubagentContext>>,
    pub related_session_owners: HashMap<String, Arc<OpenCodeThreadState>>,
    /// Busy children outlive parent settlement; keep their server open.
    pub busy_session_ids: HashSet<String>,
    /// A background task returns before its new child session reports busy.
    pub unstarted_session_ids: HashSet<String>,
    /// A child can error before any turn of it is projected; its next idle settles the launch.
    pub session_error_outcomes: HashMap<String, TerminalTurnStatus>,
    /// Remember settled requests across routing retries to prevent resurrection; only recent IDs
    /// matter.
    pub settled_native_request_ids: HashSet<String>,
    pub pending_child_request_routes: HashSet<String>,
    pub closing: bool,
    pub has_connected: bool,
    pub tasks: Vec<AbortHandle>,
    /// The session's scope ended; nothing starts any more.
    pub closed: bool,
}

impl OpenCodeSessionState {
    pub fn thread(&self, session_id: &str) -> Option<&Arc<OpenCodeThreadState>> {
        self.threads
            .iter()
            .find(|thread| thread.native_session_id == session_id)
    }

    /// `threads.get(sessionId) ?? relatedSessionOwners.get(sessionId)`.
    pub fn session_owner(&self, session_id: &str) -> Option<&Arc<OpenCodeThreadState>> {
        self.thread(session_id)
            .or_else(|| self.related_session_owners.get(session_id))
    }

    /// `threads.set(state.nativeSessionId, state)`.
    pub fn set_thread(&mut self, state: Arc<OpenCodeThreadState>) {
        let known = self
            .threads
            .iter_mut()
            .find(|thread| thread.native_session_id == state.native_session_id);
        match known {
            Some(known) => *known = state,
            None => self.threads.push(state),
        }
    }

    /// `rememberSettledRequest`.
    pub fn remember_settled_request(&mut self, native_request_id: &str) {
        if self.settled_native_request_ids.len() >= 2_048 {
            self.settled_native_request_ids.clear();
        }
        self.settled_native_request_ids
            .insert(native_request_id.to_owned());
    }

    /// No new turn can start: the session is closing or lost its event stream.
    pub fn has_ended(&self) -> bool {
        self.closing || self.native_stream_failure.is_some()
    }
}

/// The parts of [`OpenCodeSessionContext`] that methods read while the session runs. Its futures
/// are not `Sync`, so the opened session cannot hold the whole of it.
pub struct OpenCodeSessionServices {
    pub options: Arc<OpenCodeAdapterV2Options>,
    pub flavor: OpenCodeFlavor,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub cwd: String,
    pub client: SdkCallFn,
    pub url: String,
    pub server_password: Option<String>,
    pub external: bool,
    pub shared: bool,
    pub shared_process_key: String,
    pub orchestration_system_prompt: String,
    pub mcp_server_name: Option<String>,
    pub message_id_clock: Arc<Mutex<OpenCodeMessageClock>>,
    pub host: OpenCodeProviderHost,
    pub continuation_requests: ProviderContinuationRequests,
    pub log_protocol_event: OpenCodeProtocolLogger,
    pub log_warning: OpenCodeLogWarning,
    pub id_allocator: Arc<IdAllocatorV2>,
}

/// What the closures of `openSession` share.
pub struct OpenCodeSession {
    pub context: OpenCodeSessionServices,
    pub driver: String,
    pub timeouts: OpenCodeSessionTimeouts,
    /// `providerSession`: the session as it was when it opened.
    pub provider_session: Value,
    pub events: OpenCodeEventSink,
    /// Orders native events with turn installation, so a held wake replays before later events.
    pub event_permit: tokio::sync::Mutex<()>,
    pub finalizers: Mutex<Vec<BoxFuture<'static, ()>>>,
    pub closing: OnceCell<()>,
    variant_cache: Mutex<OpenCodeVariantCache>,
    state: Mutex<OpenCodeSessionState>,
}

/// The fields of a new `ActiveOpenCodeTurn` that differ between a root and a child turn.
pub struct NewOpenCodeTurn {
    pub is_root: bool,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub root_node_id: String,
    pub app_thread: Value,
    pub model_selection: ModelSelection,
    pub runtime_policy: Value,
    pub agent_instructions: String,
    pub provider_thread_id: String,
    pub run_ordinal: i64,
    pub started_at: String,
    pub provider_turn: Value,
    pub next_item_ordinal: i64,
    pub native_user_message_id: Option<String>,
    pub admission_message_id: Option<String>,
    pub admission: OpenCodePromptAdmission,
    pub admission_abort_controller: Option<watch::Sender<bool>>,
}

impl NewOpenCodeTurn {
    pub fn build(self) -> Arc<ActiveOpenCodeTurn> {
        Arc::new(ActiveOpenCodeTurn {
            is_root: self.is_root,
            thread_id: self.thread_id,
            run_id: self.run_id,
            root_node_id: self.root_node_id,
            app_thread: self.app_thread,
            model_selection: self.model_selection,
            runtime_policy: self.runtime_policy,
            agent_instructions: self.agent_instructions,
            provider_turn_id: id_of(&self.provider_turn).to_owned(),
            provider_thread_id: self.provider_thread_id,
            run_ordinal: self.run_ordinal,
            started_at: self.started_at,
            state: Mutex::new(ActiveOpenCodeTurnState {
                usage: super::make_open_code_turn_token_usage_accumulator(),
                item_ordinals: HashMap::new(),
                next_item_ordinal: self.next_item_ordinal,
                parts: Vec::new(),
                part_ids_by_message: HashMap::new(),
                tool_names_by_call_id: HashMap::new(),
                mcp_server_names: None,
                provider_turn: self.provider_turn,
                native_user_message_id: self.native_user_message_id,
                admission_message_id: self.admission_message_id,
                answered_prompt_ids: HashSet::new(),
                prompt_holds: 0,
                prior_wake_prompt_ids: HashSet::new(),
                prior_wake_settled: None,
                interrupted: false,
                finalized: false,
                context_overflow: None,
                plan_id: None,
                admission_reconciliation_generation: None,
                admission_uncertain: false,
                admission_status_sequence: 0,
                admission_settled: watch::Sender::new(false),
                admission_abort_controller: self.admission_abort_controller,
                retry: None,
            }),
            admission: Mutex::new(self.admission),
        })
    }
}

/// `itemOrdinal`.
pub fn item_ordinal(turn: &ActiveOpenCodeTurn, native_item_id: &str) -> i64 {
    let mut state = lock(&turn.state);
    if let Some(ordinal) = state.item_ordinals.get(native_item_id) {
        return *ordinal;
    }
    let ordinal = state.next_item_ordinal;
    state.next_item_ordinal += 1;
    state
        .item_ordinals
        .insert(native_item_id.to_owned(), ordinal);
    ordinal
}

/// `state.providerThread.id`.
pub fn provider_thread_id(state: &OpenCodeThreadState) -> String {
    id_of(&lock(&state.state).provider_thread).to_owned()
}

/// An execution node of `turn`, under its root.
pub fn turn_node(turn: &ActiveOpenCodeTurn, provider_thread_id: &str, fields: Value) -> Value {
    let base = json!({
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "parentNodeId": turn.root_node_id,
        "rootNodeId": turn.root_node_id,
        "countsForRun": false,
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
    });
    spread(&base, fields)
}

/// A turn item of `turn`.
pub fn turn_item_row(turn: &ActiveOpenCodeTurn, provider_thread_id: &str, fields: Value) -> Value {
    let base = json!({
        "threadId": turn.thread_id,
        "runId": turn.run_id,
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn.provider_turn_id,
        "parentItemId": null,
    });
    spread(&base, fields)
}

/// `turnTokenUsage` of a turn that ended with `status`.
fn turn_token_usage(turn: &ActiveOpenCodeTurnState, status: &str) -> Value {
    let usage = &turn.usage;
    if usage.part_ids.is_empty() {
        return json!({
            "usageScope": "main_agent",
            "usageStatus": "unavailable",
            "hasSubagents": usage.has_subagents,
        });
    }
    let is_complete =
        status == "completed" && usage.complete && usage.unresolved_steps_by_message_id.is_empty();
    json!({
        "usageScope": "main_agent",
        "usageStatus": if is_complete { "complete" } else { "partial" },
        "inputTokens": usage.input_tokens,
        "cachedInputTokens": usage.cached_input_tokens,
        "cacheCreationTokens": usage.cache_creation_tokens,
        "outputTokens": usage.output_tokens,
        "reasoningTokens": usage.reasoning_tokens,
        "hasSubagents": usage.has_subagents,
    })
}

/// A `task` call, and what `emitSubagent` reads from it.
struct TaskCall<'a> {
    state: &'a Arc<OpenCodeThreadState>,
    turn: &'a Arc<ActiveOpenCodeTurn>,
    part: &'a Value,
    prompt: String,
    title: Option<String>,
    now: String,
}

type VisitResult = Option<OpenCodeRuntimeError>;

impl OpenCodeSession {
    pub fn new(
        context: OpenCodeSessionContext,
        provider_session: Value,
        timeouts: OpenCodeSessionTimeouts,
    ) -> Self {
        let driver = context.flavor.text.driver.to_owned();
        Self {
            events: OpenCodeEventSink::new(&driver),
            driver,
            timeouts,
            event_permit: tokio::sync::Mutex::new(()),
            finalizers: Mutex::new(context.finalizers),
            closing: OnceCell::new(),
            variant_cache: Mutex::default(),
            state: Mutex::new(OpenCodeSessionState {
                session_entity: provider_session.clone(),
                ..OpenCodeSessionState::default()
            }),
            provider_session,
            context: OpenCodeSessionServices {
                options: context.options,
                flavor: context.flavor,
                input: context.input,
                cwd: context.cwd,
                client: context.client,
                url: context.url,
                server_password: context.server_password,
                external: context.external,
                shared: context.shared,
                shared_process_key: context.shared_process_key,
                orchestration_system_prompt: context.orchestration_system_prompt,
                mcp_server_name: context.mcp_server_name,
                message_id_clock: context.message_id_clock,
                host: context.host,
                continuation_requests: context.continuation_requests,
                log_protocol_event: context.log_protocol_event,
                log_warning: context.log_warning,
                id_allocator: context.id_allocator,
            },
        }
    }

    pub fn state(&self) -> MutexGuard<'_, OpenCodeSessionState> {
        lock(&self.state)
    }

    pub fn thread(&self, session_id: &str) -> Option<Arc<OpenCodeThreadState>> {
        self.state().thread(session_id).cloned()
    }

    /// `threads.values()`.
    pub fn threads(&self) -> Vec<Arc<OpenCodeThreadState>> {
        self.state().threads.clone()
    }

    /// `Effect.forkIn(scope)`; nothing starts once the session closed.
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

    pub fn log_warning(&self, message: &str, annotations: Value) {
        (self.context.log_warning)(message, annotations);
    }

    /// `Effect.ignore({ log: true })`.
    pub fn log_ignored(&self, message: &str, result: Result<(), OpenCodeFailure>) {
        if let Err(failure) = result {
            self.log_warning(
                message,
                json!({
                    "threadId": self.context.input.thread_id,
                    "cause": failure.to_cause(),
                }),
            );
        }
    }

    /// `providerRef`.
    pub fn provider_ref(&self, native_id: &str, strength: &str) -> Value {
        make_provider_ref(&self.driver, native_id, strength)
    }

    /// `permissionRules`.
    pub fn permission_rules(&self, policy: &Value) -> Vec<PermissionRule> {
        open_code_permission_rules(policy, self.context.mcp_server_name.as_deref())
    }

    /// `childPermissionRules`.
    pub fn child_permission_rules(
        &self,
        policy: &Value,
        child_rules: &[PermissionRule],
        previous_parent_rules: &[PermissionRule],
    ) -> Vec<PermissionRule> {
        open_code_child_permission_rules(
            policy,
            child_rules,
            previous_parent_rules,
            self.context.mcp_server_name.as_deref(),
        )
    }

    /// `resolveOpenCodeVariant` with `variantCache`. The read works on a copy, so the lock is not
    /// held while OpenCode answers.
    pub async fn resolve_variant(
        &self,
        model: &ParsedOpenCodeModelSlug,
        variant: Option<&str>,
    ) -> Option<String> {
        let mut cache = lock(&self.variant_cache).clone();
        let client = &self.context.client;
        let variant =
            resolve_open_code_variant(client, Some(model), variant, Some(&mut cache)).await;
        lock(&self.variant_cache).extend(cache);
        variant
    }

    /// `readOpenCodeCatalogModel` with `variantCache`, for what it leaves in the cache.
    pub async fn read_catalog_model(&self, model: &ParsedOpenCodeModelSlug) {
        let mut cache = lock(&self.variant_cache).clone();
        let client = &self.context.client;
        let read = read_open_code_catalog_model(
            client,
            Some(&mut cache),
            &model.provider_id,
            &model.model_id,
        );
        let _ = tokio::time::timeout(self.timeouts.native_call, read).await;
        lock(&self.variant_cache).extend(cache);
    }

    /// `sdkCall`.
    pub async fn sdk_call(
        &self,
        method: &'static str,
        parameters: Value,
    ) -> Result<Value, OpenCodeRuntimeError> {
        self.sdk_call_logged(method, parameters.clone(), Some(parameters))
            .await
    }

    /// `sdkCall` of a call whose logged payload is not its parameters.
    pub async fn sdk_call_logged(
        &self,
        method: &'static str,
        payload: Value,
        parameters: Option<Value>,
    ) -> Result<Value, OpenCodeRuntimeError> {
        let log = &self.context.log_protocol_event;
        log(OpenCodeProtocolLogEvent {
            direction: "outgoing",
            message_kind: "request",
            method: method.to_owned(),
            payload,
        })
        .await;
        let response = (self.context.client)(method, parameters).await?;
        log(OpenCodeProtocolLogEvent {
            direction: "incoming",
            message_kind: "response",
            method: method.to_owned(),
            payload: sdk_response_for_raw_log(&response),
        })
        .await;
        Ok(response)
    }

    /// The `data` of [`Self::sdk_call`].
    pub async fn sdk_data(
        &self,
        method: &'static str,
        parameters: Value,
    ) -> Result<Value, OpenCodeRuntimeError> {
        unwrap_data(method, self.sdk_call(method, parameters).await?)
    }

    /// `sdkCall` where a missing session is no failure.
    async fn call_if_found(
        &self,
        permits: &Semaphore,
        method: &'static str,
        session_id: &str,
    ) -> Result<Value, OpenCodeRuntimeError> {
        // The semaphore is never closed.
        let _permit = permits.acquire().await;
        match self
            .sdk_call(method, json!({ "sessionID": session_id }))
            .await
        {
            Err(error) if is_open_code_not_found(&error) => Ok(Value::Null),
            result => result,
        }
    }

    fn visit<'a>(
        &'a self,
        visited: &'a Mutex<HashSet<String>>,
        permits: &'a Semaphore,
        session_id: String,
        abort: bool,
    ) -> BoxFuture<'a, VisitResult> {
        Box::pin(async move {
            let first_failure = if abort {
                self.call_if_found(permits, "session.abort", &session_id)
                    .await
                    .err()
            } else {
                None
            };
            let children = match self
                .call_if_found(permits, "session.children", &session_id)
                .await
            {
                Ok(children) => children,
                Err(failure) => return first_failure.or(Some(failure)),
            };
            let fresh: Vec<String> = {
                let mut visited = lock(visited);
                children["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|child| id_of(child).to_owned())
                    .filter(|id| visited.insert(id.clone()))
                    .collect()
            };
            let failures: Vec<VisitResult> = stream::iter(fresh)
                .map(|child| self.visit(visited, permits, child, true))
                .buffered(8)
                .collect()
                .await;
            first_failure.or_else(|| failures.into_iter().flatten().next())
        })
    }

    /// `abortDescendants`.
    pub async fn abort_descendants(&self, root_id: &str) -> Result<(), OpenCodeFailure> {
        let visited = Mutex::new(HashSet::from([root_id.to_owned()]));
        let permits = Semaphore::new(8);
        let visit = self.visit(&visited, &permits, root_id.to_owned(), false);
        match tokio::time::timeout(self.timeouts.abort_descendants, visit).await? {
            Some(failure) => Err(failure.into()),
            None => Ok(()),
        }
    }

    /// `updateProviderSession`.
    pub fn update_provider_session(&self, status: &str, last_error: Option<&str>) {
        let mut state = self.state();
        state.session_entity = spread(
            &state.session_entity,
            json!({ "status": status, "lastError": last_error, "updatedAt": now_iso() }),
        );
        // Sent under the lock, so updates of two tasks arrive in the order they were made.
        self.events.session(state.session_entity.clone());
    }

    /// `updateProviderThread`.
    pub fn update_provider_thread(&self, state: &OpenCodeThreadState, patch: Value) {
        let mut fields = lock(&state.state);
        let patched = spread(&fields.provider_thread, patch);
        fields.provider_thread = spread(&patched, json!({ "updatedAt": now_iso() }));
        self.events.thread(fields.provider_thread.clone());
    }

    /// `emitProviderTurn`.
    pub fn emit_provider_turn(
        &self,
        state: &OpenCodeThreadState,
        turn: &ActiveOpenCodeTurn,
        status: &str,
        completed_at: Option<&str>,
    ) {
        let mut fields = lock(&state.state);
        let mut active = lock(&turn.state);
        let mut patch = json!({ "status": status, "completedAt": completed_at });
        if let Some(message_id) = &active.native_user_message_id {
            patch["nativeTurnRef"] = self.provider_ref(message_id, "weak");
        }
        if let Some(completed_at) = completed_at {
            patch["turnTokenUsage"] = turn_token_usage(&active, status);
            let context_window = lock(&self.variant_cache)
                .get(turn.model_selection.model.trim())
                .and_then(|entry| entry.as_ref()?.context_window);
            let usage = open_code_context_usage(
                active.usage.last_step.as_ref(),
                context_window,
                completed_at,
            );
            if let Some(usage) = usage {
                patch["tokenUsage"] = usage;
            }
        }
        active.provider_turn = spread(&active.provider_turn, patch);
        let provider_turn = active.provider_turn.clone();
        set_by_id(&mut fields.provider_turns, provider_turn.clone());
        self.events.turn(&turn.thread_id, provider_turn);
    }

    /// `emitTextPart`.
    pub fn emit_text_part(
        &self,
        state: &OpenCodeThreadState,
        turn: &ActiveOpenCodeTurn,
        part: &Value,
        force_completed: bool,
    ) {
        let is_text = part["type"] == "text";
        if is_text && (part["ignored"] == true || part["synthetic"] == true) {
            return;
        }
        let text = str_field(part, "text").unwrap_or_default();
        if text.is_empty() {
            return;
        }
        // Completion replays parts that may predate the retry.
        if !force_completed {
            self.settle_retry(state, turn);
        }
        let emitted_at = now_iso();
        let part_id = id_of(part);
        let time = &part["time"];
        let is_completed = force_completed || time.get("end").is_some();
        let started_at = date_time_from_epoch(time.get("start"), &emitted_at);
        let completed_at = is_completed.then(|| date_time_from_epoch(time.get("end"), &emitted_at));
        let status = if is_completed { "completed" } else { "running" };
        let kind = if is_text {
            "assistant_message"
        } else {
            "reasoning"
        };
        let native_item_ref = self.provider_ref(part_id, "strong");
        let node_id = id_allocator::node(&self.driver, part_id);
        let ordinal = item_ordinal(turn, part_id);
        let thread_id = provider_thread_id(state);
        self.events.node(turn_node(
            turn,
            &thread_id,
            json!({
                "id": node_id,
                "kind": kind,
                "status": status,
                "nativeItemRef": native_item_ref,
                "startedAt": started_at,
                "completedAt": completed_at,
            }),
        ));
        let mut item = json!({
            "id": id_allocator::turn_item(&self.driver, part_id),
            "nodeId": node_id,
            "nativeItemRef": native_item_ref,
            "ordinal": ordinal,
            "status": status,
            "title": null,
            "startedAt": started_at,
            "completedAt": completed_at,
            "updatedAt": emitted_at,
            "type": kind,
            "text": text,
            "streaming": !is_completed,
        });
        if is_text {
            let message_id = id_allocator::message(&self.driver, part_id);
            self.events.message(json!({
                "createdBy": "agent",
                "creationSource": "provider",
                "id": message_id,
                "threadId": turn.thread_id,
                "runId": turn.run_id,
                "nodeId": node_id,
                "role": "assistant",
                "text": text,
                "attachments": [],
                "streaming": !is_completed,
                "createdAt": started_at,
                "updatedAt": emitted_at,
            }));
            item["messageId"] = json!(message_id);
        }
        self.events.turn_item(turn_item_row(turn, &thread_id, item));
    }

    /// `storedUserMessagePosition`. A child turn's ordinal never exceeds its user message's
    /// position in the session, and that position survives restarts, so it stays above every
    /// ordinal allocated before.
    pub async fn stored_user_message_position(
        &self,
        child_session_id: &str,
        message_id: &str,
    ) -> Result<i64, OpenCodeRuntimeError> {
        let messages = self
            .sdk_data("session.messages", json!({ "sessionID": child_session_id }))
            .await?;
        let user_message_ids: Vec<&str> = messages
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["info"]["role"] == "user")
            .map(|entry| id_of(&entry["info"]))
            .collect();
        let index = user_message_ids
            .iter()
            .position(|id| *id == message_id)
            .unwrap_or(user_message_ids.len());
        Ok(i64::try_from(index).unwrap_or(i64::MAX - 1) + 1)
    }

    /// The context of a task call, made on its first event.
    fn subagent_context(&self, call: &TaskCall<'_>) -> Arc<OpenCodeSubagentContext> {
        let part_id = id_of(call.part);
        let mut session = self.state();
        let known = session
            .subagents
            .iter()
            .find(|context| context.native_item_id == part_id);
        if let Some(context) = known {
            return Arc::clone(context);
        }
        let context = Arc::new(OpenCodeSubagentContext {
            native_item_id: part_id.to_owned(),
            node_id: id_allocator::node(&self.driver, part_id),
            parent_state: Arc::clone(call.state),
            parent_turn: Arc::clone(call.turn),
            prompt: call.prompt.clone(),
            title: call.title.clone(),
            started_at: tool_started_at(call.part, &call.now),
            state: Mutex::new(OpenCodeSubagentState::default()),
        });
        session.subagents.push(Arc::clone(&context));
        context
    }

    /// Registers the child session a task call has just named, and projects its thread.
    async fn adopt_child_session(
        &self,
        call: &TaskCall<'_>,
        context: &Arc<OpenCodeSubagentContext>,
        child_session_id: &str,
    ) -> Result<(), OpenCodeRuntimeError> {
        let (turn, now) = (call.turn, &call.now);
        let allocator = &self.context.id_allocator;
        let child_thread_id = allocator.subagent_thread(&self.driver, None, child_session_id);
        let child_provider_thread_id = open_code_provider_thread_id(&self.driver, child_session_id);
        let model = {
            let mut session = self.state();
            session
                .subagents_by_child_session_id
                .insert(child_session_id.to_owned(), Arc::clone(context));
            session
                .related_session_owners
                .insert(child_session_id.to_owned(), Arc::clone(call.state));
            let mut child = lock(&context.state);
            child.child_session_id = Some(child_session_id.to_owned());
            child.child_thread_id = Some(child_thread_id.clone());
            child.child_provider_thread_id = Some(child_provider_thread_id.clone());
            child.model.clone()
        };
        let instance_id = &self.context.options.instance_id;
        let child_thread = make_subagent_child_thread(&MakeSubagentChildThreadInput {
            parent_thread: turn.app_thread.clone(),
            child_thread_id: child_thread_id.clone(),
            parent_node_id: context.node_id.clone(),
            active_provider_thread_id: Some(child_provider_thread_id.clone()),
            provider_instance_id: instance_id.clone(),
            model_selection: json!({
                "instanceId": instance_id,
                "model": model.as_ref().unwrap_or(&turn.model_selection.model),
            }),
            title: subagent_thread_title(&SubagentThreadTitleInput {
                parent_title: str_field(&turn.app_thread, "title")
                    .unwrap_or_default()
                    .to_owned(),
                title: call.title.clone(),
                prompt: call.prompt.clone(),
                ordinal: item_ordinal(turn, id_of(call.part)),
            }),
            now: json!(now),
            created_by: json!("agent"),
            creation_source: json!("provider"),
        });
        let child_provider_thread = json!({
            "id": child_provider_thread_id,
            "driver": self.driver,
            "providerInstanceId": instance_id,
            "providerSessionId": self.context.input.provider_session_id,
            "appThreadId": child_thread_id,
            "ownerNodeId": context.node_id,
            "nativeThreadRef": self.provider_ref(child_session_id, "strong"),
            "nativeConversationHeadRef": null,
            "status": "active",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": now,
            "updatedAt": now,
        });
        let native_child_session = self
            .sdk_data("session.get", json!({ "sessionID": child_session_id }))
            .await?;
        let child_permission = self.child_permission_rules(
            &turn.runtime_policy,
            &permission_ruleset(native_child_session.get("permission")).unwrap_or_default(),
            &[],
        );
        self.sdk_call(
            "session.update",
            json!({
                "sessionID": child_session_id,
                "permission": permission_json(&child_permission),
            }),
        )
        .await?;
        // A Task call with task_id resumes the child, whose earlier turns already hold ordinals.
        let resumed_child = self
            .thread(child_session_id)
            .filter(|known| known.parent_subagent.is_some());
        let (next_child_turn_ordinal, message_roles, user_message_ids) = match resumed_child {
            Some(resumed) => {
                let mut resumed = lock(&resumed.state);
                (
                    resumed.next_child_turn_ordinal,
                    std::mem::take(&mut resumed.message_roles),
                    std::mem::take(&mut resumed.user_message_ids),
                )
            }
            None => {
                let resumes = record_string(&tool_input(call.part), &["task_id"]);
                let next = (resumes.as_deref() != Some(child_session_id)).then_some(1);
                (next, HashMap::new(), Vec::new())
            }
        };
        self.state().set_thread(Arc::new(OpenCodeThreadState {
            native_session_id: child_session_id.to_owned(),
            parent_subagent: Some(Arc::clone(context)),
            lifecycle_permit: tokio::sync::Mutex::new(()),
            state: Mutex::new(OpenCodeThreadFields {
                provider_thread: child_provider_thread.clone(),
                app_thread: Some(child_thread.clone()),
                active_turn: None,
                provider_turns: Vec::new(),
                runtime_requests: Vec::new(),
                message_roles,
                user_message_ids,
                next_child_turn_ordinal,
                next_admission_generation: 1,
                wake: None,
                permission: child_permission,
                inherited_permission: self.permission_rules(&turn.runtime_policy),
            }),
        }));
        self.events.app_thread_created(child_thread);
        self.events.thread(child_provider_thread);
        Ok(())
    }

    /// `emitSubagent`.
    pub async fn emit_subagent(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        part: &Value,
        child_outcome: Option<TerminalTurnStatus>,
    ) -> Result<(), OpenCodeRuntimeError> {
        let part_id = id_of(part);
        lock(&turn.state).usage.has_subagents = true;
        let input = tool_input(part);
        let call = TaskCall {
            state,
            turn,
            part,
            prompt: record_string(&input, &["prompt"]).unwrap_or_default(),
            title: tool_title(part).or_else(|| record_string(&input, &["description"])),
            now: now_iso(),
        };
        let context = self.subagent_context(&call);
        let new_child = {
            let mut child = lock(&context.state);
            if let Some(model) = tool_model(part) {
                child.model = Some(model);
            }
            task_session_id(part).filter(|_| child.child_session_id.is_none())
        };
        if let Some(child_session_id) = new_child {
            self.adopt_child_session(&call, &context, &child_session_id)
                .await?;
        }
        let TaskCall {
            prompt, title, now, ..
        } = call;
        let ordinal = item_ordinal(turn, part_id);
        let parent_provider_thread_id = provider_thread_id(state);
        let native_item_ref = self.provider_ref(part_id, "strong");
        // Decided and sent under the lock, so a Stop's outcome is not followed by an older one.
        let session = self.state();
        let mut child = lock(&context.state);
        if part["state"]["status"] == "completed"
            && let Some(output) = tool_output(part)
        {
            child.result = Some(output);
        }
        let (launch_node, launch_item) = tool_status(part);
        let still_works = child.child_session_id.as_ref().is_some_and(|id| {
            session.busy_session_ids.contains(id) || session.unstarted_session_ids.contains(id)
        });
        let is_launched = child_outcome.is_none() && launch_item == "completed" && still_works;
        child.launch = is_launched.then(|| part.clone());
        let (node_status, item_status, completed_at) = match child_outcome {
            _ if is_launched => ("running", "running", None),
            None => (launch_node, launch_item, tool_completed_at(part, &now)),
            Some(outcome) => (outcome.as_str(), outcome.as_str(), Some(now.clone())),
        };
        self.events.node(turn_node(
            turn,
            child
                .child_provider_thread_id
                .as_ref()
                .unwrap_or(&parent_provider_thread_id),
            json!({
                "id": context.node_id,
                "kind": "subagent",
                "status": node_status,
                "nativeItemRef": native_item_ref,
                "startedAt": context.started_at,
                "completedAt": completed_at,
            }),
        ));
        self.events.subagent(json!({
            "id": context.node_id,
            "threadId": turn.thread_id,
            "runId": turn.run_id,
            "parentNodeId": turn.root_node_id,
            "origin": "provider_native",
            "createdBy": "agent",
            "driver": self.driver,
            "providerInstanceId": self.context.options.instance_id,
            "providerThreadId": child.child_provider_thread_id,
            "childThreadId": child.child_thread_id,
            "nativeTaskRef": native_item_ref,
            "prompt": prompt,
            "title": title,
            "model": child.model,
            "status": item_status,
            "result": child.result,
            "startedAt": context.started_at,
            "completedAt": completed_at,
            "updatedAt": now,
        }));
        self.events.turn_item(turn_item_row(
            turn,
            &parent_provider_thread_id,
            json!({
                "id": id_allocator::turn_item(&self.driver, part_id),
                "nodeId": context.node_id,
                "nativeItemRef": native_item_ref,
                "ordinal": ordinal,
                "status": item_status,
                "title": title,
                "startedAt": context.started_at,
                "completedAt": completed_at,
                "updatedAt": now,
                "type": "subagent",
                "subagentId": context.node_id,
                "origin": "provider_native",
                "driver": self.driver,
                "providerInstanceId": self.context.options.instance_id,
                "childThreadId": child.child_thread_id,
                "prompt": prompt,
                "result": child.result,
            }),
        ));
        Ok(())
    }
}

/// The ownership a new assistant message has in `turn`, from the prompt it answers.
pub fn assistant_ownership(
    turn: &ActiveOpenCodeTurnState,
    message: &Value,
) -> OpenCodeAssistantOwnership {
    let prior = turn
        .usage
        .assistant_ownership_by_message_id
        .get(id_of(message));
    if let Some(prior) = prior
        && *prior != OpenCodeAssistantOwnership::Unknown
    {
        return *prior;
    }
    match str_field(message, "parentID").filter(|parent| !parent.is_empty()) {
        None => OpenCodeAssistantOwnership::Unknown,
        Some(parent) if turn.usage.prompt_message_ids.contains(parent) => {
            OpenCodeAssistantOwnership::Owned
        }
        Some(_) => OpenCodeAssistantOwnership::Other,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn keeps_the_place_of_an_entry_that_is_set_again() {
        let mut entries = vec![json!({ "id": "a" }), json!({ "id": "b" })];
        set_by_id(&mut entries, json!({ "id": "a", "status": "done" }));
        set_by_id(&mut entries, json!({ "id": "c" }));
        assert_eq!(
            entries,
            [
                json!({ "id": "a", "status": "done" }),
                json!({ "id": "b" }),
                json!({ "id": "c" }),
            ]
        );
    }

    #[test]
    fn makes_the_ids_of_the_typescript_allocator() {
        assert_eq!(
            id_allocator::node("opencode", "prt_1/2"),
            "node:provider:opencode:native-item:prt_1%2F2"
        );
        assert_eq!(
            id_allocator::provider_turn("opencode", "ses:attempt:1"),
            "provider-turn:provider:opencode:native-turn:ses%3Aattempt%3A1"
        );
        let plan = id_allocator::allocate_plan("opencode", "thread-1", None);
        assert!(plan.starts_with("plan:thread:thread-1:provider:opencode:"));
        let request = id_allocator::allocate_runtime_request("opencode", "turn-1", "per_1");
        assert!(request.starts_with(
            "runtime-request:provider:opencode:provider-turn:turn-1:native-request:per_1:"
        ));
    }

    #[test]
    fn reads_a_permission_ruleset() {
        let rules = json!([{ "permission": "bash", "pattern": "*", "action": "ask" }]);
        let read = permission_ruleset(Some(&rules)).unwrap();
        assert_eq!(read, [PermissionRule::new("bash", "*", "ask")]);
        assert_eq!(permission_json(&read), rules);
        assert_eq!(permission_ruleset(None), None);
    }

    #[tokio::test]
    async fn delivers_queued_events_before_the_stream_ends() {
        let sink = OpenCodeEventSink::new("opencode");
        sink.node(json!({ "id": "node-1" }));
        sink.end();
        sink.node(json!({ "id": "node-2" }));
        let events: Vec<_> = sink.stream().collect().await;
        assert_eq!(events.len(), 1);
    }
}

#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 305–605 (part 2): the turn,
//! subagent, wake, thread and request state, prompt admission, the adapter's options, the
//! protocol log and the value readers.
//!
//! State is shared through `Arc`, and `===` on it is `Arc::ptr_eq`. Its locks are short, never held
//! across an `.await`, and taken in the order thread, turn, admission.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use ortres_shared::error_tag::cause_error_tag;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::open_code_retry::ActiveOpenCodeRetry;
use super::{OPENCODE_PROVIDER, OPENCODE_SDK_PROTOCOL, OpenCodeTurnTokenUsageAccumulator};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_native_protocol_logging::{
    structural_protocol_method, summarize_native_protocol_payload,
};
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::EventNdjsonWriteFn;
use crate::provider_failure::encode_uri_component;
use crate::provider_opencode::server_gateway::OpenCodeGatewaySource;
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_open_code_runtime_permissions::PermissionRule;
use crate::provider_opencode::server_open_code_server_owner::{
    EnvironmentKeyFn, OpenCodeServerOwner, PrepareEnvironment,
};
use crate::provider_opencode::server_text_generation::{OPENCODE_TEXT_FLAVOR, OpenCodeTextFlavor};
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::provider_options::ModelSelection;

/// `OpenCodeAdmissionSignal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeAdmissionSignal {
    Accepted,
    AssistantCompleted,
    Busy,
    Idle,
    UserMessage,
}

/// `OpenCodeAdmissionAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeAdmissionAction {
    Hold,
    ReconcileIdle,
    Release,
}

/// The admission fields of `ActiveOpenCodeTurn` these functions work on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenCodePromptAdmission {
    pub generation: u64,
    pub pending: bool,
    pub accepted: bool,
    pub message_observed: bool,
    pub idle_during_admission: bool,
}

/// `ActiveOpenCodeTurn`.
pub struct ActiveOpenCodeTurn {
    pub is_root: bool,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub root_node_id: String,
    pub app_thread: Value,
    pub model_selection: ModelSelection,
    /// `ProviderAdapterV2RuntimePolicy` as JSON, as the permission rules take it.
    pub runtime_policy: Value,
    pub agent_instructions: String,
    pub provider_turn_id: String,
    pub provider_thread_id: String,
    pub run_ordinal: i64,
    pub started_at: String,
    pub state: Mutex<ActiveOpenCodeTurnState>,
    pub admission: Mutex<OpenCodePromptAdmission>,
}

/// What changes during an `ActiveOpenCodeTurn`.
pub struct ActiveOpenCodeTurnState {
    pub usage: OpenCodeTurnTokenUsageAccumulator,
    pub item_ordinals: HashMap<String, i64>,
    pub next_item_ordinal: i64,
    /// The parts other than tools, each `id` once, in the order they were first seen.
    pub parts: Vec<Value>,
    pub part_ids_by_message: HashMap<String, Vec<String>>,
    pub tool_names_by_call_id: HashMap<String, String>,
    pub mcp_server_names: Option<Vec<String>>,
    pub provider_turn: Value,
    pub native_user_message_id: Option<String>,
    pub admission_message_id: Option<String>,
    /// The user messages that assistant messages of this turn name as their parent.
    pub answered_prompt_ids: HashSet<String>,
    /// How often the turn stayed open for a prompt the session had not read when it went idle.
    pub prompt_holds: u64,
    pub prior_wake_prompt_ids: HashSet<String>,
    pub prior_wake_settled: Option<watch::Sender<bool>>,
    pub interrupted: bool,
    pub finalized: bool,
    pub context_overflow: Option<Value>,
    pub plan_id: Option<String>,
    pub admission_reconciliation_generation: Option<u64>,
    pub admission_uncertain: bool,
    pub admission_status_sequence: u64,
    pub admission_settled: watch::Sender<bool>,
    pub admission_abort_controller: Option<watch::Sender<bool>>,
    /// OpenCode's retry for the current turn, while its `session.status` says `retry`.
    pub retry: Option<ActiveOpenCodeRetry>,
}

/// `OpenCodeSubagentContext`.
pub struct OpenCodeSubagentContext {
    pub native_item_id: String,
    pub node_id: String,
    pub parent_state: Arc<OpenCodeThreadState>,
    pub parent_turn: Arc<ActiveOpenCodeTurn>,
    pub prompt: String,
    pub title: Option<String>,
    pub started_at: String,
    pub state: Mutex<OpenCodeSubagentState>,
}

/// What changes in an `OpenCodeSubagentContext`.
#[derive(Debug, Clone, Default)]
pub struct OpenCodeSubagentState {
    pub child_session_id: Option<String>,
    pub child_thread_id: Option<String>,
    pub child_provider_thread_id: Option<String>,
    pub model: Option<String>,
    pub result: Option<String>,
    /// A background task call returns at launch; held here until its child session stops.
    pub launch: Option<Value>,
}

/// `OpenCodeWake`: root work OpenCode began with no T3 turn, such as a background task's result;
/// held until a run admits it.
pub struct OpenCodeWake {
    /// `None` until it is decided.
    pub admission: watch::Sender<Option<bool>>,
    pub state: Mutex<OpenCodeWakeState>,
}

/// What changes in an `OpenCodeWake`.
pub struct OpenCodeWakeState {
    pub events: Vec<Value>,
    /// A user message alone can be a late update; only a busy root is work worth a run.
    pub offered: bool,
    pub cancelling: bool,
    pub settled: watch::Sender<bool>,
}

/// `OpenCodeThreadState`.
pub struct OpenCodeThreadState {
    pub native_session_id: String,
    pub parent_subagent: Option<Arc<OpenCodeSubagentContext>>,
    pub lifecycle_permit: tokio::sync::Mutex<()>,
    pub state: Mutex<OpenCodeThreadFields>,
}

/// What changes in an `OpenCodeThreadState`.
pub struct OpenCodeThreadFields {
    pub provider_thread: Value,
    pub app_thread: Option<Value>,
    pub active_turn: Option<Arc<ActiveOpenCodeTurn>>,
    /// Each `id` once, in the order they were first seen.
    pub provider_turns: Vec<Value>,
    /// Each `id` once, in the order they were first seen.
    pub runtime_requests: Vec<Value>,
    /// `"user"`, `"assistant"` or `"summary"` by message.
    pub message_roles: HashMap<String, String>,
    pub user_message_ids: Vec<String>,
    /// `None`: a child resumed after a restart, whose next ordinal is recovered from OpenCode.
    pub next_child_turn_ordinal: Option<i64>,
    pub next_admission_generation: u64,
    pub wake: Option<Arc<OpenCodeWake>>,
    pub permission: Vec<PermissionRule>,
    /// Parent rules last written into this child's `permission`; empty for root sessions.
    pub inherited_permission: Vec<PermissionRule>,
}

/// `OpenCodeRequestOwner`.
pub struct OpenCodeRequestOwner {
    pub state: Arc<OpenCodeThreadState>,
    pub turn: Arc<ActiveOpenCodeTurn>,
    pub subagent: Option<Arc<OpenCodeSubagentContext>>,
}

/// `topLevelRequestOwner`.
pub fn top_level_request_owner(state: &Arc<OpenCodeThreadState>) -> Option<OpenCodeRequestOwner> {
    let mut owner = Arc::clone(state);
    let mut subagent = None;
    while let Some(parent) = owner.parent_subagent.clone() {
        owner = Arc::clone(&parent.parent_state);
        subagent = Some(parent);
    }
    let turn = owner
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .active_turn
        .clone()?;
    Some(OpenCodeRequestOwner {
        state: owner,
        turn,
        subagent,
    })
}

/// `PendingOpenCodeRequest`.
pub struct PendingOpenCodeRequest {
    pub request_id: String,
    pub native_request_id: String,
    pub native_session_id: String,
    pub turn: Arc<ActiveOpenCodeTurn>,
    pub state: Arc<OpenCodeThreadState>,
    pub node_id: String,
    pub parent_node_id: String,
    pub turn_item_id: String,
    /// An `OpenCodePermissionRequestKind`, or `"user_input"`.
    pub request_kind: String,
    pub created_at: String,
    pub permission: Option<Value>,
    pub question: Option<Value>,
}

/// `OpenCodeFlavor.moveSession`: the server URL and password, the session and the directory.
pub type MoveSessionFn = Arc<
    dyn Fn(OpenCodeMoveSessionInput) -> BoxFuture<'static, Result<(), OpenCodeRuntimeError>>
        + Send
        + Sync,
>;

/// The input of `moveSession`.
#[derive(Clone)]
pub struct OpenCodeMoveSessionInput {
    pub url: String,
    pub server_password: Option<String>,
    pub session_id: String,
    pub directory: String,
}

/// `OpenCodeFlavor.onSessionError`, given the error's message and the model.
pub type OnSessionErrorFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// The `OpenCodeFlavor` fields the adapter reads.
#[derive(Clone)]
pub struct OpenCodeFlavor {
    /// `driver`, `name` and `optionIds`.
    pub text: OpenCodeTextFlavor,
    /// For a fork that runs a session where it was created, whatever directory a request names.
    pub move_session: Option<MoveSessionFn>,
    pub on_session_error: Option<OnSessionErrorFn>,
    /// Runs after the inference gateway's, for each server process Ortres starts.
    pub prepare_environment: Option<PrepareEnvironment>,
    /// When this changes, an idle server is replaced.
    pub environment_key: Option<EnvironmentKeyFn>,
    /// Changes a `ServerProvider` before it is published.
    pub present: Option<PresentProviderFn>,
}

pub type PresentProviderFn = Arc<dyn Fn(&mut serde_json::Map<String, Value>) + Send + Sync>;

/// `OPENCODE_FLAVOR`.
pub const OPENCODE_FLAVOR: OpenCodeFlavor = OpenCodeFlavor {
    text: OPENCODE_TEXT_FLAVOR,
    move_session: None,
    on_session_error: None,
    prepare_environment: None,
    environment_key: None,
    present: None,
};

/// `OpenCodeAdapterV2Options`.
#[derive(Clone)]
pub struct OpenCodeAdapterV2Options {
    pub instance_id: String,
    pub settings: OpenCodeSettings,
    pub environment: ProcessEnv,
    /// `None` means unmanaged.
    pub gateway: Option<Arc<dyn OpenCodeGatewaySource>>,
    /// The instance's pooled `serve`, shared with text generation and status probes. Without a
    /// configured server URL, every session borrows it; absent, the adapter pools its own.
    pub server_owner: Option<Arc<OpenCodeServerOwner>>,
    pub native_event_logger: Option<EventNdjsonWriteFn>,
    /// `None` means [`OPENCODE_FLAVOR`].
    pub flavor: Option<OpenCodeFlavor>,
}

/// `advanceOpenCodePromptAdmission`.
pub fn advance_open_code_prompt_admission(
    admission: &mut OpenCodePromptAdmission,
    signal: OpenCodeAdmissionSignal,
) -> OpenCodeAdmissionAction {
    if !admission.pending {
        return OpenCodeAdmissionAction::Release;
    }
    match signal {
        OpenCodeAdmissionSignal::AssistantCompleted => {
            admission.accepted = true;
            admission.message_observed = true;
            admission.pending = false;
            return OpenCodeAdmissionAction::Release;
        }
        OpenCodeAdmissionSignal::Idle => {
            admission.idle_during_admission = true;
            return OpenCodeAdmissionAction::Hold;
        }
        OpenCodeAdmissionSignal::Accepted => admission.accepted = true,
        OpenCodeAdmissionSignal::Busy | OpenCodeAdmissionSignal::UserMessage => {
            admission.message_observed = true;
        }
    }
    if !admission.accepted || !admission.message_observed {
        return OpenCodeAdmissionAction::Hold;
    }
    if admission.idle_during_admission {
        return OpenCodeAdmissionAction::ReconcileIdle;
    }
    admission.pending = false;
    OpenCodeAdmissionAction::Release
}

/// `cancelOpenCodePromptAdmission`.
pub fn cancel_open_code_prompt_admission(
    admission: &mut OpenCodePromptAdmission,
    next_generation: u64,
) {
    admission.generation = next_generation;
    admission.pending = false;
}

/// What `readStatus` and `reconcileOpenCodePromptAdmissionStatus` answer; only the latter is
/// `Stale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeAdmissionStatus {
    Busy,
    Idle,
    Unknown,
    Stale,
}

const ADMISSION_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// `reconcileOpenCodePromptAdmissionStatus`.
pub async fn reconcile_open_code_prompt_admission_status(
    admission: &Mutex<OpenCodePromptAdmission>,
    generation: u64,
    read_status: impl Future<Output = OpenCodeAdmissionStatus> + Send,
) -> OpenCodeAdmissionStatus {
    let deadline = tokio::time::sleep(ADMISSION_STATUS_TIMEOUT);
    reconcile_until(admission, generation, read_status, deadline).await
}

async fn reconcile_until(
    admission: &Mutex<OpenCodePromptAdmission>,
    generation: u64,
    read_status: impl Future<Output = OpenCodeAdmissionStatus> + Send,
    deadline: impl Future<Output = ()> + Send,
) -> OpenCodeAdmissionStatus {
    let is_stale = |admission: &OpenCodePromptAdmission| {
        admission.generation != generation || !admission.pending
    };
    if is_stale(&lock_admission(admission)) {
        return OpenCodeAdmissionStatus::Stale;
    }
    let status = tokio::select! {
        biased;
        status = read_status => status,
        () = deadline => OpenCodeAdmissionStatus::Unknown,
    };
    let mut admission = lock_admission(admission);
    if is_stale(&admission) {
        return OpenCodeAdmissionStatus::Stale;
    }
    if status != OpenCodeAdmissionStatus::Unknown {
        admission.pending = false;
    }
    status
}

fn lock_admission(
    admission: &Mutex<OpenCodePromptAdmission>,
) -> MutexGuard<'_, OpenCodePromptAdmission> {
    admission.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `comparableDirectory`.
pub fn comparable_directory(directory: &str) -> String {
    directory
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

/// `isCompactionSummary`: the summary a compaction writes for the model, stored as an assistant
/// message.
pub fn is_compaction_summary(message: &Value) -> bool {
    message["role"] == "assistant" && message["summary"] == true
}

/// `OpenCodeProtocolLogEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeProtocolLogEvent {
    /// `"incoming"` or `"outgoing"`.
    pub direction: &'static str,
    /// `"request"`, `"response"`, `"notification"` or `"error"`.
    pub message_kind: &'static str,
    pub method: String,
    pub payload: Value,
}

/// `formatOpenCodeProtocolLogPayload`.
fn format_open_code_protocol_log_payload(event: &OpenCodeProtocolLogEvent) -> Value {
    json!({
        "direction": event.direction,
        "messageKind": event.message_kind,
        "method": structural_protocol_method(&event.method),
        "payload": summarize_native_protocol_payload(&event.payload),
    })
}

/// `Effect.logWarning`, with its annotations.
pub type OpenCodeLogWarning = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// What `makeOpenCodeProtocolLogger` returns.
pub type OpenCodeProtocolLogger =
    Arc<dyn Fn(OpenCodeProtocolLogEvent) -> BoxFuture<'static, ()> + Send + Sync>;

/// The input of `makeOpenCodeProtocolLogger`.
#[derive(Clone)]
pub struct OpenCodeProtocolLoggerInput {
    /// `None` means OpenCode's own driver.
    pub driver: Option<String>,
    pub native_event_logger: Option<EventNdjsonWriteFn>,
    pub provider_instance_id: String,
    pub provider_session_id: String,
    pub thread_id: String,
    pub log_warning: OpenCodeLogWarning,
}

/// `idAllocator.allocate.rawEvent`.
fn allocate_raw_event(provider_session_id: &str, method: &str) -> String {
    format!(
        "raw-event:provider-session:{}:method:{}:{}",
        encode_uri_component(provider_session_id),
        encode_uri_component(method),
        uuid::Uuid::new_v4()
    )
}

pub(super) fn now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    iso_from_epoch_ms(now)
}

/// `makeOpenCodeProtocolLogger`.
pub fn make_open_code_protocol_logger(
    input: OpenCodeProtocolLoggerInput,
) -> OpenCodeProtocolLogger {
    Arc::new(move |event| {
        // Per-token deltas; the part's final message.part.updated is still logged.
        let write = input
            .native_event_logger
            .clone()
            .filter(|_| event.method != "message.part.delta");
        let Some(write) = write else {
            return Box::pin(async {});
        };
        let provider = input.driver.as_deref().unwrap_or(OPENCODE_PROVIDER);
        let observed_at = now_iso();
        let method = structural_protocol_method(&event.method);
        let record = json!({
            "observedAt": observed_at,
            "event": {
                "id": allocate_raw_event(&input.provider_session_id, &method),
                "kind": "protocol",
                "protocol": OPENCODE_SDK_PROTOCOL,
                "provider": provider,
                "providerInstanceId": input.provider_instance_id,
                "providerSessionId": input.provider_session_id,
                "createdAt": observed_at,
                "threadId": input.thread_id,
                "payload": format_open_code_protocol_log_payload(&event),
            },
        });
        let annotations = json!({ "provider": provider, "threadId": input.thread_id });
        let log_warning = Arc::clone(&input.log_warning);
        let thread_id = input.thread_id.clone();
        Box::pin(async move {
            let Err(error) = write(record, thread_id).await else {
                return;
            };
            let cause = json!({ "reasons": [{ "_tag": "Fail", "error": error }] });
            let mut annotations = annotations;
            annotations["errorTag"] = json!(cause_error_tag(&cause));
            annotations["reasonCount"] = json!(1);
            log_warning("Failed to write native OpenCode event log.", annotations);
        })
    })
}

/// `makeProtocolError`.
pub fn protocol_error(
    driver: &str,
    detail: impl Into<String>,
    payload: Option<Value>,
) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: driver.to_owned(),
        detail: detail.into(),
        reason: None,
        payload: payload.map(Box::new),
        cause: None,
    }
}

/// `nativeThreadId`.
pub fn native_thread_id(provider_thread: &Value) -> Result<String, ProviderAdapterV2Error> {
    provider_thread["nativeThreadRef"]["nativeId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| {
            let id = provider_thread["id"].as_str().unwrap_or_default();
            protocol_error(
                provider_thread["driver"].as_str().unwrap_or_default(),
                format!("Provider thread {id} has no OpenCode session id"),
                None,
            )
        })
}

/// The furthest a JavaScript `Date` reaches from 1970.
const MAX_DATE_MS: f64 = 8.64e15;

/// `dateTimeFromEpoch`, over ISO times.
pub fn date_time_from_epoch(value: Option<&Value>, fallback: &str) -> String {
    value
        .and_then(Value::as_f64)
        .filter(|epoch| epoch.abs() <= MAX_DATE_MS)
        .map_or_else(
            || fallback.to_owned(),
            |epoch| iso_from_epoch_ms(epoch as i64),
        )
}

/// `nonEmptyString`.
pub fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|text| !js_trim(text).is_empty())
}

/// `recordValue`.
pub fn record_value<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.get(key)
}

/// `recordString`: the first of `keys` that holds a non-empty string.
pub fn record_string(input: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| non_empty_string(record_value(input, key)))
        .map(str::to_owned)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::sync::oneshot;

    use super::super::make_open_code_turn_token_usage_accumulator;
    use super::*;

    fn pending(generation: u64) -> OpenCodePromptAdmission {
        OpenCodePromptAdmission {
            generation,
            pending: true,
            ..OpenCodePromptAdmission::default()
        }
    }

    // adapter.test.ts:4898
    #[test]
    fn holds_stale_idle_through_prompt_admission_until_the_new_user_message_is_observed() {
        let mut admission = pending(0);
        assert_eq!(
            advance_open_code_prompt_admission(&mut admission, OpenCodeAdmissionSignal::Idle),
            OpenCodeAdmissionAction::Hold
        );
        assert_eq!(
            advance_open_code_prompt_admission(&mut admission, OpenCodeAdmissionSignal::Accepted),
            OpenCodeAdmissionAction::Hold
        );
        assert!(admission.pending);
        assert_eq!(
            advance_open_code_prompt_admission(
                &mut admission,
                OpenCodeAdmissionSignal::UserMessage
            ),
            OpenCodeAdmissionAction::ReconcileIdle
        );
        assert!(admission.pending);
    }

    // adapter.test.ts:4913
    #[test]
    fn releases_admission_when_an_assistant_completes_under_a_provider_assigned_message_id() {
        let mut admission = OpenCodePromptAdmission {
            idle_during_admission: true,
            ..pending(0)
        };
        assert_eq!(
            advance_open_code_prompt_admission(
                &mut admission,
                OpenCodeAdmissionSignal::AssistantCompleted
            ),
            OpenCodeAdmissionAction::Release
        );
        assert!(admission.accepted);
        assert!(admission.message_observed);
        assert!(!admission.pending);
    }

    // adapter.test.ts:4927
    #[test]
    fn invalidates_pending_admission_before_aborting_a_turn() {
        let mut admission = pending(4);
        cancel_open_code_prompt_admission(&mut admission, 5);
        assert_eq!(admission.generation, 5);
        assert!(!admission.pending);
        assert_eq!(
            advance_open_code_prompt_admission(&mut admission, OpenCodeAdmissionSignal::Accepted),
            OpenCodeAdmissionAction::Release
        );
    }

    #[test]
    fn a_busy_session_releases_an_accepted_prompt_that_saw_no_idle() {
        let mut admission = pending(0);
        assert_eq!(
            advance_open_code_prompt_admission(&mut admission, OpenCodeAdmissionSignal::Busy),
            OpenCodeAdmissionAction::Hold
        );
        assert_eq!(
            advance_open_code_prompt_admission(&mut admission, OpenCodeAdmissionSignal::Accepted),
            OpenCodeAdmissionAction::Release
        );
        assert!(!admission.pending);
    }

    // adapter.test.ts:4943
    #[tokio::test]
    async fn keeps_admission_pending_after_a_transient_status_failure() {
        let admission = Mutex::new(pending(4));
        let is_pending = || admission.lock().unwrap().pending;
        let answers = |status| std::future::ready(status);
        assert_eq!(ADMISSION_STATUS_TIMEOUT, Duration::from_secs(10));
        assert_eq!(
            reconcile_open_code_prompt_admission_status(
                &admission,
                4,
                answers(OpenCodeAdmissionStatus::Unknown)
            )
            .await,
            OpenCodeAdmissionStatus::Unknown
        );
        assert!(is_pending());

        let (stalled, elapsed) = (std::future::pending(), std::future::ready(()));
        assert_eq!(
            reconcile_until(&admission, 4, stalled, elapsed).await,
            OpenCodeAdmissionStatus::Unknown
        );
        assert!(is_pending());

        assert_eq!(
            reconcile_open_code_prompt_admission_status(
                &admission,
                4,
                answers(OpenCodeAdmissionStatus::Idle)
            )
            .await,
            OpenCodeAdmissionStatus::Idle
        );
        assert!(!is_pending());
    }

    // adapter.test.ts:4968
    #[tokio::test]
    async fn ignores_a_delayed_status_reply_after_steering_starts_a_newer_admission() {
        let admission = Mutex::new(pending(4));
        let (reply, status) = oneshot::channel();
        let reconcile = reconcile_open_code_prompt_admission_status(&admission, 4, async {
            status.await.unwrap()
        });
        let steer = async {
            *admission.lock().unwrap() = pending(5);
            reply.send(OpenCodeAdmissionStatus::Idle).unwrap();
        };
        // `join` polls the reconciliation first, so it is waiting when the steer lands.
        let (reconciled, ()) = futures::future::join(reconcile, steer).await;
        assert_eq!(reconciled, OpenCodeAdmissionStatus::Stale);
        assert_eq!(*admission.lock().unwrap(), pending(5));
    }

    fn turn(thread_id: &str) -> Arc<ActiveOpenCodeTurn> {
        Arc::new(ActiveOpenCodeTurn {
            is_root: true,
            thread_id: thread_id.to_owned(),
            run_id: None,
            root_node_id: String::new(),
            app_thread: Value::Null,
            model_selection: ModelSelection {
                instance_id: "opencode".to_owned(),
                model: "default".to_owned(),
                options: None,
            },
            runtime_policy: Value::Null,
            agent_instructions: String::new(),
            provider_turn_id: String::new(),
            provider_thread_id: String::new(),
            run_ordinal: 1,
            started_at: String::new(),
            state: Mutex::new(ActiveOpenCodeTurnState {
                usage: make_open_code_turn_token_usage_accumulator(),
                item_ordinals: HashMap::new(),
                next_item_ordinal: 0,
                parts: Vec::new(),
                part_ids_by_message: HashMap::new(),
                tool_names_by_call_id: HashMap::new(),
                mcp_server_names: None,
                provider_turn: Value::Null,
                native_user_message_id: None,
                admission_message_id: None,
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
                admission_abort_controller: None,
                retry: None,
            }),
            admission: Mutex::default(),
        })
    }

    fn thread(
        session_id: &str,
        parent_subagent: Option<Arc<OpenCodeSubagentContext>>,
        active_turn: Option<Arc<ActiveOpenCodeTurn>>,
    ) -> Arc<OpenCodeThreadState> {
        Arc::new(OpenCodeThreadState {
            native_session_id: session_id.to_owned(),
            parent_subagent,
            lifecycle_permit: tokio::sync::Mutex::new(()),
            state: Mutex::new(OpenCodeThreadFields {
                provider_thread: Value::Null,
                app_thread: None,
                active_turn,
                provider_turns: Vec::new(),
                runtime_requests: Vec::new(),
                message_roles: HashMap::new(),
                user_message_ids: Vec::new(),
                next_child_turn_ordinal: Some(1),
                next_admission_generation: 0,
                wake: None,
                permission: Vec::new(),
                inherited_permission: Vec::new(),
            }),
        })
    }

    #[test]
    fn a_nested_childs_requests_belong_to_the_root_turn_and_its_direct_subagent() {
        let root_turn = turn("root");
        let root = thread("ses_root", None, Some(Arc::clone(&root_turn)));
        let subagent = |id: &str, parent: &Arc<OpenCodeThreadState>| {
            Arc::new(OpenCodeSubagentContext {
                native_item_id: id.to_owned(),
                node_id: String::new(),
                parent_state: Arc::clone(parent),
                parent_turn: Arc::clone(&root_turn),
                prompt: String::new(),
                title: None,
                started_at: String::new(),
                state: Mutex::default(),
            })
        };
        let direct = subagent("direct", &root);
        // The child's own turn does not count.
        let child = thread("ses_child", Some(Arc::clone(&direct)), Some(turn("child")));
        let grandchild = thread("ses_grandchild", Some(subagent("nested", &child)), None);

        let owner = top_level_request_owner(&grandchild).unwrap();
        assert!(Arc::ptr_eq(&owner.state, &root));
        assert!(Arc::ptr_eq(&owner.turn, &root_turn));
        assert!(Arc::ptr_eq(&owner.subagent.unwrap(), &direct));

        let owner = top_level_request_owner(&root).unwrap();
        assert!(owner.subagent.is_none());
        root.state.lock().unwrap().active_turn = None;
        assert!(top_level_request_owner(&grandchild).is_none());
    }

    type Records = Arc<Mutex<Vec<Value>>>;

    fn logger(fails: bool) -> (OpenCodeProtocolLogger, Records, Records) {
        let (records, warnings) = (Records::default(), Records::default());
        let (written, warned) = (Arc::clone(&records), Arc::clone(&warnings));
        let write: EventNdjsonWriteFn = Arc::new(move |event, _| {
            written.lock().unwrap().push(event);
            Box::pin(async move {
                if fails {
                    Err("disk full".to_owned())
                } else {
                    Ok(())
                }
            })
        });
        let logger = make_open_code_protocol_logger(OpenCodeProtocolLoggerInput {
            driver: None,
            native_event_logger: Some(write),
            provider_instance_id: "opencode-test".to_owned(),
            provider_session_id: "provider-session-opencode-test".to_owned(),
            thread_id: "thread-opencode-test".to_owned(),
            log_warning: Arc::new(move |message, annotations| {
                warned.lock().unwrap().push(json!([message, annotations]));
            }),
        });
        (logger, records, warnings)
    }

    // adapter.test.ts:4988
    #[tokio::test]
    async fn logs_bounded_structural_protocol_diagnostics_without_native_payload_values() {
        let (log, records, warnings) = logger(false);
        let secret = "secret-opencode-prompt";
        log(OpenCodeProtocolLogEvent {
            direction: "outgoing",
            message_kind: "request",
            method: "session.prompt".to_owned(),
            payload: json!({ "prompt": secret, "nested": { "token": secret } }),
        })
        .await;
        log(OpenCodeProtocolLogEvent {
            direction: "incoming",
            message_kind: "notification",
            method: "message.part.delta".to_owned(),
            payload: json!({ "type": "message.part.delta", "properties": { "delta": secret } }),
        })
        .await;

        let records = records.lock().unwrap();
        assert_eq!(records.len(), 1);
        let serialized = serde_json::to_string(&*records).unwrap();
        assert!(!serialized.contains(secret));
        assert!(serialized.contains(r#""protocol":"opencode-sdk.sse""#));
        assert!(serialized.contains(r#""method":"session.prompt""#));
        assert!(serialized.contains(r#""fieldCount":2"#));
        let id = records[0]["event"]["id"].as_str().unwrap();
        assert!(id.starts_with(
            "raw-event:provider-session:provider-session-opencode-test:method:session.prompt:"
        ));
        assert!(warnings.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_write_is_a_warning() {
        let (log, _, warnings) = logger(true);
        log(OpenCodeProtocolLogEvent {
            direction: "outgoing",
            message_kind: "request",
            method: "session.prompt".to_owned(),
            payload: Value::Null,
        })
        .await;
        assert_eq!(
            *warnings.lock().unwrap(),
            [json!([
                "Failed to write native OpenCode event log.",
                {
                    "provider": "opencode",
                    "threadId": "thread-opencode-test",
                    "errorTag": "string",
                    "reasonCount": 1,
                }
            ])]
        );
    }

    #[test]
    fn reads_values() {
        assert_eq!(comparable_directory("C:\\work\\app//"), "C:/work/app");
        assert!(is_compaction_summary(
            &json!({ "role": "assistant", "summary": true })
        ));
        assert!(!is_compaction_summary(
            &json!({ "role": "user", "summary": true })
        ));
        assert!(!is_compaction_summary(
            &json!({ "role": "assistant", "summary": { "title": "x" } })
        ));

        let now = "2026-01-01T00:00:00.000Z";
        assert_eq!(
            date_time_from_epoch(Some(&json!(1000)), now),
            "1970-01-01T00:00:01.000Z"
        );
        assert_eq!(date_time_from_epoch(Some(&json!(1e17)), now), now);
        assert_eq!(date_time_from_epoch(None, now), now);

        let record = json!({ "a": " ", "b": 1, "c": " text " });
        assert_eq!(
            record_string(&record, &["a", "b", "c"]),
            Some(" text ".to_owned())
        );
        assert_eq!(record_string(&json!("text"), &["a"]), None);

        let thread = json!({ "id": "pt", "driver": "opencode", "nativeThreadRef": null });
        assert_eq!(
            native_thread_id(&thread).unwrap_err(),
            protocol_error(
                "opencode",
                "Provider thread pt has no OpenCode session id",
                None
            )
        );
        let thread = json!({ "nativeThreadRef": { "nativeId": "ses_1" } });
        assert_eq!(native_thread_id(&thread).unwrap(), "ses_1");
    }
}

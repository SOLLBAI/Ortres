#![allow(dead_code)]

//! Port of `apps/server/src/mcp/PreviewAutomationBroker.ts` lines 1–364: the broker's types, its
//! state and how a browser host's error becomes the caller's. Connecting, routing and invoking
//! (lines 365–737) add the methods of `PreviewAutomationBroker`.
//!
//! The contract types come from `packages/contracts/src/previewAutomation.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::mcp::mcp_invocation_context::McpThreadInvocationScope;

pub mod make;
pub mod rpc;

pub const HOST_RESPONSE_GRACE_MS: u64 = 1_000;

/// `SERVER_BROWSER_AUTOMATION_CLIENT_ID`.
pub const SERVER_BROWSER_AUTOMATION_CLIENT_ID: &str = "server-browser";

/// `PreviewAutomationOperation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewAutomationOperation {
    Status,
    Open,
    Navigate,
    Snapshot,
    Click,
    Type,
    Press,
    Scroll,
    Evaluate,
    WaitFor,
    RecordingStart,
    RecordingStop,
    Resize,
    SetColorScheme,
    Dialog,
    Close,
    Upload,
    Hover,
    Select,
    Drag,
}

impl PreviewAutomationOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Open => "open",
            Self::Navigate => "navigate",
            Self::Snapshot => "snapshot",
            Self::Click => "click",
            Self::Type => "type",
            Self::Press => "press",
            Self::Scroll => "scroll",
            Self::Evaluate => "evaluate",
            Self::WaitFor => "waitFor",
            Self::RecordingStart => "recordingStart",
            Self::RecordingStop => "recordingStop",
            Self::Resize => "resize",
            Self::SetColorScheme => "setColorScheme",
            Self::Dialog => "dialog",
            Self::Close => "close",
            Self::Upload => "upload",
            Self::Hover => "hover",
            Self::Select => "select",
            Self::Drag => "drag",
        }
    }
}

/// `PREVIEW_AUTOMATION_V1_OPERATIONS`: what a host that names no operations supports.
pub const PREVIEW_AUTOMATION_V1_OPERATIONS: [PreviewAutomationOperation; 12] = [
    PreviewAutomationOperation::Status,
    PreviewAutomationOperation::Open,
    PreviewAutomationOperation::Navigate,
    PreviewAutomationOperation::Snapshot,
    PreviewAutomationOperation::Click,
    PreviewAutomationOperation::Type,
    PreviewAutomationOperation::Press,
    PreviewAutomationOperation::Scroll,
    PreviewAutomationOperation::Evaluate,
    PreviewAutomationOperation::WaitFor,
    PreviewAutomationOperation::RecordingStart,
    PreviewAutomationOperation::RecordingStop,
];

/// `PreviewAutomationHost`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationHost {
    pub client_id: String,
    pub environment_id: String,
    /// Missing means the V1 operation set from before capability negotiation.
    pub supported_operations: Option<Vec<PreviewAutomationOperation>>,
}

/// An entry of `PreviewAutomationHostFocus["liveTabs"]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationLiveTab {
    pub thread_id: String,
    pub tab_id: String,
    pub visible: Option<bool>,
}

/// `PreviewAutomationHostFocus`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationHostFocus {
    pub client_id: String,
    pub environment_id: String,
    pub connection_id: String,
    pub focused: bool,
    pub live_tabs: Option<Vec<PreviewAutomationLiveTab>>,
}

/// `PreviewAutomationRequest`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationRequest {
    pub request_id: String,
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id_explicit: Option<bool>,
    /// Supplied by the broker from authenticated scope, never from tool input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    pub operation: PreviewAutomationOperation,
    pub input: Value,
    pub timeout_ms: u64,
}

/// `PreviewAutomationStreamEvent`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PreviewAutomationStreamEvent {
    #[serde(rename_all = "camelCase")]
    Connected { connection_id: String },
    #[serde(rename_all = "camelCase")]
    Request {
        connection_id: String,
        request: PreviewAutomationRequest,
    },
}

/// `PreviewAutomationResponse["error"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewAutomationResponseError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
    /// `Some(Value::Null)` is an explicit `null`, which `remoteDetailKind` reports.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail: Option<Value>,
}

/// `PreviewAutomationResponse`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationResponse {
    pub client_id: String,
    pub connection_id: String,
    pub request_id: String,
    pub ok: bool,
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Value>,
    pub error: Option<PreviewAutomationResponseError>,
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// The classes of `PreviewAutomationError` the broker makes. `PreviewAutomationUnavailableError`
/// is `McpCapabilityError` in `mcp_invocation_context`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[allow(clippy::enum_variant_names)] // The names are the serialized TS tags.
pub enum PreviewAutomationErrorTag {
    PreviewAutomationRecordingTransferError,
    PreviewAutomationRecordingDesktopUpdateRequiredError,
    PreviewAutomationRecordingTooLargeError,
    PreviewAutomationRecordingDeadlineExpiredError,
    PreviewAutomationNoAvailableHostError,
    PreviewAutomationUnsupportedClientError,
    PreviewAutomationTabNotFoundError,
    PreviewAutomationTimeoutError,
    PreviewAutomationControlInterruptedError,
    PreviewAutomationExecutionError,
    PreviewAutomationInvalidSelectorError,
    PreviewAutomationTargetNotEditableError,
    PreviewAutomationResultTooLargeError,
    PreviewAutomationClientDisconnectedError,
    PreviewAutomationRequestQueueClosedError,
    PreviewAutomationRemoteUnavailableError,
    PreviewAutomationMalformedResponseError,
}

/// `PreviewAutomationSnapshotStage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewAutomationSnapshotStage {
    Metrics,
    Frames,
    #[serde(rename = "page state")]
    PageState,
    Screenshot,
    #[serde(rename = "accessibility tree")]
    AccessibilityTree,
}

impl PreviewAutomationSnapshotStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Frames => "frames",
            Self::PageState => "page state",
            Self::Screenshot => "screenshot",
            Self::AccessibilityTree => "accessibility tree",
        }
    }
}

/// `PreviewAutomationTimeoutDetail`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewAutomationTimeoutDetail {
    #[serde(rename = "timeoutMs")]
    _timeout_ms: std::num::NonZeroU64,
    pending_stages: Vec<PreviewAutomationSnapshotStage>,
}

/// `PreviewAutomationError`: every class's fields in one struct. `message` is a getter in TS, so it
/// is not a field here either.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationError {
    #[serde(rename = "_tag")]
    pub tag: PreviewAutomationErrorTag,
    pub thread_id: String,
    /// Unset only for the recording errors, which carry just the thread and the cause.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PreviewAutomationErrorScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_message_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_detail_kind: Option<RemoteDetailKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_stages: Option<Vec<PreviewAutomationSnapshotStage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector_kind: Option<SelectorKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_ref: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum_bytes: Option<u64>,
}

/// `PreviewAutomationScopeErrorFields` without the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAutomationErrorScope {
    pub operation: PreviewAutomationOperation,
    pub environment_id: String,
    pub provider_session_id: String,
    pub provider_instance_id: String,
}

/// `selectorKind`. A request names only `Locator` or `Selector`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectorKind {
    FocusedElement,
    Locator,
    Selector,
}

impl SelectorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::FocusedElement => "focused-element",
            Self::Locator => "locator",
            Self::Selector => "selector",
        }
    }
}

impl PreviewAutomationError {
    /// A recording's error, or the base of another.
    pub fn bare(tag: PreviewAutomationErrorTag, thread_id: String) -> Self {
        Self {
            tag,
            thread_id,
            scope: None,
            client_id: None,
            connection_id: None,
            request_id: None,
            tab_id: None,
            timeout_ms: None,
            remote_tag: None,
            remote_message_length: None,
            remote_detail_kind: None,
            cause: None,
            pending_stages: None,
            reason: None,
            selector_kind: None,
            selector_length: None,
            stale_ref: None,
            maximum_bytes: None,
        }
    }

    /// An error of a call that reached no host.
    pub fn unrouted(
        tag: PreviewAutomationErrorTag,
        scope: McpThreadInvocationScope<'_>,
        operation: PreviewAutomationOperation,
    ) -> Self {
        Self {
            scope: Some(PreviewAutomationErrorScope {
                operation,
                environment_id: scope.scope.environment_id.clone(),
                provider_session_id: scope.thread.provider_session_id.clone(),
                provider_instance_id: scope.thread.provider_instance_id.clone(),
            }),
            ..Self::bare(tag, scope.thread.thread_id.clone())
        }
    }

    /// `new <tag>(context)`. The selector is kept only by the classes that declare it.
    pub fn new(
        tag: PreviewAutomationErrorTag,
        context: &PreviewAutomationRequestErrorContext,
    ) -> Self {
        let has_selector = matches!(
            tag,
            PreviewAutomationErrorTag::PreviewAutomationInvalidSelectorError
                | PreviewAutomationErrorTag::PreviewAutomationTargetNotEditableError
        );
        let selector = context.selector.filter(|_| has_selector);
        Self {
            scope: Some(PreviewAutomationErrorScope {
                operation: context.operation,
                environment_id: context.environment_id.clone(),
                provider_session_id: context.provider_session_id.clone(),
                provider_instance_id: context.provider_instance_id.clone(),
            }),
            client_id: Some(context.client_id.clone()),
            connection_id: Some(context.connection_id.clone()),
            request_id: Some(context.request_id.clone()),
            tab_id: context.tab_id.clone(),
            timeout_ms: Some(context.timeout_ms),
            selector_kind: selector.map(|selector| selector.selector_kind),
            selector_length: selector.map(|selector| selector.selector_length),
            ..Self::bare(tag, context.thread_id.clone())
        }
    }

    pub fn message(&self) -> String {
        use PreviewAutomationErrorTag as Tag;
        let scope = self.scope.as_ref();
        let operation = scope.map_or("", |scope| scope.operation.as_str());
        let client_id = self.client_id.as_deref().unwrap_or_default();
        match self.tag {
            Tag::PreviewAutomationRecordingTransferError => {
                "Preview recording could not be saved to the agent environment.".to_string()
            }
            Tag::PreviewAutomationRecordingDesktopUpdateRequiredError => {
                "Update the desktop app to transfer recordings. The recording remains on the desktop."
                    .to_string()
            }
            Tag::PreviewAutomationRecordingTooLargeError => {
                "The recording exceeds 50 MiB. Make a shorter recording.".to_string()
            }
            Tag::PreviewAutomationRecordingDeadlineExpiredError => {
                "The recording transfer deadline expired.".to_string()
            }
            Tag::PreviewAutomationNoAvailableHostError => {
                let environment_id = scope.map_or("", |scope| scope.environment_id.as_str());
                format!(
                    "No preview automation host is available for {operation} in environment {environment_id}. The server-owned browser may be starting or reconnecting. Retry preview_status, then call preview_open if no tab is available. If it remains unavailable, report the browser connection failure."
                )
            }
            Tag::PreviewAutomationUnsupportedClientError => {
                format!("Preview automation client {client_id} does not support {operation}.")
            }
            Tag::PreviewAutomationTabNotFoundError => match &self.tab_id {
                Some(tab_id) => format!(
                    "Preview tab {tab_id} was not found for {operation}. Omit tabId to use the current tab, or call preview_open."
                ),
                None => format!(
                    "No active preview tab was found for {operation}. Call preview_open first."
                ),
            },
            Tag::PreviewAutomationTimeoutError => self.timeout_message(operation),
            Tag::PreviewAutomationControlInterruptedError => {
                self.control_message(operation, client_id)
            }
            Tag::PreviewAutomationExecutionError => match &self.reason {
                None => format!("Preview automation {operation} failed on client {client_id}."),
                Some(reason) => format!("Preview automation {operation} failed: {reason}"),
            },
            Tag::PreviewAutomationInvalidSelectorError => self.selector_message(operation),
            Tag::PreviewAutomationTargetNotEditableError => {
                match (self.selector_kind, self.selector_length) {
                    (Some(SelectorKind::FocusedElement), _) => format!(
                        "Preview automation {operation} requires an editable focused element."
                    ),
                    (Some(kind), Some(length)) => format!(
                        "Preview automation {operation} requires an editable {} ({length} characters).",
                        kind.as_str()
                    ),
                    _ => format!("Preview automation {operation} requires an editable target."),
                }
            }
            Tag::PreviewAutomationResultTooLargeError => match self.maximum_bytes {
                None => {
                    format!("Preview automation {operation} produced a result that is too large.")
                }
                Some(maximum_bytes) => format!(
                    "Preview automation {operation} produced a result larger than {maximum_bytes} bytes."
                ),
            },
            Tag::PreviewAutomationClientDisconnectedError => {
                format!("Preview automation client {client_id} disconnected during {operation}.")
            }
            Tag::PreviewAutomationRequestQueueClosedError => format!(
                "Preview automation client {client_id} stopped accepting {operation} requests."
            ),
            Tag::PreviewAutomationRemoteUnavailableError => {
                format!("Preview automation {operation} is unavailable on client {client_id}.")
            }
            Tag::PreviewAutomationMalformedResponseError => format!(
                "Preview automation client {client_id} returned a malformed response for {operation}."
            ),
        }
    }

    fn timeout_message(&self, operation: &str) -> String {
        let timeout_ms = self.timeout_ms.unwrap_or_default();
        let stages: Vec<&str> = self
            .pending_stages
            .iter()
            .flatten()
            .map(|stage| stage.as_str())
            .collect();
        let stages = if stages.is_empty() {
            String::new()
        } else {
            format!(" Waiting for: {}.", stages.join(", "))
        };
        let reason = match &self.reason {
            Some(reason) => format!(" {reason}"),
            None => String::new(),
        };
        format!("Preview automation {operation} timed out after {timeout_ms}ms.{stages}{reason}")
    }

    fn control_message(&self, operation: &str, client_id: &str) -> String {
        let message = match self.reason.as_deref() {
            Some("agentMismatch") => {
                "This browser tab belongs to another agent session or a human. Open your own tab."
            }
            Some("unclaimedTab") => {
                "This tab has no agent owner. Ask the user to close it in the browser panel."
            }
            Some("humanControl") => {
                "A human controls this browser tab. Wait until they release control."
            }
            Some("tabRequired") => {
                "Multiple browser tabs belong to this session. Pass a tabId from preview_open or from the tabs listed by preview_status."
            }
            Some("dialogPending") => {
                "A browser dialog is pending. Read preview_status and resolve it with preview_dialog."
            }
            Some("tabLimit") => {
                "Too many server browser tabs are open. Close one with t3_preview_close, or reuse a tabId from preview_status tabs."
            }
            Some("closed") => "This browser tab is closed. Call preview_open.",
            Some("interrupted") => {
                "Browser control changed. Take a fresh snapshot before trying again."
            }
            _ => {
                return format!(
                    "Preview automation {operation} was interrupted on client {client_id}."
                );
            }
        };
        message.to_string()
    }

    fn selector_message(&self, operation: &str) -> String {
        if self.stale_ref == Some(true) {
            return "This element ref is stale. Navigation, dialogs, and new snapshots replace refs; take a fresh snapshot and use its refs.".to_string();
        }
        let (Some(kind), Some(length)) = (self.selector_kind, self.selector_length) else {
            return format!("Preview automation {operation} received an invalid selector.");
        };
        let guidance = if kind == SelectorKind::Locator {
            "Use aria-ref=<ref> from the latest snapshot or a Playwright role/text selector; put CSS in selector."
        } else {
            "selector takes CSS; use locator for aria-ref=<ref>, role, or text targets."
        };
        format!(
            "Preview automation {operation} received an invalid {} ({length} characters). {guidance}",
            kind.as_str()
        )
    }
}

/// `PreviewAutomationInvokeInput`.
pub struct PreviewAutomationInvokeInput<'a> {
    pub scope: McpThreadInvocationScope<'a>,
    pub operation: PreviewAutomationOperation,
    pub input: Value,
    pub tab_id: Option<String>,
    pub timeout_ms: Option<u64>,
    /// Background metadata reads must not change the agent's current tab.
    pub update_current_tab: Option<bool>,
    #[allow(clippy::type_complexity)]
    pub on_target_tab: Option<&'a (dyn Fn(Option<&str>) + Send + Sync)>,
}

/// `PreviewAutomationConnectOptions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreviewAutomationConnectOptions {
    pub preferred: Option<bool>,
}

/// The clock a response deadline runs on.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// The service. `connect`, `focus_host`, `respond` and `invoke` are in `make`.
pub struct PreviewAutomationBroker {
    /// Never held across an await, so a dropped stream can disconnect at once.
    state: std::sync::Mutex<BrokerState>,
    sleep: Sleep,
}

/// A connection's queue; `same_channel` tells two connections apart.
type EventQueue = mpsc::UnboundedSender<PreviewAutomationStreamEvent>;

#[derive(Clone)]
struct ClientConnection {
    client_id: String,
    connection_id: String,
    environment_id: String,
    supported_operations: HashSet<PreviewAutomationOperation>,
    focused: bool,
    preferred: bool,
    live_tabs: Vec<PreviewAutomationLiveTab>,
    focus_order: u64,
    queue: EventQueue,
}

struct PendingRequest {
    queue: EventQueue,
    deferred: oneshot::Sender<Result<Value, PreviewAutomationError>>,
    context: PreviewAutomationRequestErrorContext,
}

/// A lease belongs to this exact `connection_id` and queue; replacing the host invalidates it.
#[derive(Clone)]
struct HostAssignment {
    client_id: String,
    connection_id: String,
    queue: EventQueue,
    tab_id: Option<String>,
    tab_sequence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewAutomationRequestErrorContext {
    operation: PreviewAutomationOperation,
    environment_id: String,
    thread_id: String,
    provider_session_id: String,
    provider_instance_id: String,
    client_id: String,
    connection_id: String,
    request_id: String,
    tab_id: Option<String>,
    timeout_ms: u64,
    selector: Option<SelectorDiagnostics>,
}

/// `selectorKind` and `selectorLength`, which are set together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectorDiagnostics {
    selector_kind: SelectorKind,
    selector_length: u64,
}

#[derive(Default)]
struct BrokerState {
    clients: HashMap<String, ClientConnection>,
    assignments: HashMap<String, HostAssignment>,
    pending: HashMap<String, PendingRequest>,
    request_sequence: u64,
    focus_sequence: u64,
}

/// Returns the disconnected requests, which the caller fails.
fn remove_connection_from_state(
    state: &mut BrokerState,
    client_id: &str,
    queue: &EventQueue,
) -> Vec<PendingRequest> {
    let is_current = |client: &ClientConnection| client.queue.same_channel(queue);
    if state.clients.get(client_id).is_some_and(is_current) {
        state.clients.remove(client_id);
    }
    state
        .assignments
        .retain(|_, assignment| !assignment.queue.same_channel(queue));
    state
        .pending
        .extract_if(|_, entry| entry.queue.same_channel(queue))
        .map(|(_, entry)| entry)
        .collect()
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn selector_diagnostics_from_input(input: &Value) -> Option<SelectorDiagnostics> {
    [
        ("locator", SelectorKind::Locator),
        ("selector", SelectorKind::Selector),
    ]
    .into_iter()
    .find_map(|(name, selector_kind)| {
        let selector = input.get(name)?.as_str()?;
        Some(SelectorDiagnostics {
            selector_kind,
            selector_length: utf16_length(selector) as u64,
        })
    })
}

/// Codex/OpenCode share sessions across threads; include thread id to isolate tabs and ownership.
fn host_assignment_key(scope: McpThreadInvocationScope<'_>) -> String {
    format!(
        "{}\0{}\0{}",
        scope.scope.environment_id, scope.thread.provider_session_id, scope.thread.thread_id
    )
}

fn is_preview_tab_id(value: &str) -> bool {
    !value.is_empty() && js_trim(value) == value && utf16_length(value) <= 128
}

fn decode_control_reason(detail: Option<&Value>) -> Option<String> {
    let reason = detail?.as_str()?;
    let known = matches!(
        reason,
        "agentMismatch"
            | "unclaimedTab"
            | "humanControl"
            | "tabRequired"
            | "closed"
            | "interrupted"
            | "dialogPending"
            | "tabLimit"
    );
    known.then(|| reason.to_string())
}

/// `None` when the result names no tab, `Some(None)` when it says there is none.
fn read_result_tab_id(result: &Value) -> Option<Option<String>> {
    match result.get("tabId")? {
        Value::Null => Some(None),
        Value::String(tab_id) if is_preview_tab_id(tab_id) => Some(Some(tab_id.clone())),
        _ => None,
    }
}

fn supports_operation(
    connection: &ClientConnection,
    operation: PreviewAutomationOperation,
) -> bool {
    connection.supported_operations.contains(&operation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteDetailKind {
    Null,
    Array,
    Object,
    String,
    Number,
    Boolean,
}

fn remote_detail_kind(detail: &Value) -> RemoteDetailKind {
    match detail {
        Value::Null => RemoteDetailKind::Null,
        Value::Array(_) => RemoteDetailKind::Array,
        Value::Object(_) => RemoteDetailKind::Object,
        Value::String(_) => RemoteDetailKind::String,
        Value::Number(_) => RemoteDetailKind::Number,
        Value::Bool(_) => RemoteDetailKind::Boolean,
    }
}

/// `detail[name]` when it is a whole number of at least `minimum`.
fn read_integer(detail: Option<&Value>, name: &str, minimum: u64) -> Option<u64> {
    let value = detail?.get(name)?;
    let whole = |value: f64| (value >= 0.0 && value.fract() == 0.0).then_some(value as u64);
    value
        .as_u64()
        .or_else(|| value.as_f64().and_then(whole))
        .filter(|value| *value >= minimum)
}

fn read_remote_timeout_ms(detail: Option<&Value>) -> Option<u64> {
    read_integer(detail, "timeoutMs", 1)
}

fn read_remote_reason(detail: Option<&Value>) -> Option<&str> {
    detail?.get("reason")?.as_str()
}

const MAX_REASON_CHARS: usize = 500;

/// `reason.slice(0, MAX_REASON_CHARS)`.
fn clip_reason(reason: &str) -> String {
    let units: Vec<u16> = reason.encode_utf16().take(MAX_REASON_CHARS).collect();
    String::from_utf16_lossy(&units)
}

fn decode_timeout_detail(detail: Option<&Value>) -> Option<PreviewAutomationTimeoutDetail> {
    let detail = PreviewAutomationTimeoutDetail::deserialize(detail?).ok()?;
    (detail.pending_stages.len() <= 5).then_some(detail)
}

fn classify_response_error(
    context: &PreviewAutomationRequestErrorContext,
    error: &PreviewAutomationResponseError,
) -> PreviewAutomationError {
    use PreviewAutomationErrorTag as Tag;
    let detail = error.detail.as_ref();
    let cause = serde_json::to_value(error).ok();
    let recording_error = |tag| PreviewAutomationError {
        cause: cause.clone(),
        ..PreviewAutomationError::bare(tag, context.thread_id.clone())
    };
    let remote_error = |tag| PreviewAutomationError {
        remote_tag: Some(error.tag.clone()),
        remote_message_length: Some(utf16_length(&error.message)),
        remote_detail_kind: detail.map(remote_detail_kind),
        cause: cause.clone(),
        ..PreviewAutomationError::new(tag, context)
    };
    let from_server_browser = context.client_id == SERVER_BROWSER_AUTOMATION_CLIENT_ID;
    match error.tag.as_str() {
        "PreviewAutomationRecordingDesktopUpdateRequiredError" => {
            recording_error(Tag::PreviewAutomationRecordingDesktopUpdateRequiredError)
        }
        "PreviewAutomationRecordingTooLargeError" => {
            recording_error(Tag::PreviewAutomationRecordingTooLargeError)
        }
        "PreviewAutomationRecordingDeadlineExpiredError" => {
            recording_error(Tag::PreviewAutomationRecordingDeadlineExpiredError)
        }
        "PreviewAutomationRecordingTransferError" => {
            recording_error(Tag::PreviewAutomationRecordingTransferError)
        }
        "PreviewAutomationNoAvailableHostError" => {
            remote_error(Tag::PreviewAutomationNoAvailableHostError)
        }
        "PreviewAutomationUnsupportedClientError" => {
            remote_error(Tag::PreviewAutomationUnsupportedClientError)
        }
        "PreviewAutomationTabNotFoundError" => remote_error(Tag::PreviewAutomationTabNotFoundError),
        "PreviewAutomationTimeoutError" => {
            let timeout_ms = read_remote_timeout_ms(detail)
                .map_or(context.timeout_ms, |remote| remote.min(context.timeout_ms));
            PreviewAutomationError {
                reason: read_remote_reason(detail)
                    .filter(|_| from_server_browser)
                    .map(clip_reason),
                timeout_ms: Some(timeout_ms),
                pending_stages: decode_timeout_detail(detail).map(|detail| detail.pending_stages),
                ..remote_error(Tag::PreviewAutomationTimeoutError)
            }
        }
        "PreviewAutomationControlInterruptedError" => PreviewAutomationError {
            reason: decode_control_reason(detail),
            ..remote_error(Tag::PreviewAutomationControlInterruptedError)
        },
        "PreviewAutomationInvalidSelectorError" => PreviewAutomationError {
            stale_ref: detail
                .and_then(|detail| detail.get("staleRef")?.as_bool())
                .filter(|stale_ref| *stale_ref),
            ..remote_error(Tag::PreviewAutomationInvalidSelectorError)
        },
        "PreviewAutomationTargetNotEditableError" => {
            let selector_kind = detail
                .and_then(|detail| detail.get("selectorKind")?.as_str())
                .and_then(|kind| match kind {
                    "focused-element" => Some(SelectorKind::FocusedElement),
                    "locator" => Some(SelectorKind::Locator),
                    "selector" => Some(SelectorKind::Selector),
                    _ => None,
                });
            let not_editable = remote_error(Tag::PreviewAutomationTargetNotEditableError);
            PreviewAutomationError {
                selector_kind: selector_kind.or(not_editable.selector_kind),
                selector_length: read_integer(detail, "selectorLength", 0)
                    .or(not_editable.selector_length),
                ..not_editable
            }
        }
        "PreviewAutomationResultTooLargeError" => PreviewAutomationError {
            maximum_bytes: read_integer(detail, "maximumBytes", 1),
            ..remote_error(Tag::PreviewAutomationResultTooLargeError)
        },
        "PreviewAutomationUnavailableError" => {
            remote_error(Tag::PreviewAutomationRemoteUnavailableError)
        }
        _ => PreviewAutomationError {
            reason: from_server_browser.then(|| clip_reason(&error.message)),
            ..remote_error(Tag::PreviewAutomationExecutionError)
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::mcp::mcp_invocation_context::{McpInvocationScope, McpThreadCaller};
    use crate::preview::preview_browser_host::PreviewBrowserRootError;

    /// What `invoke` builds for the tests' scope and its first request.
    fn context(
        client_id: &str,
        operation: PreviewAutomationOperation,
        input: &Value,
        timeout_ms: u64,
    ) -> PreviewAutomationRequestErrorContext {
        PreviewAutomationRequestErrorContext {
            operation,
            environment_id: "environment-1".to_string(),
            thread_id: "thread-1".to_string(),
            provider_session_id: "provider-session-1".to_string(),
            provider_instance_id: "codex".to_string(),
            client_id: client_id.to_string(),
            connection_id: "connection-1".to_string(),
            request_id: "preview-0".to_string(),
            tab_id: None,
            timeout_ms,
            selector: selector_diagnostics_from_input(input),
        }
    }

    fn remote(error: Value) -> PreviewAutomationResponseError {
        serde_json::from_value(error).unwrap()
    }

    #[test]
    fn preserves_server_browser_failure_guidance() {
        let refused = "page.goto: net::ERR_CONNECTION_REFUSED at http://localhost:4719/";
        let root = PreviewBrowserRootError.message();
        for (client_id, shown, message) in [
            (SERVER_BROWSER_AUTOMATION_CLIENT_ID, true, refused),
            ("client-1", false, refused),
            (SERVER_BROWSER_AUTOMATION_CLIENT_ID, true, root.as_str()),
        ] {
            let error = classify_response_error(
                &context(
                    client_id,
                    PreviewAutomationOperation::Open,
                    &json!({}),
                    15_000,
                ),
                &remote(json!({ "_tag": "PreviewAutomationExecutionError", "message": message })),
            );
            assert_eq!(
                error.tag,
                PreviewAutomationErrorTag::PreviewAutomationExecutionError
            );
            assert_eq!(error.message().contains(message), shown);
        }
    }

    #[test]
    fn names_the_click_target_that_matched_nothing_when_the_server_browser_times_out() {
        let input = json!({ "selector": ".definitely-no-such-t3-target", "timeoutMs": 15_000 });
        let error = classify_response_error(
            &context(
                SERVER_BROWSER_AUTOMATION_CLIENT_ID,
                PreviewAutomationOperation::Click,
                &input,
                15_000,
            ),
            &remote(json!({
                "_tag": "PreviewAutomationTimeoutError",
                "message": "No element matches the target.",
                "detail": { "reason": "No element matches \".definitely-no-such-t3-target\"." },
            })),
        );
        assert_eq!(
            error.tag,
            PreviewAutomationErrorTag::PreviewAutomationTimeoutError
        );
        assert_eq!(
            error.message(),
            "Preview automation click timed out after 15000ms. No element matches \".definitely-no-such-t3-target\"."
        );
    }

    #[test]
    fn reports_the_capture_deadline_and_pending_stage_instead_of_the_request_timeout() {
        let error = classify_response_error(
            &context(
                "client-1",
                PreviewAutomationOperation::Snapshot,
                &json!({}),
                15_000,
            ),
            &remote(json!({
                "_tag": "PreviewAutomationTimeoutError",
                "message": "Snapshot capture did not complete.",
                "detail": { "timeoutMs": 10_000, "pendingStages": ["screenshot"] },
            })),
        );
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(value["timeoutMs"], 10_000);
        assert_eq!(value["pendingStages"], json!(["screenshot"]));
        assert_eq!(
            error.message(),
            "Preview automation snapshot timed out after 10000ms. Waiting for: screenshot."
        );
    }

    /// The fields "distinguishes malformed remote failures" and "fails requests assigned to the
    /// stream that is replaced" expect.
    #[test]
    fn request_errors_carry_the_request() {
        let context = context(
            "client-1",
            PreviewAutomationOperation::Status,
            &json!({ "locator": "text=Go" }),
            2_000,
        );
        for (tag, name) in [
            (
                PreviewAutomationErrorTag::PreviewAutomationMalformedResponseError,
                "PreviewAutomationMalformedResponseError",
            ),
            (
                PreviewAutomationErrorTag::PreviewAutomationClientDisconnectedError,
                "PreviewAutomationClientDisconnectedError",
            ),
        ] {
            assert_eq!(
                serde_json::to_value(PreviewAutomationError::new(tag, &context)).unwrap(),
                json!({
                    "_tag": name,
                    "operation": "status",
                    "environmentId": "environment-1",
                    "threadId": "thread-1",
                    "providerSessionId": "provider-session-1",
                    "providerInstanceId": "codex",
                    "clientId": "client-1",
                    "connectionId": "connection-1",
                    "requestId": "preview-0",
                    "timeoutMs": 2_000,
                })
            );
        }
    }

    #[test]
    fn classifies_the_details_a_host_reports() {
        let input = json!({ "locator": "text=😀" });
        let context = context("client-1", PreviewAutomationOperation::Type, &input, 15_000);
        let classify = |tag: &str, detail: Value| {
            let error = remote(json!({ "_tag": tag, "message": "é😀", "detail": detail }));
            classify_response_error(&context, &error)
        };

        let stale = classify(
            "PreviewAutomationInvalidSelectorError",
            json!({ "staleRef": true }),
        );
        assert!(stale.message().starts_with("This element ref is stale."));
        assert_eq!(stale.remote_message_length, Some(3));
        let invalid = classify("PreviewAutomationInvalidSelectorError", Value::Null);
        assert_eq!(invalid.stale_ref, None);
        assert_eq!(invalid.remote_detail_kind, Some(RemoteDetailKind::Null));
        assert_eq!(
            invalid.message(),
            "Preview automation type received an invalid locator (7 characters). Use aria-ref=<ref> from the latest snapshot or a Playwright role/text selector; put CSS in selector."
        );

        let not_editable = |detail| classify("PreviewAutomationTargetNotEditableError", detail);
        assert_eq!(
            not_editable(json!({ "selectorKind": "focused-element" })).message(),
            "Preview automation type requires an editable focused element."
        );
        assert_eq!(
            not_editable(json!({ "selectorKind": "selector", "selectorLength": 0 })).message(),
            "Preview automation type requires an editable selector (0 characters)."
        );
        assert_eq!(
            not_editable(json!({ "selectorKind": "other", "selectorLength": -1 })).message(),
            "Preview automation type requires an editable locator (7 characters)."
        );

        let too_large = |detail| classify("PreviewAutomationResultTooLargeError", detail);
        assert_eq!(
            too_large(json!({ "maximumBytes": 64 })).maximum_bytes,
            Some(64)
        );
        assert_eq!(
            too_large(json!({ "maximumBytes": 1.5 })).maximum_bytes,
            None
        );

        let control = |detail| classify("PreviewAutomationControlInterruptedError", detail);
        assert_eq!(
            control(json!("closed")).message(),
            "This browser tab is closed. Call preview_open."
        );
        assert_eq!(
            control(json!("unknown")).message(),
            "Preview automation type was interrupted on client client-1."
        );

        // A longer remote deadline never exceeds the request's, and only the server's own
        // browser may word the reason.
        let timeout = classify(
            "PreviewAutomationTimeoutError",
            json!({ "timeoutMs": 60_000, "reason": "remote words" }),
        );
        assert_eq!(timeout.timeout_ms, Some(15_000));
        assert_eq!(timeout.reason, None);

        let recording = classify("PreviewAutomationRecordingTooLargeError", json!([]));
        assert_eq!(
            serde_json::to_value(&recording).unwrap(),
            json!({
                "_tag": "PreviewAutomationRecordingTooLargeError",
                "threadId": "thread-1",
                "cause": {
                    "_tag": "PreviewAutomationRecordingTooLargeError",
                    "message": "é😀",
                    "detail": [],
                },
            })
        );
        assert_eq!(
            classify("PreviewAutomationUnavailableError", json!({})).tag,
            PreviewAutomationErrorTag::PreviewAutomationRemoteUnavailableError
        );
    }

    #[test]
    fn clips_the_server_browsers_reason() {
        let error = classify_response_error(
            &context(
                SERVER_BROWSER_AUTOMATION_CLIENT_ID,
                PreviewAutomationOperation::Open,
                &json!({}),
                15_000,
            ),
            &remote(json!({ "_tag": "Other", "message": "x".repeat(501) })),
        );
        assert_eq!(error.reason, Some("x".repeat(500)));
    }

    #[test]
    fn reads_the_tab_a_result_names() {
        assert_eq!(
            read_result_tab_id(&json!({ "tabId": "tab-1" })),
            Some(Some("tab-1".to_string()))
        );
        assert_eq!(read_result_tab_id(&json!({ "tabId": null })), Some(None));
        for result in [
            json!(null),
            json!({}),
            json!({ "tabId": 1 }),
            json!({ "tabId": " tab-1" }),
            json!({ "tabId": "" }),
            json!({ "tabId": "x".repeat(129) }),
        ] {
            assert_eq!(read_result_tab_id(&result), None);
        }
    }

    #[test]
    fn removes_only_what_belongs_to_the_connection() {
        let connect = |state: &mut BrokerState, client_id: &str| {
            let (queue, _events) = mpsc::unbounded_channel();
            let connection_id = format!("{client_id}-connection");
            state.clients.insert(
                client_id.to_string(),
                ClientConnection {
                    client_id: client_id.to_string(),
                    connection_id: connection_id.clone(),
                    environment_id: "environment-1".to_string(),
                    supported_operations: PREVIEW_AUTOMATION_V1_OPERATIONS.into(),
                    focused: false,
                    preferred: false,
                    live_tabs: Vec::new(),
                    focus_order: 0,
                    queue: queue.clone(),
                },
            );
            state.assignments.insert(
                client_id.to_string(),
                HostAssignment {
                    client_id: client_id.to_string(),
                    connection_id,
                    queue: queue.clone(),
                    tab_id: None,
                    tab_sequence: None,
                },
            );
            state.pending.insert(
                format!("{client_id}-request"),
                PendingRequest {
                    queue: queue.clone(),
                    deferred: oneshot::channel().0,
                    context: context(client_id, PreviewAutomationOperation::Status, &json!({}), 1),
                },
            );
            queue
        };
        let mut state = BrokerState::default();
        let replaced = connect(&mut state, "client-1");
        connect(&mut state, "client-2");
        let first = state.clients.get("client-1").unwrap();
        assert!(supports_operation(first, PreviewAutomationOperation::Click));
        assert!(!supports_operation(
            first,
            PreviewAutomationOperation::Resize
        ));

        let disconnected = remove_connection_from_state(&mut state, "client-1", &replaced);
        assert_eq!(disconnected.len(), 1);
        assert_eq!(disconnected[0].context.client_id, "client-1");
        assert_eq!(state.clients.keys().collect::<Vec<_>>(), ["client-2"]);
        assert_eq!(state.assignments.keys().collect::<Vec<_>>(), ["client-2"]);
        assert_eq!(
            state.pending.keys().collect::<Vec<_>>(),
            ["client-2-request"]
        );

        // A finalizer that runs late must not remove the connection that replaced its own.
        connect(&mut state, "client-1");
        assert!(remove_connection_from_state(&mut state, "client-1", &replaced).is_empty());
        assert!(state.clients.contains_key("client-1"));
    }

    #[test]
    fn keys_an_assignment_by_environment_session_and_thread() {
        let thread = McpThreadCaller {
            thread_id: "thread-1".to_string(),
            provider_session_id: "provider-session-1".to_string(),
            provider_instance_id: "codex".to_string(),
            subagent: false,
        };
        let scope = McpInvocationScope {
            environment_id: "environment-1".to_string(),
            capabilities: HashSet::new(),
            issued_at: 1.0,
            request_namespace: "provider-session-1".to_string(),
            thread: None,
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        };
        let scope = McpThreadInvocationScope {
            scope: &scope,
            thread: &thread,
        };
        assert_eq!(
            host_assignment_key(scope),
            "environment-1\0provider-session-1\0thread-1"
        );
        let error = PreviewAutomationError::unrouted(
            PreviewAutomationErrorTag::PreviewAutomationNoAvailableHostError,
            scope,
            PreviewAutomationOperation::Resize,
        );
        assert!(error.message().starts_with(
            "No preview automation host is available for resize in environment environment-1."
        ));
    }

    #[test]
    fn stream_events_match_the_contract() {
        let event = PreviewAutomationStreamEvent::Request {
            connection_id: "connection-1".to_string(),
            request: PreviewAutomationRequest {
                request_id: "preview-0".to_string(),
                thread_id: "thread-1".to_string(),
                tab_id: None,
                tab_id_explicit: Some(false),
                agent_session_id: None,
                operation: PreviewAutomationOperation::WaitFor,
                input: json!({}),
                timeout_ms: 15_000,
            },
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({
                "type": "request",
                "connectionId": "connection-1",
                "request": {
                    "requestId": "preview-0",
                    "threadId": "thread-1",
                    "tabIdExplicit": false,
                    "operation": "waitFor",
                    "input": {},
                    "timeoutMs": 15_000,
                },
            })
        );
    }
}

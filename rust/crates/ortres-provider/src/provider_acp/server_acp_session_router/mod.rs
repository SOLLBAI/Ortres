#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Ported from `packages/provider-acp/src/server/AcpSessionRouter.ts` lines 1-417.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::ready;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::acp_connection::{AcpRpcError, AcpRpcId};
use crate::provider_acp::server_adapter::acp_runtime::{AcpNotificationHandler, AcpRequestHandler};
use crate::provider_acp::server_adapter::{
    AcpCallback, AcpIncomingRequest, AcpOutgoingResponseFailure,
};

pub type RequestSlot = &'static str;

#[allow(non_upper_case_globals)]
pub const request_slots: [(RequestSlot, &str); 12] = [
    ("handleRequestPermission", "session/request_permission"),
    ("handleElicitation", "session/elicitation"),
    ("handleMcpConnect", "mcp/connect"),
    ("handleMcpMessage", "mcp/message"),
    ("handleMcpDisconnect", "mcp/disconnect"),
    ("handleReadTextFile", "fs/read_text_file"),
    ("handleWriteTextFile", "fs/write_text_file"),
    ("handleCreateTerminal", "terminal/create"),
    ("handleTerminalOutput", "terminal/output"),
    ("handleTerminalWaitForExit", "terminal/wait_for_exit"),
    ("handleTerminalKill", "terminal/kill"),
    ("handleTerminalRelease", "terminal/release"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRequestContext {
    pub request_id: String,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq)]
/// `packages/effect-acp/src/errors.ts`. The Effect schema issue counts and kinds have no
/// counterpart; a decoder passes the issue summary, which names paths and never payload values.
pub struct AcpError {
    /// The TypeScript `_tag`, such as `AcpRequestError`.
    pub error_tag: &'static str,
    /// Only an `AcpRequestError` has a code here; elsewhere it is 0. A process exit code is in
    /// `details`.
    pub code: i64,
    pub error_message: String,
    pub data: Option<Value>,
    pub method: Option<String>,
    pub operation: Option<String>,
    pub cause: Option<String>,
    pub details: Box<AcpErrorDetails>,
}

/// The members only some of the errors have.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpErrorDetails {
    /// Of an `AcpRequestError` or `AcpProtocolParseError`.
    pub request_id: Option<AcpRpcId>,
    /// Of an `AcpSpawnError`.
    pub command: Option<String>,
    /// Of an `AcpTransportError`.
    pub detail: Option<String>,
    /// Of an `AcpProcessExitedError`, as is `signal`.
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    /// Of an `AcpProcessExitedError` or `AcpTransportError`.
    pub pid: Option<i64>,
    pub stderr: Option<String>,
    /// Of an `AcpProtocolParseError`: the paths and reasons of the first issues.
    pub issue_summary: Option<String>,
    /// The `cause` that is itself an `AcpError`; `AcpError::cause` then holds its message.
    pub source: Option<AcpError>,
}

fn present(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

impl AcpError {
    fn new(error_tag: &'static str, error_message: impl Into<String>) -> Self {
        Self {
            error_tag,
            code: 0,
            error_message: error_message.into(),
            data: None,
            method: None,
            operation: None,
            cause: None,
            details: Box::default(),
        }
    }

    fn request(code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code,
            data,
            ..Self::new("AcpRequestError", message)
        }
    }

    pub fn tag(&self) -> &'static str {
        self.error_tag
    }

    /// `AcpSpawnError`.
    pub fn spawn(command: Option<&str>, cause: impl Into<String>) -> Self {
        let message = match present(command) {
            Some(command) => format!("Failed to spawn ACP process for command: {command}"),
            None => "Failed to spawn ACP process".to_owned(),
        };
        let mut error = Self::new("AcpSpawnError", message);
        error.cause = Some(cause.into());
        error.details.command = command.map(str::to_owned);
        error
    }

    /// `AcpProcessExitedError`. Its message ends with the `stderr` excerpt when there is one.
    pub fn process_exited(
        exit_code: Option<i64>,
        signal: Option<String>,
        pid: Option<i64>,
        stderr: Option<String>,
    ) -> Self {
        let mut message = match (&signal, exit_code) {
            (Some(signal), _) => format!("ACP process exited after signal {signal}"),
            (None, Some(code)) => format!("ACP process exited with code {code}"),
            (None, None) => "ACP process exited".to_owned(),
        };
        if let Some(excerpt) = present(stderr.as_deref().map(js_trim)) {
            message = format!("{message}\n{excerpt}");
        }
        let mut error = Self::new("AcpProcessExitedError", message);
        error.details.exit_code = exit_code;
        error.details.signal = signal;
        error.details.pid = pid;
        error.details.stderr = stderr;
        error
    }

    /// `AcpProtocolParseError`. `operation` is `encode-message`, `decode-wire-message` or
    /// `decode-notification-payload`.
    pub fn protocol_parse(
        operation: &str,
        method: Option<&str>,
        request_id: Option<AcpRpcId>,
        issue_summary: Option<String>,
        cause: impl Into<String>,
    ) -> Self {
        let of_method = method.map(|method| format!(" for method '{method}'"));
        let summary = issue_summary.as_ref().map(|summary| format!(": {summary}"));
        let mut error = Self::new(
            "AcpProtocolParseError",
            format!(
                "ACP protocol operation '{operation}' failed{}{}.",
                of_method.unwrap_or_default(),
                summary.unwrap_or_default()
            ),
        );
        error.operation = Some(operation.to_owned());
        error.method = method.map(str::to_owned);
        error.cause = Some(cause.into());
        error.details.request_id = request_id;
        error.details.issue_summary = issue_summary;
        error
    }

    /// `AcpProtocolParseError.fromEncodingError`.
    pub fn from_encoding_error(
        method: Option<&str>,
        request_id: Option<AcpRpcId>,
        cause: impl Into<String>,
    ) -> Self {
        Self::protocol_parse("encode-message", method, request_id, None, cause)
    }

    /// `AcpTransportError` with only a `detail`.
    pub fn transport(detail: &str, cause: impl Into<String>) -> Self {
        Self::transport_operation(None, None, Some(detail), None, cause)
    }

    /// `AcpTransportError`. `operation` is `call-rpc`, `read-input-stream` or
    /// `read-process-exit-status`.
    pub fn transport_operation(
        operation: Option<&str>,
        method: Option<&str>,
        detail: Option<&str>,
        pid: Option<i64>,
        cause: impl Into<String>,
    ) -> Self {
        let of_operation = present(operation).map(|operation| format!(" {operation}"));
        let of_method = present(method).map(|method| format!(" for method {method}"));
        // Callers often pass a sentence; strip its period so the message ends with exactly one.
        let of_detail = present(detail)
            .map(|detail| format!(": {}", detail.strip_suffix('.').unwrap_or(detail)));
        let mut error = Self::new(
            "AcpTransportError",
            format!(
                "ACP transport operation{} failed{}{}.",
                of_operation.unwrap_or_default(),
                of_method.unwrap_or_default(),
                of_detail.unwrap_or_default()
            ),
        );
        error.operation = operation.map(str::to_owned);
        error.method = method.map(str::to_owned);
        error.cause = Some(cause.into());
        error.details.detail = detail.map(str::to_owned);
        error.details.pid = pid;
        error
    }

    /// `AcpInputStreamEndedError`.
    pub fn input_stream_ended() -> Self {
        Self::new("AcpInputStreamEndedError", "ACP input stream ended.")
    }

    /// `AcpRequestError.parseError`; `None` is the default message, here and below.
    pub fn parse_error(message: Option<&str>, data: Option<Value>) -> Self {
        Self::request(-32700, message.unwrap_or("Parse error"), data)
    }

    pub fn invalid_request(message: Option<&str>, data: Option<Value>) -> Self {
        Self::request(-32600, message.unwrap_or("Invalid request"), data)
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::request(-32601, format!("Method not found: {method}"), None)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::request(-32602, message, None)
    }

    pub fn invalid_extension_payload(method: &str, cause: impl Into<String>) -> Self {
        Self {
            method: Some(method.to_owned()),
            operation: Some("decode-extension-request-payload".to_owned()),
            cause: Some(cause.into()),
            ..Self::invalid_params(format!(
                "Invalid payload for ACP extension method '{method}'."
            ))
        }
    }

    pub fn internal_error(message: Option<&str>, data: Option<Value>) -> Self {
        Self::request(-32603, message.unwrap_or("Internal error"), data)
    }

    pub fn auth_required(message: Option<&str>, data: Option<Value>) -> Self {
        Self::request(-32000, message.unwrap_or("Authentication required"), data)
    }

    pub fn resource_not_found(message: Option<&str>, data: Option<Value>) -> Self {
        Self::request(-32002, message.unwrap_or("Resource not found"), data)
    }

    /// `AcpRequestError.fromProtocolError`; the cause left out is the agent's message.
    pub fn from_protocol_error(
        error: &AcpRpcError,
        method: &str,
        request_id: Option<AcpRpcId>,
        cause: Option<String>,
    ) -> Self {
        Self::request(error.code, error.message.clone(), error.data.clone()).during(
            "receive-response",
            method,
            request_id,
            Some(cause.unwrap_or_else(|| error.message.clone())),
        )
    }

    pub fn from_extension_response_failure(
        method: &str,
        request_id: AcpRpcId,
        cause: impl Into<String>,
    ) -> Self {
        Self::internal_error(Some("Extension request failed"), None).during(
            "receive-response",
            method,
            Some(request_id),
            Some(cause.into()),
        )
    }

    pub fn from_extension_response_encoding_error(
        method: &str,
        request_id: AcpRpcId,
        cause: AcpError,
    ) -> Self {
        Self::internal_error(None, None)
            .during("encode-extension-response", method, Some(request_id), None)
            .caused_by(cause)
    }

    pub fn unsupported_streaming_response(method: &str, request_id: AcpRpcId) -> Self {
        Self::internal_error(
            Some("Streaming extension responses are not supported"),
            None,
        )
        .during("receive-streaming-response", method, Some(request_id), None)
    }

    pub fn from_core_handler_error(error: AcpError, method: &str) -> Self {
        if error.error_tag == "AcpRequestError" {
            return error;
        }
        let message = format!("ACP request handler failed for method '{method}'");
        Self::internal_error(Some(&message), None)
            .during("handle-request", method, None, None)
            .caused_by(error)
    }

    pub fn from_extension_handler_error(error: AcpError, method: &str) -> Self {
        if error.error_tag == "AcpRequestError" {
            return error;
        }
        let message = format!("ACP extension request handler failed for method '{method}'");
        Self::internal_error(Some(&message), None)
            .during("handle-extension-request", method, None, None)
            .caused_by(error)
    }

    fn during(
        mut self,
        operation: &str,
        method: &str,
        request_id: Option<AcpRpcId>,
        cause: Option<String>,
    ) -> Self {
        self.operation = Some(operation.to_owned());
        self.method = Some(method.to_owned());
        self.cause = cause;
        self.details.request_id = request_id;
        self
    }

    fn caused_by(mut self, cause: AcpError) -> Self {
        self.cause = Some(cause.error_message.clone());
        self.details.source = Some(cause);
        self
    }

    /// `AcpRequestError.toProtocolError`: what the agent is sent.
    pub fn to_protocol_error(&self) -> AcpRpcError {
        AcpRpcError {
            code: self.code,
            message: self.error_message.clone(),
            data: self.data.clone(),
        }
    }
}

impl fmt::Display for AcpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.error_message)
    }
}

impl std::error::Error for AcpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let source = self.details.source.as_ref()?;
        Some(source)
    }
}

pub type RequestHandler = AcpRequestHandler;
pub type Notify = AcpNotificationHandler;
pub type ExtRequest = AcpRequestHandler;

pub type UnknownExtRequestHandler = Arc<
    dyn Fn(String, Value, AcpRequestContext) -> BoxFuture<'static, Result<Value, AcpError>>
        + Send
        + Sync,
>;
pub type UnknownExtNotificationHandler =
    Arc<dyn Fn(String, Value) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync>;

#[derive(Clone)]
pub struct AcpRoutedSessionCallbacks {
    pub on_incoming_request: Option<AcpCallback<AcpIncomingRequest>>,
    pub on_outgoing_response: Option<AcpCallback<String>>,
    pub on_outgoing_response_failure: Option<AcpCallback<AcpOutgoingResponseFailure>>,
    pub on_termination: AcpCallback<AcpError>,
}

pub struct RoutedEntry {
    pub callbacks: AcpRoutedSessionCallbacks,
    pub requests: HashMap<RequestSlot, RequestHandler>,
    pub session_updates: Vec<Notify>,
    pub elicitation_completions: Vec<Notify>,
    pub mcp_notification: Option<Notify>,
    pub unknown_ext_request: Option<UnknownExtRequestHandler>,
    pub unknown_ext_notification: Option<UnknownExtNotificationHandler>,
    pub ext_requests: HashMap<String, ExtRequest>,
    pub ext_notifications: HashMap<String, Notify>,
    pub session_ids: HashSet<String>,
}

/// The connection takes these as they are.
#[derive(Clone)]
pub struct AcpConnectionCallbacks {
    pub on_incoming_request: AcpCallback<AcpIncomingRequest>,
    pub on_outgoing_response: AcpCallback<String>,
    pub on_outgoing_response_failure: AcpCallback<AcpOutgoingResponseFailure>,
}

pub trait AcpClient: Send + Sync {
    fn handle_request_permission(&self, handler: RequestHandler);
    fn handle_elicitation(&self, handler: RequestHandler);
    fn handle_mcp_connect(&self, handler: RequestHandler);
    fn handle_mcp_message(&self, handler: RequestHandler);
    fn handle_mcp_disconnect(&self, handler: RequestHandler);
    fn handle_read_text_file(&self, handler: RequestHandler);
    fn handle_write_text_file(&self, handler: RequestHandler);
    fn handle_create_terminal(&self, handler: RequestHandler);
    fn handle_terminal_output(&self, handler: RequestHandler);
    fn handle_terminal_wait_for_exit(&self, handler: RequestHandler);
    fn handle_terminal_kill(&self, handler: RequestHandler);
    fn handle_terminal_release(&self, handler: RequestHandler);
    fn handle_mcp_notification(&self, handler: Notify);
    fn handle_session_update(&self, handler: Notify);
    fn handle_elicitation_complete(&self, handler: Notify);
    fn handle_unknown_ext_request(&self, handler: UnknownExtRequestHandler);
    fn handle_unknown_ext_notification(&self, handler: UnknownExtNotificationHandler);
    fn handle_ext_request(&self, method: &str, handler: ExtRequest);
    fn handle_ext_notification(&self, method: &str, handler: Notify);
}

type EntryRef = Arc<Mutex<RoutedEntry>>;
type SharedState = Arc<Mutex<RouterState>>;

struct RouterState {
    entries: Vec<EntryRef>,
    by_session_id: HashMap<String, EntryRef>,
    by_server_id: HashMap<String, EntryRef>,
    by_connection_id: HashMap<String, EntryRef>,
    by_request_id: HashMap<String, EntryRef>,
    client: Option<Arc<dyn AcpClient>>,
    ext_request_methods: HashSet<String>,
    ext_notification_methods: HashSet<String>,
    #[cfg(test)]
    logs: Vec<DroppedLog>,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct DroppedLog {
    message: &'static str,
    method: String,
    key: String,
}

#[derive(Clone)]
pub struct AcpRoutedClientHandlers {
    entry: EntryRef,
    state: SharedState,
}

pub struct AcpRoutedSession {
    pub handlers: AcpRoutedClientHandlers,
    entry: EntryRef,
    state: SharedState,
}

pub struct AcpSessionRouter {
    state: SharedState,
}

enum Resolution {
    Entry(EntryRef),
    Unrouted,
    Unknown { key: String },
}

fn lock_state(state: &SharedState) -> MutexGuard<'_, RouterState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_entry(entry: &EntryRef) -> MutexGuard<'_, RoutedEntry> {
    entry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn field(value: &Value, key: &str) -> Option<String> {
    let object = value.as_object()?;
    let found = object.get(key)?;
    found.as_str().map(str::to_owned)
}

fn resolve(state: &SharedState, payload: &Value) -> Resolution {
    let state_guard = lock_state(state);
    if let Some(id) = field(payload, "sessionId") {
        return match state_guard.by_session_id.get(&id) {
            Some(entry) => Resolution::Entry(entry.clone()),
            None => Resolution::Unknown {
                key: format!("sessionId={id}"),
            },
        };
    }
    if let Some(id) = field(payload, "serverId") {
        return match state_guard.by_server_id.get(&id) {
            Some(entry) => Resolution::Entry(entry.clone()),
            None => Resolution::Unknown {
                key: format!("serverId={id}"),
            },
        };
    }
    if let Some(id) = field(payload, "connectionId") {
        return match state_guard.by_connection_id.get(&id) {
            Some(entry) => Resolution::Entry(entry.clone()),
            None => Resolution::Unknown {
                key: format!("connectionId={id}"),
            },
        };
    }
    Resolution::Unrouted
}

fn log_dropped(state: &SharedState, method: &str, key: &str) {
    let message = "ACP message for an unknown session was dropped.";
    eprintln!("{message} {}", json!({ "method": method, "key": key }));
    #[cfg(test)]
    lock_state(state).logs.push(DroppedLog {
        message,
        method: method.to_owned(),
        key: key.to_owned(),
    });
    #[cfg(not(test))]
    let _ = state;
}

fn request_entry(state: &SharedState, method: &str, payload: &Value) -> Result<EntryRef, AcpError> {
    match resolve(state, payload) {
        Resolution::Entry(entry) => Ok(entry),
        Resolution::Unrouted => {
            let fallback = lock_state(state).entries.first().cloned();
            if let Some(fallback) = fallback {
                Ok(fallback)
            } else {
                log_dropped(state, method, "none");
                Err(AcpError::invalid_params(format!(
                    "No ACP session handles {method}."
                )))
            }
        }
        Resolution::Unknown { key } => {
            log_dropped(state, method, &key);
            Err(AcpError::invalid_params(format!(
                "No ACP session handles {method}."
            )))
        }
    }
}

fn notification_targets(state: &SharedState, method: &str, payload: &Value) -> Vec<EntryRef> {
    match resolve(state, payload) {
        Resolution::Entry(entry) => vec![entry],
        Resolution::Unrouted => lock_state(state).entries.clone(),
        Resolution::Unknown { key } => {
            let mut targets = lock_state(state).entries.clone();
            targets.retain(|entry| lock_entry(entry).session_ids.is_empty());
            if targets.is_empty() {
                log_dropped(state, method, &key);
            }
            targets
        }
    }
}

async fn notify<F>(
    state: SharedState,
    method: String,
    payload: Value,
    pick: F,
) -> Result<(), AcpError>
where
    F: Fn(&RoutedEntry) -> Vec<Notify> + Send,
{
    for entry in notification_targets(&state, &method, &payload) {
        let handlers = pick(&lock_entry(&entry));
        for handler in handlers {
            handler(payload.clone()).await?;
        }
    }
    Ok(())
}

fn unknown_notification(entry: &RoutedEntry, method: &str) -> Vec<Notify> {
    let Some(unknown) = entry.unknown_ext_notification.clone() else {
        return Vec::new();
    };
    let method = method.to_owned();
    let handler: Notify = Arc::new(move |params| unknown(method.clone(), params));
    vec![handler]
}

fn dispatch_request(state: SharedState, slot: RequestSlot, method: &'static str) -> RequestHandler {
    Arc::new(move |payload, context| {
        let state = state.clone();
        Box::pin(async move {
            let entry = request_entry(&state, method, &payload)?;
            let handler = lock_entry(&entry).requests.get(slot).cloned();
            let Some(handler) = handler else {
                return Err(AcpError::method_not_found(method));
            };
            let response = handler(payload.clone(), context).await?;
            if slot == "handleMcpConnect" {
                if let Some(connection_id) = field(&response, "connectionId") {
                    lock_state(&state)
                        .by_connection_id
                        .insert(connection_id, entry);
                }
            } else if slot == "handleMcpDisconnect"
                && let Some(connection_id) = field(&payload, "connectionId")
            {
                lock_state(&state).by_connection_id.remove(&connection_id);
            }
            Ok(response)
        })
    })
}

fn register_ext_request(state: &SharedState, method: &str) {
    let client = lock_state(state).client.clone();
    let Some(client) = client else {
        return;
    };
    let handler_state = state.clone();
    let handler_method = method.to_owned();
    let handler: ExtRequest = Arc::new(move |payload, context| {
        let state = handler_state.clone();
        let method = handler_method.clone();
        Box::pin(async move {
            let entry = request_entry(&state, &method, &payload)?;
            let (session_handler, unknown_handler) = {
                let entry = lock_entry(&entry);
                (
                    entry.ext_requests.get(&method).cloned(),
                    entry.unknown_ext_request.clone(),
                )
            };
            if let Some(handler) = session_handler {
                handler(payload, context).await
            } else if let Some(unknown_handler) = unknown_handler {
                unknown_handler(method, payload, context).await
            } else {
                Err(AcpError::method_not_found(&method))
            }
        })
    });
    client.handle_ext_request(method, handler);
}

fn register_ext_notification(state: &SharedState, method: &str) {
    let client = lock_state(state).client.clone();
    let Some(client) = client else {
        return;
    };
    let handler_state = state.clone();
    let handler_method = method.to_owned();
    let handler: Notify = Arc::new(move |payload| {
        let method = handler_method.clone();
        Box::pin(notify(
            handler_state.clone(),
            handler_method.clone(),
            payload,
            move |entry| match entry.ext_notifications.get(&method) {
                Some(handler) => vec![handler.clone()],
                None => unknown_notification(entry, &method),
            },
        ))
    });
    client.handle_ext_notification(method, handler);
}

impl AcpRoutedClientHandlers {
    fn register_request(&self, slot: RequestSlot, handler: RequestHandler) {
        lock_entry(&self.entry).requests.insert(slot, handler);
    }

    pub fn handle_request_permission(&self, handler: RequestHandler) {
        self.register_request("handleRequestPermission", handler);
    }

    pub fn handle_elicitation(&self, handler: RequestHandler) {
        self.register_request("handleElicitation", handler);
    }

    pub fn handle_mcp_connect(&self, handler: RequestHandler) {
        self.register_request("handleMcpConnect", handler);
    }

    pub fn handle_mcp_message(&self, handler: RequestHandler) {
        self.register_request("handleMcpMessage", handler);
    }

    pub fn handle_mcp_disconnect(&self, handler: RequestHandler) {
        self.register_request("handleMcpDisconnect", handler);
    }

    pub fn handle_read_text_file(&self, handler: RequestHandler) {
        self.register_request("handleReadTextFile", handler);
    }

    pub fn handle_write_text_file(&self, handler: RequestHandler) {
        self.register_request("handleWriteTextFile", handler);
    }

    pub fn handle_create_terminal(&self, handler: RequestHandler) {
        self.register_request("handleCreateTerminal", handler);
    }

    pub fn handle_terminal_output(&self, handler: RequestHandler) {
        self.register_request("handleTerminalOutput", handler);
    }

    pub fn handle_terminal_wait_for_exit(&self, handler: RequestHandler) {
        self.register_request("handleTerminalWaitForExit", handler);
    }

    pub fn handle_terminal_kill(&self, handler: RequestHandler) {
        self.register_request("handleTerminalKill", handler);
    }

    pub fn handle_terminal_release(&self, handler: RequestHandler) {
        self.register_request("handleTerminalRelease", handler);
    }

    pub fn handle_mcp_notification(&self, handler: Notify) {
        lock_entry(&self.entry).mcp_notification = Some(handler);
    }

    pub fn handle_session_update(&self, handler: Notify) {
        lock_entry(&self.entry).session_updates.push(handler);
    }

    pub fn handle_elicitation_complete(&self, handler: Notify) {
        lock_entry(&self.entry)
            .elicitation_completions
            .push(handler);
    }

    pub fn handle_unknown_ext_request(&self, handler: UnknownExtRequestHandler) {
        lock_entry(&self.entry).unknown_ext_request = Some(handler);
    }

    pub fn handle_unknown_ext_notification(&self, handler: UnknownExtNotificationHandler) {
        lock_entry(&self.entry).unknown_ext_notification = Some(handler);
    }

    pub fn handle_ext_request<D>(&self, method: &str, decode: D, handler: ExtRequest)
    where
        D: Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        let method_for_error = method.to_owned();
        let wrapped: ExtRequest = Arc::new(move |params, context| match decode(&params) {
            Ok(decoded) => handler(decoded, context),
            Err(cause) => Box::pin(ready(Err(AcpError::invalid_extension_payload(
                &method_for_error,
                cause,
            )))),
        });
        lock_entry(&self.entry)
            .ext_requests
            .insert(method.to_owned(), wrapped);
        let should_register = {
            let mut state = lock_state(&self.state);
            if state.ext_request_methods.contains(method) {
                false
            } else {
                state.ext_request_methods.insert(method.to_owned());
                true
            }
        };
        if should_register {
            register_ext_request(&self.state, method);
        }
    }

    pub fn handle_ext_notification<D>(&self, method: &str, decode: D, handler: Notify)
    where
        D: Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        let method_for_error = method.to_owned();
        let wrapped: Notify = Arc::new(move |params| match decode(&params) {
            Ok(decoded) => handler(decoded),
            Err(cause) => Box::pin(ready(Err(AcpError::invalid_extension_payload(
                &method_for_error,
                cause,
            )))),
        });
        lock_entry(&self.entry)
            .ext_notifications
            .insert(method.to_owned(), wrapped);
        let should_register = {
            let mut state = lock_state(&self.state);
            if state.ext_notification_methods.contains(method) {
                false
            } else {
                state.ext_notification_methods.insert(method.to_owned());
                true
            }
        };
        if should_register {
            register_ext_notification(&self.state, method);
        }
    }
}

fn remove_from(index: &mut HashMap<String, EntryRef>, entry: &EntryRef) {
    index.retain(|_, value| !Arc::ptr_eq(value, entry));
}

fn on_incoming_request(state: &SharedState, request: AcpIncomingRequest) -> BoxFuture<'static, ()> {
    let entry = match resolve(state, &request.payload) {
        Resolution::Entry(entry) => Some(entry),
        Resolution::Unrouted => lock_state(state).entries.first().cloned(),
        Resolution::Unknown { .. } => None,
    };
    let Some(entry) = entry else {
        return Box::pin(ready(()));
    };
    lock_state(state)
        .by_request_id
        .insert(request.request_id.clone(), entry.clone());
    let callback = lock_entry(&entry).callbacks.on_incoming_request.clone();
    run_callback(callback, request)
}

fn answered_entry(state: &SharedState, request_id: &str) -> Option<EntryRef> {
    lock_state(state).by_request_id.remove(request_id)
}

fn on_outgoing_response(state: &SharedState, request_id: String) -> BoxFuture<'static, ()> {
    let callback = answered_entry(state, &request_id)
        .and_then(|entry| lock_entry(&entry).callbacks.on_outgoing_response.clone());
    run_callback(callback, request_id)
}

fn on_outgoing_response_failure(
    state: &SharedState,
    failure: AcpOutgoingResponseFailure,
) -> BoxFuture<'static, ()> {
    let callback = answered_entry(state, &failure.request_id).and_then(|entry| {
        lock_entry(&entry)
            .callbacks
            .on_outgoing_response_failure
            .clone()
    });
    run_callback(callback, failure)
}

fn run_callback<Input>(
    callback: Option<AcpCallback<Input>>,
    input: Input,
) -> BoxFuture<'static, ()> {
    match callback {
        Some(callback) => callback(input),
        None => Box::pin(ready(())),
    }
}

impl AcpRoutedSession {
    pub fn claim(&self, value: &Value) {
        if let Some(session_id) = field(value, "sessionId") {
            lock_entry(&self.entry)
                .session_ids
                .insert(session_id.clone());
            lock_state(&self.state)
                .by_session_id
                .insert(session_id, self.entry.clone());
        }
        let Some(servers) = value
            .as_object()
            .and_then(|object| object.get("mcpServers"))
            .and_then(Value::as_array)
        else {
            return;
        };
        for server in servers {
            if let Some(server_id) = field(server, "serverId") {
                lock_state(&self.state)
                    .by_server_id
                    .insert(server_id, self.entry.clone());
            }
        }
    }

    pub fn release(&self) {
        let mut state_guard = lock_state(&self.state);
        if let Some(index) = state_guard
            .entries
            .iter()
            .position(|entry| Arc::ptr_eq(entry, &self.entry))
        {
            state_guard.entries.remove(index);
        }
        remove_from(&mut state_guard.by_session_id, &self.entry);
        remove_from(&mut state_guard.by_server_id, &self.entry);
        remove_from(&mut state_guard.by_connection_id, &self.entry);
        remove_from(&mut state_guard.by_request_id, &self.entry);
    }
}

impl AcpSessionRouter {
    pub fn register(&self, callbacks: AcpRoutedSessionCallbacks) -> AcpRoutedSession {
        let entry: EntryRef = Arc::new(Mutex::new(RoutedEntry {
            callbacks,
            requests: HashMap::new(),
            session_updates: Vec::new(),
            elicitation_completions: Vec::new(),
            mcp_notification: None,
            unknown_ext_request: None,
            unknown_ext_notification: None,
            ext_requests: HashMap::new(),
            ext_notifications: HashMap::new(),
            session_ids: HashSet::new(),
        }));
        lock_state(&self.state).entries.push(entry.clone());
        AcpRoutedSession {
            handlers: AcpRoutedClientHandlers {
                entry: entry.clone(),
                state: self.state.clone(),
            },
            entry,
            state: self.state.clone(),
        }
    }

    pub fn connection_callbacks(&self) -> AcpConnectionCallbacks {
        let incoming_state = self.state.clone();
        let outgoing_state = self.state.clone();
        let failure_state = self.state.clone();
        AcpConnectionCallbacks {
            on_incoming_request: Arc::new(move |request| {
                on_incoming_request(&incoming_state, request)
            }),
            on_outgoing_response: Arc::new(move |request_id| {
                on_outgoing_response(&outgoing_state, request_id)
            }),
            on_outgoing_response_failure: Arc::new(move |failure| {
                on_outgoing_response_failure(&failure_state, failure)
            }),
        }
    }

    pub async fn terminate(&self, error: AcpError) {
        let entries = lock_state(&self.state).entries.clone();
        for entry in entries {
            let callback = lock_entry(&entry).callbacks.on_termination.clone();
            callback(error.clone()).await;
        }
    }

    /// Lets go of the client. The client's callbacks hold this router, so neither is freed before.
    pub fn uninstall(&self) {
        let client = lock_state(&self.state).client.take();
        drop(client);
    }

    /// Gone once nothing holds the router or its callbacks.
    #[cfg(test)]
    pub(crate) fn probe(&self) -> std::sync::Weak<dyn Send + Sync> {
        let state: Arc<dyn Send + Sync> = self.state.clone();
        Arc::downgrade(&state)
    }

    pub fn install(&self, acp: Arc<dyn AcpClient>) {
        lock_state(&self.state).client = Some(acp.clone());
        for (slot, method) in request_slots {
            let handler = dispatch_request(self.state.clone(), slot, method);
            match slot {
                "handleRequestPermission" => acp.handle_request_permission(handler),
                "handleElicitation" => acp.handle_elicitation(handler),
                "handleMcpConnect" => acp.handle_mcp_connect(handler),
                "handleMcpMessage" => acp.handle_mcp_message(handler),
                "handleMcpDisconnect" => acp.handle_mcp_disconnect(handler),
                "handleReadTextFile" => acp.handle_read_text_file(handler),
                "handleWriteTextFile" => acp.handle_write_text_file(handler),
                "handleCreateTerminal" => acp.handle_create_terminal(handler),
                "handleTerminalOutput" => acp.handle_terminal_output(handler),
                "handleTerminalWaitForExit" => acp.handle_terminal_wait_for_exit(handler),
                "handleTerminalKill" => acp.handle_terminal_kill(handler),
                "handleTerminalRelease" => acp.handle_terminal_release(handler),
                _ => {}
            }
        }
        let state = self.state.clone();
        acp.handle_mcp_notification(Arc::new(move |payload| {
            let method = "mcp/message".to_owned();
            Box::pin(notify(state.clone(), method, payload, |entry| {
                entry.mcp_notification.iter().cloned().collect()
            }))
        }));
        let state = self.state.clone();
        acp.handle_session_update(Arc::new(move |payload| {
            let method = "session/update".to_owned();
            Box::pin(notify(state.clone(), method, payload, |entry| {
                entry.session_updates.clone()
            }))
        }));
        let state = self.state.clone();
        acp.handle_elicitation_complete(Arc::new(move |payload| {
            let method = "session/elicitation/complete".to_owned();
            Box::pin(notify(state.clone(), method, payload, |entry| {
                entry.elicitation_completions.clone()
            }))
        }));
        let state = self.state.clone();
        acp.handle_unknown_ext_request(Arc::new(move |method, payload, context| {
            let state = state.clone();
            Box::pin(async move {
                let entry = request_entry(&state, &method, &payload)?;
                let handler = lock_entry(&entry).unknown_ext_request.clone();
                match handler {
                    Some(handler) => handler(method, payload, context).await,
                    None => Err(AcpError::method_not_found(&method)),
                }
            })
        }));
        let state = self.state.clone();
        acp.handle_unknown_ext_notification(Arc::new(move |method, payload| {
            let picked = method.clone();
            Box::pin(notify(state.clone(), method, payload, move |entry| {
                unknown_notification(entry, &picked)
            }))
        }));
    }
}

pub fn make_acp_session_router() -> AcpSessionRouter {
    AcpSessionRouter {
        state: Arc::new(Mutex::new(RouterState {
            entries: Vec::new(),
            by_session_id: HashMap::new(),
            by_server_id: HashMap::new(),
            by_connection_id: HashMap::new(),
            by_request_id: HashMap::new(),
            client: None,
            ext_request_methods: HashSet::new(),
            ext_notification_methods: HashSet::new(),
            #[cfg(test)]
            logs: Vec::new(),
        })),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod error_tests {
    use serde_json::json;

    use super::*;
    use crate::provider_acp::server_adapter::prompt_inactivity_paused::acp_error_value;

    fn id(id: &str) -> AcpRpcId {
        AcpRpcId::String(id.to_owned())
    }

    // errors.test.ts:15; `callRpc` itself belongs to the client.
    #[test]
    fn a_failed_call_names_its_method_and_not_its_cause() {
        let error = AcpError::transport_operation(
            Some("call-rpc"),
            Some("session/new"),
            None,
            None,
            "connection details that must not become the public message",
        );
        assert_eq!(error.tag(), "AcpTransportError");
        assert_eq!(error.operation.as_deref(), Some("call-rpc"));
        assert_eq!(error.method.as_deref(), Some("session/new"));
        assert_eq!(
            error.to_string(),
            "ACP transport operation call-rpc failed for method session/new."
        );
        assert_eq!(
            error.cause.as_deref(),
            Some("connection details that must not become the public message")
        );
    }

    // errors.test.ts:56
    #[test]
    fn a_transport_message_has_the_detail_and_one_period() {
        let cause = "connection refused at a private endpoint";
        for (detail, message) in [
            (
                "ACP replay did not consume all frames",
                "ACP transport operation failed: ACP replay did not consume all frames.",
            ),
            ("Sign in.", "ACP transport operation failed: Sign in."),
            ("Wait...", "ACP transport operation failed: Wait..."),
            ("", "ACP transport operation failed."),
        ] {
            let error = AcpError::transport(detail, cause);
            assert_eq!(error.to_string(), message);
            assert_eq!(error.cause.as_deref(), Some(cause));
            assert_eq!(error.details.detail.as_deref(), Some(detail));
        }
    }

    // errors.test.ts:69
    #[test]
    fn keeps_a_handler_failure_behind_a_stable_request_error() {
        let cause = AcpError::transport_operation(
            Some("read-input-stream"),
            None,
            None,
            Some(7),
            "private transport diagnostics",
        );
        let request = AcpError::invalid_params("no");
        for (wrap, operation, message) in [
            (
                AcpError::from_extension_handler_error as fn(AcpError, &str) -> AcpError,
                "handle-extension-request",
                "ACP extension request handler failed for method 'x/test'",
            ),
            (
                AcpError::from_core_handler_error,
                "handle-request",
                "ACP request handler failed for method 'x/test'",
            ),
        ] {
            let error = wrap(cause.clone(), "x/test");
            assert_eq!(error.code, -32603);
            assert_eq!(error.method.as_deref(), Some("x/test"));
            assert_eq!(error.operation.as_deref(), Some(operation));
            assert_eq!(error.details.source.as_ref(), Some(&cause));
            assert_eq!(error.to_string(), message);
            assert_eq!(wrap(request.clone(), "x/test"), request);
        }
    }

    // errors.test.ts:86, without the issue counts and kinds.
    #[test]
    fn keeps_payload_values_out_of_everything_but_the_cause() {
        let secret = r#"invalid type: string "acp-schema-payload-secret", expected f64"#;
        let extension = AcpError::invalid_extension_payload("x/private", secret);
        assert_eq!(extension.method.as_deref(), Some("x/private"));
        assert_eq!(
            extension.operation.as_deref(),
            Some("decode-extension-request-payload")
        );
        assert_eq!(
            json!(extension.to_protocol_error()),
            json!({
                "code": -32602,
                "message": "Invalid payload for ACP extension method 'x/private'.",
            })
        );
        let notification = AcpError::protocol_parse(
            "decode-notification-payload",
            Some("x/private"),
            None,
            None,
            secret,
        );
        for mut error in [extension, notification] {
            assert_eq!(error.cause.take().as_deref(), Some(secret));
            assert!(!format!("{error:?}").contains("secret"));
        }
    }

    // errors.test.ts:126; the decoder makes the summary.
    #[test]
    fn a_parse_message_has_the_issue_summary() {
        let error = AcpError::protocol_parse(
            "decode-notification-payload",
            Some("session/update"),
            None,
            Some("update.used missing, update.size wrong type, env.* wrong type".to_owned()),
            "decode",
        );
        assert_eq!(
            error.to_string(),
            "ACP protocol operation 'decode-notification-payload' failed for method 'session/update': update.used missing, update.size wrong type, env.* wrong type."
        );
        let error = AcpError::from_encoding_error(None, Some(id("1")), "cyclic");
        assert_eq!(
            error.to_string(),
            "ACP protocol operation 'encode-message' failed."
        );
        assert_eq!(error.details.request_id, Some(id("1")));
    }

    #[test]
    fn tells_the_ways_a_process_ends_apart() {
        for (code, signal, stderr, message) in [
            (Some(0), None, None, "ACP process exited with code 0"),
            (Some(3), None, Some(" \n"), "ACP process exited with code 3"),
            (
                None,
                Some("SIGKILL"),
                Some("\nout of memory\n"),
                "ACP process exited after signal SIGKILL\nout of memory",
            ),
            (None, None, None, "ACP process exited"),
        ] {
            let (signal, stderr) = (signal.map(str::to_owned), stderr.map(str::to_owned));
            let error = AcpError::process_exited(code, signal.clone(), Some(42), stderr);
            assert_eq!(error.tag(), "AcpProcessExitedError");
            assert_eq!(error.to_string(), message);
            assert_eq!(error.details.exit_code, code);
            assert_eq!(error.details.signal, signal);
            assert_eq!(error.details.pid, Some(42));
        }
        let error = AcpError::process_exited(None, Some("SIGTERM".to_owned()), Some(42), None);
        assert_eq!(
            acp_error_value(&error),
            json!({
                "_tag": "AcpProcessExitedError",
                "message": "ACP process exited after signal SIGTERM",
                "errorMessage": "ACP process exited after signal SIGTERM",
                "pid": 42,
                "signal": "SIGTERM",
            })
        );
    }

    #[test]
    fn spawn_and_stream_errors_have_their_messages() {
        let spawned = AcpError::spawn(Some("kimi"), "ENOENT");
        assert_eq!(
            spawned.to_string(),
            "Failed to spawn ACP process for command: kimi"
        );
        assert_eq!(spawned.details.command.as_deref(), Some("kimi"));
        assert_eq!(
            AcpError::spawn(None, "ENOENT").to_string(),
            "Failed to spawn ACP process"
        );
        let ended = AcpError::input_stream_ended();
        assert_eq!(ended.tag(), "AcpInputStreamEndedError");
        assert_eq!(ended.to_string(), "ACP input stream ended.");
    }

    #[test]
    fn request_errors_have_their_codes_and_default_messages() {
        for (error, code, message) in [
            (AcpError::parse_error(None, None), -32700, "Parse error"),
            (
                AcpError::invalid_request(None, None),
                -32600,
                "Invalid request",
            ),
            (
                AcpError::internal_error(None, None),
                -32603,
                "Internal error",
            ),
            (
                AcpError::auth_required(None, None),
                -32000,
                "Authentication required",
            ),
            (
                AcpError::resource_not_found(None, None),
                -32002,
                "Resource not found",
            ),
        ] {
            assert_eq!(error.tag(), "AcpRequestError");
            assert_eq!((error.code, error.to_string().as_str()), (code, message));
        }
        let error = AcpError::internal_error(Some("busy"), Some(json!({ "a": 1 })));
        assert_eq!(
            json!(error.to_protocol_error()),
            json!({ "code": -32603, "message": "busy", "data": { "a": 1 } })
        );
    }

    #[test]
    fn a_response_failure_names_its_request() {
        let refused = AcpRpcError {
            code: -32000,
            message: "Sign in".to_owned(),
            data: Some(json!({ "why": 1 })),
        };
        let error = AcpError::from_protocol_error(&refused, "session/new", Some(id("7")), None);
        assert_eq!(error.to_protocol_error(), refused);
        assert_eq!(error.operation.as_deref(), Some("receive-response"));
        assert_eq!(error.details.request_id, Some(id("7")));
        assert_eq!(error.cause.as_deref(), Some("Sign in"));

        let failed = AcpError::from_extension_response_failure("x/a", id("8"), "die");
        assert_eq!(failed.to_string(), "Extension request failed");
        let streaming = AcpError::unsupported_streaming_response("x/a", id("9"));
        assert_eq!(
            streaming.to_string(),
            "Streaming extension responses are not supported"
        );
        assert_eq!(streaming.cause, None);
        let encoding = AcpError::from_encoding_error(Some("x/a"), Some(id("9")), "cyclic");
        let error =
            AcpError::from_extension_response_encoding_error("x/a", id("9"), encoding.clone());
        assert_eq!(error.to_string(), "Internal error");
        assert_eq!(error.details.source, Some(encoding));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tokio::sync::Semaphore;

    #[derive(Default)]
    struct CapturedHandlers {
        requests: HashMap<RequestSlot, RequestHandler>,
        mcp_notification: Option<Notify>,
        session_update: Option<Notify>,
        elicitation_complete: Option<Notify>,
        unknown_ext_request: Option<UnknownExtRequestHandler>,
        unknown_ext_notification: Option<UnknownExtNotificationHandler>,
        ext_requests: HashMap<String, ExtRequest>,
        ext_notifications: HashMap<String, Notify>,
        ext_request_registrations: usize,
        ext_notification_registrations: usize,
    }

    #[derive(Default)]
    struct RecordedClient {
        handlers: Mutex<CapturedHandlers>,
    }

    impl RecordedClient {
        fn captured(&self) -> MutexGuard<'_, CapturedHandlers> {
            self.handlers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    impl AcpClient for RecordedClient {
        fn handle_request_permission(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleRequestPermission", handler);
        }
        fn handle_elicitation(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleElicitation", handler);
        }
        fn handle_mcp_connect(&self, handler: RequestHandler) {
            self.captured().requests.insert("handleMcpConnect", handler);
        }
        fn handle_mcp_message(&self, handler: RequestHandler) {
            self.captured().requests.insert("handleMcpMessage", handler);
        }
        fn handle_mcp_disconnect(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleMcpDisconnect", handler);
        }
        fn handle_read_text_file(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleReadTextFile", handler);
        }
        fn handle_write_text_file(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleWriteTextFile", handler);
        }
        fn handle_create_terminal(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleCreateTerminal", handler);
        }
        fn handle_terminal_output(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleTerminalOutput", handler);
        }
        fn handle_terminal_wait_for_exit(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleTerminalWaitForExit", handler);
        }
        fn handle_terminal_kill(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleTerminalKill", handler);
        }
        fn handle_terminal_release(&self, handler: RequestHandler) {
            self.captured()
                .requests
                .insert("handleTerminalRelease", handler);
        }
        fn handle_mcp_notification(&self, handler: Notify) {
            self.captured().mcp_notification = Some(handler);
        }
        fn handle_session_update(&self, handler: Notify) {
            self.captured().session_update = Some(handler);
        }
        fn handle_elicitation_complete(&self, handler: Notify) {
            self.captured().elicitation_complete = Some(handler);
        }
        fn handle_unknown_ext_request(&self, handler: UnknownExtRequestHandler) {
            self.captured().unknown_ext_request = Some(handler);
        }
        fn handle_unknown_ext_notification(&self, handler: UnknownExtNotificationHandler) {
            self.captured().unknown_ext_notification = Some(handler);
        }
        fn handle_ext_request(&self, method: &str, handler: ExtRequest) {
            let mut captured = self.captured();
            captured.ext_requests.insert(method.to_owned(), handler);
            captured.ext_request_registrations += 1;
        }
        fn handle_ext_notification(&self, method: &str, handler: Notify) {
            let mut captured = self.captured();
            captured
                .ext_notifications
                .insert(method.to_owned(), handler);
            captured.ext_notification_registrations += 1;
        }
    }

    type Events = Arc<Mutex<Vec<String>>>;

    fn events() -> Events {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn push_event(entries: &Events, event: impl Into<String>) {
        entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event.into());
    }

    fn event_log(entries: &Events) -> Vec<String> {
        entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn clear_events(entries: &Events) {
        entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn simple_callbacks() -> AcpRoutedSessionCallbacks {
        AcpRoutedSessionCallbacks {
            on_incoming_request: None,
            on_outgoing_response: None,
            on_outgoing_response_failure: None,
            on_termination: callback(|_| {}),
        }
    }

    fn context(method: &str) -> AcpRequestContext {
        AcpRequestContext {
            request_id: "request-id".to_owned(),
            method: method.to_owned(),
        }
    }

    fn request_handler(
        handler: impl Fn(Value, AcpRequestContext) -> Result<Value, AcpError> + Send + Sync + 'static,
    ) -> RequestHandler {
        Arc::new(move |payload, context| Box::pin(ready(handler(payload, context))))
    }

    fn notify_handler(
        handler: impl Fn(Value) -> Result<(), AcpError> + Send + Sync + 'static,
    ) -> Notify {
        Arc::new(move |payload| Box::pin(ready(handler(payload))))
    }

    fn unknown_request_handler(
        handler: impl Fn(String, Value, AcpRequestContext) -> Result<Value, AcpError>
        + Send
        + Sync
        + 'static,
    ) -> UnknownExtRequestHandler {
        Arc::new(move |method, payload, context| Box::pin(ready(handler(method, payload, context))))
    }

    fn unknown_notify_handler(
        handler: impl Fn(String, Value) -> Result<(), AcpError> + Send + Sync + 'static,
    ) -> UnknownExtNotificationHandler {
        Arc::new(move |method, payload| Box::pin(ready(handler(method, payload))))
    }

    fn callback<Input: 'static>(run: impl Fn(Input) + Send + Sync + 'static) -> AcpCallback<Input> {
        Arc::new(move |input| {
            run(input);
            Box::pin(ready(()))
        })
    }

    fn incoming(request_id: String, method: String, payload: Value) -> AcpIncomingRequest {
        AcpIncomingRequest {
            request_id,
            method,
            payload,
        }
    }

    fn outgoing_failure(request_id: String, error: AcpError) -> AcpOutgoingResponseFailure {
        AcpOutgoingResponseFailure { request_id, error }
    }

    /// Handles requests only once the test adds a permit to `answer`.
    fn waiting_handler(started: &Arc<Semaphore>, answer: &Arc<Semaphore>) -> RequestHandler {
        let (started, answer) = (started.clone(), answer.clone());
        Arc::new(move |payload, _| {
            let (started, answer) = (started.clone(), answer.clone());
            Box::pin(async move {
                started.add_permits(1);
                answer.acquire().await.unwrap().forget();
                Ok(json!({ "answered": field(&payload, "sessionId") }))
            })
        })
    }

    fn logs(router: &AcpSessionRouter) -> Vec<DroppedLog> {
        lock_state(&router.state).logs.clone()
    }

    fn slot_handler(client: &RecordedClient, slot: RequestSlot) -> Option<RequestHandler> {
        client.captured().requests.get(slot).cloned()
    }

    #[test]
    fn request_slots_map_each_handler_slot_to_its_acp_method() {
        assert_eq!(request_slots.len(), 12);
        assert_eq!(
            request_slots,
            [
                ("handleRequestPermission", "session/request_permission"),
                ("handleElicitation", "session/elicitation"),
                ("handleMcpConnect", "mcp/connect"),
                ("handleMcpMessage", "mcp/message"),
                ("handleMcpDisconnect", "mcp/disconnect"),
                ("handleReadTextFile", "fs/read_text_file"),
                ("handleWriteTextFile", "fs/write_text_file"),
                ("handleCreateTerminal", "terminal/create"),
                ("handleTerminalOutput", "terminal/output"),
                ("handleTerminalWaitForExit", "terminal/wait_for_exit"),
                ("handleTerminalKill", "terminal/kill"),
                ("handleTerminalRelease", "terminal/release"),
            ]
        );
    }

    #[test]
    fn field_returns_only_string_properties_of_objects() {
        assert_eq!(
            field(&json!({ "sessionId": "s1" }), "sessionId"),
            Some("s1".to_owned())
        );
        assert_eq!(field(&json!({ "sessionId": 1 }), "sessionId"), None);
        assert_eq!(field(&json!({ "sessionId": null }), "sessionId"), None);
        assert_eq!(field(&json!(["sessionId"]), "sessionId"), None);
        assert_eq!(field(&json!(null), "sessionId"), None);
        assert_eq!(field(&json!("sessionId"), "sessionId"), None);
    }

    #[test]
    fn install_registers_every_connection_handler_on_the_acp_client() {
        let router = make_acp_session_router();
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let captured = client.captured();
        assert_eq!(captured.requests.len(), 12);
        for (slot, _) in request_slots {
            assert!(captured.requests.contains_key(slot));
        }
        assert!(captured.mcp_notification.is_some());
        assert!(captured.session_update.is_some());
        assert!(captured.elicitation_complete.is_some());
        assert!(captured.unknown_ext_request.is_some());
        assert!(captured.unknown_ext_notification.is_some());
    }

    #[tokio::test]
    async fn request_routes_by_session_id_to_the_claimed_sessions_handler() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let recorded_handler = recorded.clone();
        session.handlers.handle_request_permission(request_handler(
            move |payload, request_context| {
                push_event(
                    &recorded_handler,
                    format!(
                        "{}:{}:{}",
                        field(&payload, "sessionId").unwrap_or_default(),
                        request_context.request_id,
                        request_context.method
                    ),
                );
                Ok(json!({ "outcome": "selected" }))
            },
        ));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        let response = handler(
            json!({ "sessionId": "s1" }),
            context("session/request_permission"),
        )
        .await;
        assert_eq!(response, Ok(json!({ "outcome": "selected" })));
        assert_eq!(
            event_log(&recorded),
            vec!["s1:request-id:session/request_permission".to_owned()]
        );
    }

    #[tokio::test]
    async fn unrouted_request_falls_back_to_the_oldest_registered_session() {
        let router = make_acp_session_router();
        let first = router.register(simple_callbacks());
        let second = router.register(simple_callbacks());
        first
            .handlers
            .handle_request_permission(request_handler(|_, _| Ok(json!({ "from": "first" }))));
        second
            .handlers
            .handle_request_permission(request_handler(|_, _| Ok(json!({ "from": "second" }))));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        assert_eq!(
            handler(json!({}), context("session/request_permission")).await,
            Ok(json!({ "from": "first" }))
        );
        first.release();
        assert_eq!(
            handler(json!({}), context("session/request_permission")).await,
            Ok(json!({ "from": "second" }))
        );
        assert!(logs(&router).is_empty());
    }

    #[tokio::test]
    async fn request_with_an_unknown_session_id_is_dropped_without_the_oldest_fallback() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let recorded_handler = recorded.clone();
        session
            .handlers
            .handle_request_permission(request_handler(move |_, _| {
                push_event(&recorded_handler, "called");
                Ok(json!({}))
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        let error = handler(
            json!({ "sessionId": "missing" }),
            context("session/request_permission"),
        )
        .await;
        assert_eq!(
            error,
            Err(AcpError::invalid_params(
                "No ACP session handles session/request_permission."
            ))
        );
        assert!(event_log(&recorded).is_empty());
        assert_eq!(
            logs(&router),
            vec![DroppedLog {
                message: "ACP message for an unknown session was dropped.",
                method: "session/request_permission".to_owned(),
                key: "sessionId=missing".to_owned(),
            }]
        );
    }

    #[tokio::test]
    async fn unrouted_request_with_no_sessions_logs_the_none_key_and_fails() {
        let router = make_acp_session_router();
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        let error = handler(json!({}), context("session/request_permission")).await;
        assert_eq!(
            error,
            Err(AcpError::invalid_params(
                "No ACP session handles session/request_permission."
            ))
        );
        assert_eq!(logs(&router)[0].key, "none");
        assert_eq!(logs(&router)[0].method, "session/request_permission");
    }

    #[tokio::test]
    async fn request_for_a_slot_the_session_did_not_register_returns_method_not_found() {
        let router = make_acp_session_router();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleReadTextFile");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        assert_eq!(
            handler(json!({ "sessionId": "s1" }), context("fs/read_text_file")).await,
            Err(AcpError::method_not_found("fs/read_text_file"))
        );
    }
    #[tokio::test]
    async fn mcp_connect_maps_connection_id_and_mcp_disconnect_removes_it() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "mcpServers": [{ "serverId": "server-1" }] }));
        session.handlers.handle_mcp_connect(request_handler(|_, _| {
            Ok(json!({ "connectionId": "connection-1" }))
        }));
        let recorded_handler = recorded.clone();
        session
            .handlers
            .handle_mcp_message(request_handler(move |payload, _| {
                push_event(
                    &recorded_handler,
                    format!(
                        "message:{}",
                        field(&payload, "connectionId").unwrap_or_default()
                    ),
                );
                Ok(json!({}))
            }));
        session
            .handlers
            .handle_mcp_disconnect(request_handler(|_, _| Ok(json!({}))));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let connect = slot_handler(&client, "handleMcpConnect");
        let message = slot_handler(&client, "handleMcpMessage");
        let disconnect = slot_handler(&client, "handleMcpDisconnect");
        assert!(connect.is_some() && message.is_some() && disconnect.is_some());
        let (Some(connect), Some(message), Some(disconnect)) = (connect, message, disconnect)
        else {
            return;
        };
        assert_eq!(
            connect(json!({ "serverId": "server-1" }), context("mcp/connect")).await,
            Ok(json!({ "connectionId": "connection-1" }))
        );
        assert_eq!(
            message(
                json!({ "connectionId": "connection-1" }),
                context("mcp/message")
            )
            .await,
            Ok(json!({}))
        );
        assert_eq!(
            disconnect(
                json!({ "connectionId": "connection-1" }),
                context("mcp/disconnect")
            )
            .await,
            Ok(json!({}))
        );
        let error = message(
            json!({ "connectionId": "connection-1" }),
            context("mcp/message"),
        )
        .await;
        assert_eq!(
            error,
            Err(AcpError::invalid_params(
                "No ACP session handles mcp/message."
            ))
        );
        assert_eq!(
            event_log(&recorded),
            vec!["message:connection-1".to_owned()]
        );
        assert_eq!(logs(&router)[0].key, "connectionId=connection-1");
    }

    #[tokio::test]
    async fn handler_failure_propagates_and_does_not_map_the_mcp_connection() {
        let router = make_acp_session_router();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        session.handlers.handle_mcp_connect(request_handler(|_, _| {
            Err(AcpError::invalid_params("connect failed"))
        }));
        session
            .handlers
            .handle_mcp_message(request_handler(|_, _| Ok(json!({}))));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let connect = slot_handler(&client, "handleMcpConnect");
        let message = slot_handler(&client, "handleMcpMessage");
        assert!(connect.is_some() && message.is_some());
        let (Some(connect), Some(message)) = (connect, message) else {
            return;
        };
        assert_eq!(
            connect(json!({ "sessionId": "s1" }), context("mcp/connect")).await,
            Err(AcpError::invalid_params("connect failed"))
        );
        assert_eq!(
            message(
                json!({ "connectionId": "connection-1" }),
                context("mcp/message")
            )
            .await,
            Err(AcpError::invalid_params(
                "No ACP session handles mcp/message."
            ))
        );
        assert_eq!(logs(&router)[0].key, "connectionId=connection-1");
    }

    #[tokio::test]
    async fn session_updates_route_to_all_sessions_by_default_and_one_session_by_id() {
        let router = make_acp_session_router();
        let recorded = events();
        let first = router.register(simple_callbacks());
        let second = router.register(simple_callbacks());
        first.claim(&json!({ "sessionId": "s1" }));
        second.claim(&json!({ "sessionId": "s2" }));
        let first_recorded = recorded.clone();
        first
            .handlers
            .handle_session_update(notify_handler(move |payload| {
                push_event(
                    &first_recorded,
                    format!("first:{}", field(&payload, "sessionId").unwrap_or_default()),
                );
                Ok(())
            }));
        let second_recorded = recorded.clone();
        second
            .handlers
            .handle_session_update(notify_handler(move |payload| {
                push_event(
                    &second_recorded,
                    format!(
                        "second:{}",
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(())
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let update = client.captured().session_update.clone();
        assert!(update.is_some());
        let Some(update) = update else {
            return;
        };
        assert_eq!(update(json!({})).await, Ok(()));
        assert_eq!(
            event_log(&recorded),
            vec!["first:".to_owned(), "second:".to_owned()]
        );
        clear_events(&recorded);
        assert_eq!(update(json!({ "sessionId": "s2" })).await, Ok(()));
        assert_eq!(event_log(&recorded), vec!["second:s2".to_owned()]);
    }

    #[tokio::test]
    async fn unknown_session_notifications_target_only_unclaimed_sessions_and_log_when_none_remain()
    {
        let router = make_acp_session_router();
        let recorded = events();
        let claimed = router.register(simple_callbacks());
        let unclaimed = router.register(simple_callbacks());
        claimed.claim(&json!({ "sessionId": "s1" }));
        let claimed_recorded = recorded.clone();
        claimed
            .handlers
            .handle_session_update(notify_handler(move |_| {
                push_event(&claimed_recorded, "claimed");
                Ok(())
            }));
        let unclaimed_recorded = recorded.clone();
        unclaimed
            .handlers
            .handle_session_update(notify_handler(move |_| {
                push_event(&unclaimed_recorded, "unclaimed");
                Ok(())
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let update = client.captured().session_update.clone();
        assert!(update.is_some());
        let Some(update) = update else {
            return;
        };
        assert_eq!(update(json!({ "sessionId": "missing" })).await, Ok(()));
        assert_eq!(event_log(&recorded), vec!["unclaimed".to_owned()]);
        assert!(logs(&router).is_empty());
        unclaimed.claim(&json!({ "sessionId": "s2" }));
        assert_eq!(update(json!({ "sessionId": "missing" })).await, Ok(()));
        assert_eq!(event_log(&recorded), vec!["unclaimed".to_owned()]);
        assert_eq!(
            logs(&router),
            vec![DroppedLog {
                message: "ACP message for an unknown session was dropped.",
                method: "session/update".to_owned(),
                key: "sessionId=missing".to_owned(),
            }]
        );
    }

    #[tokio::test]
    async fn mcp_notifications_and_elicitation_completions_route_by_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let mcp_recorded = recorded.clone();
        session
            .handlers
            .handle_mcp_notification(notify_handler(move |payload| {
                push_event(
                    &mcp_recorded,
                    format!("mcp:{}", field(&payload, "sessionId").unwrap_or_default()),
                );
                Ok(())
            }));
        let first_recorded = recorded.clone();
        session
            .handlers
            .handle_elicitation_complete(notify_handler(move |_| {
                push_event(&first_recorded, "complete-1");
                Ok(())
            }));
        let second_recorded = recorded.clone();
        session
            .handlers
            .handle_elicitation_complete(notify_handler(move |_| {
                push_event(&second_recorded, "complete-2");
                Ok(())
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let mcp = client.captured().mcp_notification.clone();
        let complete = client.captured().elicitation_complete.clone();
        assert!(mcp.is_some() && complete.is_some());
        let (Some(mcp), Some(complete)) = (mcp, complete) else {
            return;
        };
        assert_eq!(mcp(json!({ "sessionId": "s1" })).await, Ok(()));
        assert_eq!(complete(json!({ "sessionId": "s1" })).await, Ok(()));
        assert_eq!(
            event_log(&recorded),
            vec![
                "mcp:s1".to_owned(),
                "complete-1".to_owned(),
                "complete-2".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn session_update_handler_error_propagates() {
        let router = make_acp_session_router();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        session.handlers.handle_session_update(notify_handler(|_| {
            Err(AcpError::invalid_params("notify failed"))
        }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let update = client.captured().session_update.clone();
        assert!(update.is_some());
        let Some(update) = update else {
            return;
        };
        assert_eq!(
            update(json!({ "sessionId": "s1" })).await,
            Err(AcpError::invalid_params("notify failed"))
        );
    }

    #[tokio::test]
    async fn ext_requests_register_once_decode_and_route_or_fall_back_to_unknown() {
        let router = make_acp_session_router();
        let recorded = events();
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let recorded_handler = recorded.clone();
        session.handlers.handle_ext_request(
            "x/ping",
            |value: &Value| {
                if value.get("decodeError").is_some() {
                    Err("bad-payload".to_owned())
                } else {
                    Ok(value.clone())
                }
            },
            request_handler(move |payload, _| {
                push_event(
                    &recorded_handler,
                    format!(
                        "session:{}",
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(json!({ "handled": true }))
            }),
        );
        assert_eq!(client.captured().ext_request_registrations, 1);
        let ext_handler = client.captured().ext_requests.get("x/ping").cloned();
        assert!(ext_handler.is_some());
        let Some(ext_handler) = ext_handler else {
            return;
        };
        assert_eq!(
            ext_handler(json!({ "sessionId": "s1" }), context("x/ping")).await,
            Ok(json!({ "handled": true }))
        );
        let decode_error = ext_handler(
            json!({ "sessionId": "s1", "decodeError": true }),
            context("x/ping"),
        )
        .await;
        assert_eq!(
            decode_error,
            Err(AcpError::invalid_extension_payload("x/ping", "bad-payload"))
        );
        let unknown_session = router.register(simple_callbacks());
        unknown_session.claim(&json!({ "sessionId": "s2" }));
        let unknown_recorded = recorded.clone();
        unknown_session
            .handlers
            .handle_unknown_ext_request(unknown_request_handler(move |method, payload, _| {
                push_event(
                    &unknown_recorded,
                    format!(
                        "unknown:{}:{}",
                        method,
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(json!({ "unknown": method }))
            }));
        assert_eq!(
            ext_handler(json!({ "sessionId": "s2" }), context("x/ping")).await,
            Ok(json!({ "unknown": "x/ping" }))
        );
        let plain_session = router.register(simple_callbacks());
        plain_session.claim(&json!({ "sessionId": "s3" }));
        assert_eq!(
            ext_handler(json!({ "sessionId": "s3" }), context("x/ping")).await,
            Err(AcpError::method_not_found("x/ping"))
        );
        let duplicate = router.register(simple_callbacks());
        duplicate.handlers.handle_ext_request(
            "x/ping",
            |value: &Value| Ok(value.clone()),
            request_handler(|_, _| Ok(json!({}))),
        );
        assert_eq!(client.captured().ext_request_registrations, 1);
        assert_eq!(
            event_log(&recorded),
            vec!["session:s1".to_owned(), "unknown:x/ping:s2".to_owned()]
        );
    }
    #[tokio::test]
    async fn ext_notifications_register_once_decode_and_route_or_fall_back_to_unknown() {
        let router = make_acp_session_router();
        let recorded = events();
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let recorded_handler = recorded.clone();
        session.handlers.handle_ext_notification(
            "x/note",
            |value: &Value| {
                if value.get("decodeError").is_some() {
                    Err("bad-note".to_owned())
                } else {
                    Ok(value.clone())
                }
            },
            notify_handler(move |payload| {
                push_event(
                    &recorded_handler,
                    format!("note:{}", field(&payload, "sessionId").unwrap_or_default()),
                );
                Ok(())
            }),
        );
        assert_eq!(client.captured().ext_notification_registrations, 1);
        let note_handler = client.captured().ext_notifications.get("x/note").cloned();
        assert!(note_handler.is_some());
        let Some(note_handler) = note_handler else {
            return;
        };
        assert_eq!(note_handler(json!({ "sessionId": "s1" })).await, Ok(()));
        assert_eq!(
            note_handler(json!({ "sessionId": "s1", "decodeError": true })).await,
            Err(AcpError::invalid_extension_payload("x/note", "bad-note"))
        );
        let unknown_session = router.register(simple_callbacks());
        unknown_session.claim(&json!({ "sessionId": "s2" }));
        let unknown_recorded = recorded.clone();
        unknown_session
            .handlers
            .handle_unknown_ext_notification(unknown_notify_handler(move |method, params| {
                push_event(
                    &unknown_recorded,
                    format!(
                        "unknown:{}:{}",
                        method,
                        field(&params, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(())
            }));
        assert_eq!(note_handler(json!({ "sessionId": "s2" })).await, Ok(()));
        assert_eq!(
            note_handler(json!({ "sessionId": "missing" })).await,
            Ok(())
        );
        let duplicate = router.register(simple_callbacks());
        duplicate.handlers.handle_ext_notification(
            "x/note",
            |value: &Value| Ok(value.clone()),
            notify_handler(|_| Ok(())),
        );
        assert_eq!(client.captured().ext_notification_registrations, 1);
        assert_eq!(
            event_log(&recorded),
            vec!["note:s1".to_owned(), "unknown:x/note:s2".to_owned()]
        );
        assert_eq!(logs(&router)[0].key, "sessionId=missing");
        assert_eq!(logs(&router)[0].method, "x/note");
    }

    #[tokio::test]
    async fn install_unknown_ext_handlers_route_or_fail_by_method_and_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let unknown_request_recorded = recorded.clone();
        session
            .handlers
            .handle_unknown_ext_request(unknown_request_handler(move |method, payload, _| {
                push_event(
                    &unknown_request_recorded,
                    format!(
                        "request:{}:{}",
                        method,
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(json!({ "unknown": method }))
            }));
        let unknown_note_recorded = recorded.clone();
        session
            .handlers
            .handle_unknown_ext_notification(unknown_notify_handler(move |method, payload| {
                push_event(
                    &unknown_note_recorded,
                    format!(
                        "note:{}:{}",
                        method,
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
                Ok(())
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let unknown_request = client.captured().unknown_ext_request.clone();
        let unknown_note = client.captured().unknown_ext_notification.clone();
        assert!(unknown_request.is_some() && unknown_note.is_some());
        let (Some(unknown_request), Some(unknown_note)) = (unknown_request, unknown_note) else {
            return;
        };
        assert_eq!(
            unknown_request(
                "x/raw".to_owned(),
                json!({ "sessionId": "s1" }),
                context("x/raw")
            )
            .await,
            Ok(json!({ "unknown": "x/raw" }))
        );
        assert_eq!(
            unknown_note("x/note".to_owned(), json!({ "sessionId": "s1" })).await,
            Ok(())
        );
        assert_eq!(
            unknown_request(
                "x/raw".to_owned(),
                json!({ "sessionId": "missing" }),
                context("x/raw")
            )
            .await,
            Err(AcpError::invalid_params("No ACP session handles x/raw."))
        );
        assert_eq!(
            unknown_note("x/note".to_owned(), json!({ "sessionId": "missing" })).await,
            Ok(())
        );
        let plain_session = router.register(simple_callbacks());
        plain_session.claim(&json!({ "sessionId": "s2" }));
        assert_eq!(
            unknown_request(
                "x/raw".to_owned(),
                json!({ "sessionId": "s2" }),
                context("x/raw")
            )
            .await,
            Err(AcpError::method_not_found("x/raw"))
        );
        assert_eq!(
            event_log(&recorded),
            vec!["request:x/raw:s1".to_owned(), "note:x/note:s1".to_owned()]
        );
        assert_eq!(logs(&router).len(), 2);
        assert_eq!(logs(&router)[0].key, "sessionId=missing");
        assert_eq!(logs(&router)[1].key, "sessionId=missing");
    }

    #[tokio::test]
    async fn connection_callbacks_forward_request_lifecycle_to_the_routing_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let incoming_recorded = recorded.clone();
        let response_recorded = recorded.clone();
        let failure_recorded = recorded.clone();
        let callbacks = AcpRoutedSessionCallbacks {
            on_incoming_request: Some(callback(move |request: AcpIncomingRequest| {
                let AcpIncomingRequest {
                    request_id,
                    method,
                    payload,
                } = request;
                push_event(
                    &incoming_recorded,
                    format!(
                        "incoming:{}:{}:{}",
                        request_id,
                        method,
                        field(&payload, "sessionId").unwrap_or_default()
                    ),
                );
            })),
            on_outgoing_response: Some(callback(move |request_id: String| {
                push_event(&response_recorded, format!("response:{request_id}"));
            })),
            on_outgoing_response_failure: Some(callback(
                move |failure: AcpOutgoingResponseFailure| {
                    let AcpOutgoingResponseFailure { request_id, error } = failure;
                    push_event(
                        &failure_recorded,
                        format!("failure:{request_id}:{}", error.error_message),
                    );
                },
            )),
            on_termination: callback(|_| {}),
        };
        let session = router.register(callbacks);
        session.claim(&json!({ "sessionId": "s1" }));
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(incoming(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        ))
        .await;
        assert!(
            lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned()).await;
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned()).await;
        (connection.on_incoming_request)(incoming(
            "request-2".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        ))
        .await;
        (connection.on_outgoing_response_failure)(outgoing_failure(
            "request-2".to_owned(),
            AcpError::invalid_params("boom"),
        ))
        .await;
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-2")
        );
        (connection.on_incoming_request)(incoming(
            "request-3".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "missing" }),
        ))
        .await;
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-3")
        );
        (connection.on_outgoing_response)("request-3".to_owned()).await;
        assert_eq!(
            event_log(&recorded),
            vec![
                "incoming:request-1:fs/read_text_file:s1".to_owned(),
                "response:request-1".to_owned(),
                "incoming:request-2:fs/read_text_file:s1".to_owned(),
                "failure:request-2:boom".to_owned(),
            ]
        );
        assert!(logs(&router).is_empty());
    }

    #[tokio::test]
    async fn connection_callbacks_use_the_oldest_session_for_unrouted_and_allow_absent_callbacks() {
        let router = make_acp_session_router();
        let _first = router.register(simple_callbacks());
        let _second = router.register(simple_callbacks());
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(incoming(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({}),
        ))
        .await;
        assert!(
            lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned()).await;
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response_failure)(outgoing_failure(
            "missing".to_owned(),
            AcpError::invalid_params("boom"),
        ))
        .await;
        assert!(logs(&router).is_empty());
    }

    #[tokio::test]
    async fn terminate_notifies_remaining_sessions_and_release_removes_every_index() {
        let router = make_acp_session_router();
        let recorded = events();
        let termination_recorded = recorded.clone();
        let terminated = router.register(AcpRoutedSessionCallbacks {
            on_incoming_request: None,
            on_outgoing_response: None,
            on_outgoing_response_failure: None,
            on_termination: callback(move |error: AcpError| {
                push_event(
                    &termination_recorded,
                    format!("terminated:{}", error.error_message),
                );
            }),
        });
        terminated.claim(&json!({
            "sessionId": "s1",
            "mcpServers": [{ "serverId": "server-1" }],
        }));
        terminated
            .handlers
            .handle_mcp_connect(request_handler(|_, _| {
                Ok(json!({ "connectionId": "connection-1" }))
            }));
        terminated
            .handlers
            .handle_mcp_message(request_handler(|_, _| Ok(json!({}))));
        let remaining_recorded = recorded.clone();
        let remaining = router.register(AcpRoutedSessionCallbacks {
            on_incoming_request: None,
            on_outgoing_response: None,
            on_outgoing_response_failure: None,
            on_termination: callback(move |error: AcpError| {
                push_event(
                    &remaining_recorded,
                    format!("remaining:{}", error.error_message),
                );
            }),
        });
        remaining.claim(&json!({ "sessionId": "s2" }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let connect = slot_handler(&client, "handleMcpConnect");
        let message = slot_handler(&client, "handleMcpMessage");
        assert!(connect.is_some() && message.is_some());
        let (Some(connect), Some(message)) = (connect, message) else {
            return;
        };
        assert_eq!(
            connect(json!({ "sessionId": "s1" }), context("mcp/connect")).await,
            Ok(json!({ "connectionId": "connection-1" }))
        );
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(incoming(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        ))
        .await;
        terminated.release();
        {
            let state = lock_state(&router.state);
            assert_eq!(state.entries.len(), 1);
            assert!(!state.by_session_id.contains_key("s1"));
            assert!(!state.by_server_id.contains_key("server-1"));
            assert!(!state.by_connection_id.contains_key("connection-1"));
            assert!(!state.by_request_id.contains_key("request-1"));
        }
        assert_eq!(
            message(
                json!({ "connectionId": "connection-1" }),
                context("mcp/message")
            )
            .await,
            Err(AcpError::invalid_params(
                "No ACP session handles mcp/message."
            ))
        );
        router
            .terminate(AcpError::invalid_params("terminated"))
            .await;
        assert_eq!(
            event_log(&recorded),
            vec!["remaining:terminated".to_owned()]
        );
    }

    #[test]
    fn claim_ignores_non_string_ids_non_array_servers_and_invalid_server_entries() {
        let router = make_acp_session_router();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": 42, "mcpServers": "not-an-array" }));
        assert!(lock_entry(&session.entry).session_ids.is_empty());
        session.claim(&json!({
            "sessionId": "s1",
            "mcpServers": [null, { "serverId": 1 }, { "serverId": "server-1" }],
        }));
        assert!(lock_entry(&session.entry).session_ids.contains("s1"));
        assert!(
            lock_state(&router.state)
                .by_server_id
                .contains_key("server-1")
        );
    }

    #[tokio::test]
    async fn a_waiting_permission_request_does_not_block_a_second_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let (started, answer) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let first = router.register(simple_callbacks());
        first.claim(&json!({ "sessionId": "s1" }));
        first
            .handlers
            .handle_request_permission(waiting_handler(&started, &answer));
        let second = router.register(simple_callbacks());
        second.claim(&json!({ "sessionId": "s2" }));
        second
            .handlers
            .handle_request_permission(request_handler(|_, _| Ok(json!({ "from": "second" }))));
        for session in [&first, &second] {
            let recorded = recorded.clone();
            session
                .handlers
                .handle_session_update(notify_handler(move |payload| {
                    push_event(
                        &recorded,
                        format!("{}:{}", payload["sessionId"], payload["n"]),
                    );
                    Ok(())
                }));
        }
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission").unwrap();
        let update = client.captured().session_update.clone().unwrap();
        let method = "session/request_permission";

        let waiting = tokio::spawn(handler(json!({ "sessionId": "s1" }), context(method)));
        started.acquire().await.unwrap().forget();
        assert_eq!(
            handler(json!({ "sessionId": "s2" }), context(method)).await,
            Ok(json!({ "from": "second" }))
        );
        for (session, n) in [("s2", 1), ("s1", 1), ("s2", 2), ("s1", 2)] {
            let sent = update(json!({ "sessionId": session, "n": n })).await;
            assert_eq!(sent, Ok(()));
        }
        assert_eq!(
            event_log(&recorded),
            [r#""s2":1"#, r#""s1":1"#, r#""s2":2"#, r#""s1":2"#]
        );
        assert!(!waiting.is_finished());
        answer.add_permits(1);
        assert_eq!(waiting.await.unwrap(), Ok(json!({ "answered": "s1" })));
    }

    #[tokio::test]
    async fn a_slow_update_handler_does_not_hold_the_other_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let (started, finish) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let slow = router.register(simple_callbacks());
        slow.claim(&json!({ "sessionId": "s1" }));
        let (slow_started, slow_finish) = (started.clone(), finish.clone());
        slow.handlers.handle_session_update(Arc::new(move |_| {
            let (started, finish) = (slow_started.clone(), slow_finish.clone());
            Box::pin(async move {
                started.add_permits(1);
                finish.acquire().await.unwrap().forget();
                Ok(())
            })
        }));
        let quick = router.register(simple_callbacks());
        quick.claim(&json!({ "sessionId": "s2" }));
        let quick_recorded = recorded.clone();
        quick
            .handlers
            .handle_session_update(notify_handler(move |_| {
                push_event(&quick_recorded, "s2");
                Ok(())
            }));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let update = client.captured().session_update.clone().unwrap();

        let waiting = tokio::spawn(update(json!({ "sessionId": "s1" })));
        started.acquire().await.unwrap().forget();
        assert_eq!(update(json!({ "sessionId": "s2" })).await, Ok(()));
        assert_eq!(event_log(&recorded), ["s2"]);
        assert!(!waiting.is_finished());
        finish.add_permits(1);
        assert_eq!(waiting.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn a_request_is_answered_when_its_session_is_released_meanwhile() {
        let router = make_acp_session_router();
        let (started, answer) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        session
            .handlers
            .handle_request_permission(waiting_handler(&started, &answer));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission").unwrap();
        let method = "session/request_permission";

        let waiting = tokio::spawn(handler(json!({ "sessionId": "s1" }), context(method)));
        started.acquire().await.unwrap().forget();
        session.release();
        assert_eq!(
            handler(json!({ "sessionId": "s1" }), context(method)).await,
            Err(AcpError::invalid_params(
                "No ACP session handles session/request_permission."
            ))
        );
        answer.add_permits(1);
        assert_eq!(waiting.await.unwrap(), Ok(json!({ "answered": "s1" })));
    }
}

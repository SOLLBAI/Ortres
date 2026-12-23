#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Ported from `packages/provider-acp/src/server/AcpSessionRouter.ts` lines 1-417.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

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
pub struct AcpError {
    /// The TypeScript `_tag`: `AcpRequestError` or `AcpTransportError`.
    pub error_tag: &'static str,
    /// Only an `AcpRequestError` has a code; elsewhere it is 0.
    pub code: i64,
    pub error_message: String,
    pub data: Option<Value>,
    pub method: Option<String>,
    pub operation: Option<String>,
    pub cause: Option<String>,
}

impl AcpError {
    pub fn tag(&self) -> &'static str {
        self.error_tag
    }

    /// `AcpTransportError`.
    pub fn transport(detail: &str, cause: impl Into<String>) -> Self {
        AcpError {
            error_tag: "AcpTransportError",
            code: 0,
            error_message: format!(
                "ACP transport operation failed: {}.",
                detail.strip_suffix('.').unwrap_or(detail)
            ),
            data: None,
            method: None,
            operation: None,
            cause: Some(cause.into()),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        AcpError {
            error_tag: "AcpRequestError",
            code: -32602,
            error_message: message.into(),
            data: None,
            method: None,
            operation: None,
            cause: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        AcpError {
            error_tag: "AcpRequestError",
            code: -32601,
            error_message: format!("Method not found: {method}"),
            data: None,
            method: None,
            operation: None,
            cause: None,
        }
    }

    pub fn invalid_extension_payload(method: &str, cause: impl Into<String>) -> Self {
        AcpError {
            error_tag: "AcpRequestError",
            code: -32602,
            error_message: format!("Invalid payload for ACP extension method '{method}'."),
            data: None,
            method: Some(method.to_owned()),
            operation: Some("decode-extension-request-payload".to_owned()),
            cause: Some(cause.into()),
        }
    }
}

impl fmt::Display for AcpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.error_message)
    }
}

impl std::error::Error for AcpError {}

pub type RequestHandler =
    Arc<dyn Fn(Value, AcpRequestContext) -> Result<Value, AcpError> + Send + Sync>;
pub type Notify = Arc<dyn Fn(Value) -> Result<(), AcpError> + Send + Sync>;
pub type ExtRequest =
    Arc<dyn Fn(Value, AcpRequestContext) -> Result<Value, AcpError> + Send + Sync>;

type UnknownExtRequestHandler =
    Arc<dyn Fn(String, Value, AcpRequestContext) -> Result<Value, AcpError> + Send + Sync>;
type UnknownExtNotificationHandler =
    Arc<dyn Fn(String, Value) -> Result<(), AcpError> + Send + Sync>;

#[derive(Clone)]
pub struct AcpRoutedSessionCallbacks {
    pub on_incoming_request: Option<Arc<dyn Fn(String, String, Value) + Send + Sync>>,
    pub on_outgoing_response: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_outgoing_response_failure: Option<Arc<dyn Fn(String, AcpError) + Send + Sync>>,
    pub on_termination: Arc<dyn Fn(AcpError) + Send + Sync>,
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

#[derive(Clone)]
pub struct AcpConnectionCallbacks {
    pub on_incoming_request: Arc<dyn Fn(String, String, Value) + Send + Sync>,
    pub on_outgoing_response: Arc<dyn Fn(String) + Send + Sync>,
    pub on_outgoing_response_failure: Arc<dyn Fn(String, AcpError) + Send + Sync>,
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
    logs: Vec<DroppedLog>,
}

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
    lock_state(state).logs.push(DroppedLog {
        message: "ACP message for an unknown session was dropped.",
        method: method.to_owned(),
        key: key.to_owned(),
    });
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

fn notify<F>(state: &SharedState, method: &str, payload: &Value, pick: F) -> Result<(), AcpError>
where
    F: Fn(&RoutedEntry) -> Vec<Notify>,
{
    let resolution = resolve(state, payload);
    let (targets, unknown_key) = match resolution {
        Resolution::Entry(entry) => (vec![entry], None),
        Resolution::Unrouted => (lock_state(state).entries.clone(), None),
        Resolution::Unknown { key } => {
            let entries = lock_state(state).entries.clone();
            let targets = entries
                .into_iter()
                .filter(|entry| lock_entry(entry).session_ids.is_empty())
                .collect::<Vec<_>>();
            (targets, Some(key))
        }
    };
    if let Some(key) = unknown_key
        && targets.is_empty()
    {
        log_dropped(state, method, &key);
        return Ok(());
    }
    for entry in targets {
        let handlers = {
            let entry_guard = lock_entry(&entry);
            pick(&entry_guard)
        };
        for handler in handlers {
            handler(payload.clone())?;
        }
    }
    Ok(())
}

fn dispatch_request(state: SharedState, slot: RequestSlot, method: &'static str) -> RequestHandler {
    Arc::new(move |payload, context| {
        let entry = request_entry(&state, method, &payload)?;
        let handler = {
            let entry_guard = lock_entry(&entry);
            entry_guard.requests.get(slot).cloned()
        };
        let Some(handler) = handler else {
            return Err(AcpError::method_not_found(method));
        };
        let response = handler(payload.clone(), context)?;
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
}

fn register_ext_request(state: &SharedState, method: &str) {
    let client = lock_state(state).client.clone();
    let Some(client) = client else {
        return;
    };
    let state_for_handler = state.clone();
    let method_for_handler = method.to_owned();
    let handler: ExtRequest = Arc::new(move |payload, context| {
        let entry = request_entry(&state_for_handler, &method_for_handler, &payload)?;
        let (session_handler, unknown_handler) = {
            let entry_guard = lock_entry(&entry);
            (
                entry_guard.ext_requests.get(&method_for_handler).cloned(),
                entry_guard.unknown_ext_request.clone(),
            )
        };
        if let Some(handler) = session_handler {
            return handler(payload, context);
        }
        if let Some(unknown_handler) = unknown_handler {
            return unknown_handler(method_for_handler.clone(), payload, context);
        }
        Err(AcpError::method_not_found(&method_for_handler))
    });
    client.handle_ext_request(method, handler);
}

fn register_ext_notification(state: &SharedState, method: &str) {
    let client = lock_state(state).client.clone();
    let Some(client) = client else {
        return;
    };
    let state_for_handler = state.clone();
    let method_for_handler = method.to_owned();
    let handler: Notify = Arc::new(move |payload| {
        let method_for_pick = method_for_handler.clone();
        notify(
            &state_for_handler,
            &method_for_handler,
            &payload,
            move |entry| {
                if let Some(handler) = entry.ext_notifications.get(&method_for_pick) {
                    return vec![handler.clone()];
                }
                match &entry.unknown_ext_notification {
                    Some(unknown) => {
                        let unknown = unknown.clone();
                        let method = method_for_pick.clone();
                        let handler: Notify =
                            Arc::new(move |params| unknown(method.clone(), params));
                        vec![handler]
                    }
                    None => Vec::new(),
                }
            },
        )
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
        let decode = Arc::new(decode);
        let wrapped: ExtRequest = Arc::new(move |params, context| {
            let decoded = decode(&params)
                .map_err(|cause| AcpError::invalid_extension_payload(&method_for_error, cause))?;
            handler(decoded, context)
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
        let decode = Arc::new(decode);
        let wrapped: Notify = Arc::new(move |params| {
            let decoded = decode(&params)
                .map_err(|cause| AcpError::invalid_extension_payload(&method_for_error, cause))?;
            handler(decoded)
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

fn request_callback_entry(state: &SharedState, request_id: &str, remove: bool) -> Option<EntryRef> {
    let mut state_guard = lock_state(state);
    let entry = state_guard.by_request_id.get(request_id).cloned();
    if remove {
        state_guard.by_request_id.remove(request_id);
    }
    entry
}

fn on_incoming_request(state: &SharedState, request_id: String, method: String, payload: Value) {
    let entry = match resolve(state, &payload) {
        Resolution::Entry(entry) => Some(entry),
        Resolution::Unrouted => lock_state(state).entries.first().cloned(),
        Resolution::Unknown { .. } => None,
    };
    let Some(entry) = entry else {
        return;
    };
    lock_state(state)
        .by_request_id
        .insert(request_id.clone(), entry.clone());
    let callback = lock_entry(&entry).callbacks.on_incoming_request.clone();
    if let Some(callback) = callback {
        callback(request_id, method, payload);
    }
}

fn on_outgoing_response(state: &SharedState, request_id: String) {
    if let Some(entry) = request_callback_entry(state, &request_id, true) {
        let callback = lock_entry(&entry).callbacks.on_outgoing_response.clone();
        if let Some(callback) = callback {
            callback(request_id);
        }
    }
}

fn on_outgoing_response_failure(state: &SharedState, request_id: String, error: AcpError) {
    if let Some(entry) = request_callback_entry(state, &request_id, true) {
        let callback = lock_entry(&entry)
            .callbacks
            .on_outgoing_response_failure
            .clone();
        if let Some(callback) = callback {
            callback(request_id, error);
        }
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
            on_incoming_request: Arc::new(move |request_id, method, payload| {
                on_incoming_request(&incoming_state, request_id, method, payload);
            }),
            on_outgoing_response: Arc::new(move |request_id| {
                on_outgoing_response(&outgoing_state, request_id);
            }),
            on_outgoing_response_failure: Arc::new(move |request_id, error| {
                on_outgoing_response_failure(&failure_state, request_id, error);
            }),
        }
    }

    pub fn terminate(&self, error: AcpError) {
        let entries = lock_state(&self.state).entries.clone();
        for entry in entries {
            let callback = lock_entry(&entry).callbacks.on_termination.clone();
            callback(error.clone());
        }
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
        let mcp_notification_state = self.state.clone();
        acp.handle_mcp_notification(Arc::new(move |payload| {
            notify(&mcp_notification_state, "mcp/message", &payload, |entry| {
                entry.mcp_notification.iter().cloned().collect()
            })
        }));
        let session_update_state = self.state.clone();
        acp.handle_session_update(Arc::new(move |payload| {
            notify(&session_update_state, "session/update", &payload, |entry| {
                entry.session_updates.clone()
            })
        }));
        let elicitation_state = self.state.clone();
        acp.handle_elicitation_complete(Arc::new(move |payload| {
            notify(
                &elicitation_state,
                "session/elicitation/complete",
                &payload,
                |entry| entry.elicitation_completions.clone(),
            )
        }));
        let unknown_request_state = self.state.clone();
        acp.handle_unknown_ext_request(Arc::new(move |method, payload, context| {
            let entry = request_entry(&unknown_request_state, &method, &payload)?;
            let unknown_handler = lock_entry(&entry).unknown_ext_request.clone();
            if let Some(unknown_handler) = unknown_handler {
                unknown_handler(method, payload, context)
            } else {
                Err(AcpError::method_not_found(&method))
            }
        }));
        let unknown_notification_state = self.state.clone();
        acp.handle_unknown_ext_notification(Arc::new(move |method, payload| {
            let method_for_pick = method.clone();
            notify(
                &unknown_notification_state,
                &method,
                &payload,
                move |entry| match &entry.unknown_ext_notification {
                    Some(unknown) => {
                        let unknown = unknown.clone();
                        let method = method_for_pick.clone();
                        let handler: Notify =
                            Arc::new(move |params| unknown(method.clone(), params));
                        vec![handler]
                    }
                    None => Vec::new(),
                },
            )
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
            logs: Vec::new(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            on_termination: Arc::new(|_| {}),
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
        Arc::new(handler)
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

    #[test]
    fn request_routes_by_session_id_to_the_claimed_sessions_handler() {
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
        );
        assert_eq!(response, Ok(json!({ "outcome": "selected" })));
        assert_eq!(
            event_log(&recorded),
            vec!["s1:request-id:session/request_permission".to_owned()]
        );
    }

    #[test]
    fn unrouted_request_falls_back_to_the_oldest_registered_session() {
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
            handler(json!({}), context("session/request_permission")),
            Ok(json!({ "from": "first" }))
        );
        first.release();
        assert_eq!(
            handler(json!({}), context("session/request_permission")),
            Ok(json!({ "from": "second" }))
        );
        assert!(logs(&router).is_empty());
    }

    #[test]
    fn request_with_an_unknown_session_id_is_dropped_without_the_oldest_fallback() {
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
        );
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

    #[test]
    fn unrouted_request_with_no_sessions_logs_the_none_key_and_fails() {
        let router = make_acp_session_router();
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let handler = slot_handler(&client, "handleRequestPermission");
        assert!(handler.is_some());
        let Some(handler) = handler else {
            return;
        };
        let error = handler(json!({}), context("session/request_permission"));
        assert_eq!(
            error,
            Err(AcpError::invalid_params(
                "No ACP session handles session/request_permission."
            ))
        );
        assert_eq!(logs(&router)[0].key, "none");
        assert_eq!(logs(&router)[0].method, "session/request_permission");
    }

    #[test]
    fn request_for_a_slot_the_session_did_not_register_returns_method_not_found() {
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
            handler(json!({ "sessionId": "s1" }), context("fs/read_text_file")),
            Err(AcpError::method_not_found("fs/read_text_file"))
        );
    }
    #[test]
    fn mcp_connect_maps_connection_id_and_mcp_disconnect_removes_it() {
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
            connect(json!({ "serverId": "server-1" }), context("mcp/connect")),
            Ok(json!({ "connectionId": "connection-1" }))
        );
        assert_eq!(
            message(
                json!({ "connectionId": "connection-1" }),
                context("mcp/message")
            ),
            Ok(json!({}))
        );
        assert_eq!(
            disconnect(
                json!({ "connectionId": "connection-1" }),
                context("mcp/disconnect")
            ),
            Ok(json!({}))
        );
        let error = message(
            json!({ "connectionId": "connection-1" }),
            context("mcp/message"),
        );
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

    #[test]
    fn handler_failure_propagates_and_does_not_map_the_mcp_connection() {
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
            connect(json!({ "sessionId": "s1" }), context("mcp/connect")),
            Err(AcpError::invalid_params("connect failed"))
        );
        assert_eq!(
            message(
                json!({ "connectionId": "connection-1" }),
                context("mcp/message")
            ),
            Err(AcpError::invalid_params(
                "No ACP session handles mcp/message."
            ))
        );
        assert_eq!(logs(&router)[0].key, "connectionId=connection-1");
    }

    #[test]
    fn session_updates_route_to_all_sessions_by_default_and_one_session_by_id() {
        let router = make_acp_session_router();
        let recorded = events();
        let first = router.register(simple_callbacks());
        let second = router.register(simple_callbacks());
        first.claim(&json!({ "sessionId": "s1" }));
        second.claim(&json!({ "sessionId": "s2" }));
        let first_recorded = recorded.clone();
        first
            .handlers
            .handle_session_update(Arc::new(move |payload| {
                push_event(
                    &first_recorded,
                    format!("first:{}", field(&payload, "sessionId").unwrap_or_default()),
                );
                Ok(())
            }));
        let second_recorded = recorded.clone();
        second
            .handlers
            .handle_session_update(Arc::new(move |payload| {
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
        assert_eq!(update(json!({})), Ok(()));
        assert_eq!(
            event_log(&recorded),
            vec!["first:".to_owned(), "second:".to_owned()]
        );
        clear_events(&recorded);
        assert_eq!(update(json!({ "sessionId": "s2" })), Ok(()));
        assert_eq!(event_log(&recorded), vec!["second:s2".to_owned()]);
    }

    #[test]
    fn unknown_session_notifications_target_only_unclaimed_sessions_and_log_when_none_remain() {
        let router = make_acp_session_router();
        let recorded = events();
        let claimed = router.register(simple_callbacks());
        let unclaimed = router.register(simple_callbacks());
        claimed.claim(&json!({ "sessionId": "s1" }));
        let claimed_recorded = recorded.clone();
        claimed.handlers.handle_session_update(Arc::new(move |_| {
            push_event(&claimed_recorded, "claimed");
            Ok(())
        }));
        let unclaimed_recorded = recorded.clone();
        unclaimed.handlers.handle_session_update(Arc::new(move |_| {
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
        assert_eq!(update(json!({ "sessionId": "missing" })), Ok(()));
        assert_eq!(event_log(&recorded), vec!["unclaimed".to_owned()]);
        assert!(logs(&router).is_empty());
        unclaimed.claim(&json!({ "sessionId": "s2" }));
        assert_eq!(update(json!({ "sessionId": "missing" })), Ok(()));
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

    #[test]
    fn mcp_notifications_and_elicitation_completions_route_by_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let mcp_recorded = recorded.clone();
        session
            .handlers
            .handle_mcp_notification(Arc::new(move |payload| {
                push_event(
                    &mcp_recorded,
                    format!("mcp:{}", field(&payload, "sessionId").unwrap_or_default()),
                );
                Ok(())
            }));
        let first_recorded = recorded.clone();
        session
            .handlers
            .handle_elicitation_complete(Arc::new(move |_| {
                push_event(&first_recorded, "complete-1");
                Ok(())
            }));
        let second_recorded = recorded.clone();
        session
            .handlers
            .handle_elicitation_complete(Arc::new(move |_| {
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
        assert_eq!(mcp(json!({ "sessionId": "s1" })), Ok(()));
        assert_eq!(complete(json!({ "sessionId": "s1" })), Ok(()));
        assert_eq!(
            event_log(&recorded),
            vec![
                "mcp:s1".to_owned(),
                "complete-1".to_owned(),
                "complete-2".to_owned()
            ]
        );
    }

    #[test]
    fn session_update_handler_error_propagates() {
        let router = make_acp_session_router();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        session
            .handlers
            .handle_session_update(Arc::new(|_| Err(AcpError::invalid_params("notify failed"))));
        let client = Arc::new(RecordedClient::default());
        router.install(client.clone());
        let update = client.captured().session_update.clone();
        assert!(update.is_some());
        let Some(update) = update else {
            return;
        };
        assert_eq!(
            update(json!({ "sessionId": "s1" })),
            Err(AcpError::invalid_params("notify failed"))
        );
    }

    #[test]
    fn ext_requests_register_once_decode_and_route_or_fall_back_to_unknown() {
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
            Arc::new(move |payload, _| {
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
            ext_handler(json!({ "sessionId": "s1" }), context("x/ping")),
            Ok(json!({ "handled": true }))
        );
        let decode_error = ext_handler(
            json!({ "sessionId": "s1", "decodeError": true }),
            context("x/ping"),
        );
        assert_eq!(
            decode_error,
            Err(AcpError::invalid_extension_payload("x/ping", "bad-payload"))
        );
        let unknown_session = router.register(simple_callbacks());
        unknown_session.claim(&json!({ "sessionId": "s2" }));
        let unknown_recorded = recorded.clone();
        unknown_session
            .handlers
            .handle_unknown_ext_request(Arc::new(move |method, payload, _| {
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
            ext_handler(json!({ "sessionId": "s2" }), context("x/ping")),
            Ok(json!({ "unknown": "x/ping" }))
        );
        let plain_session = router.register(simple_callbacks());
        plain_session.claim(&json!({ "sessionId": "s3" }));
        assert_eq!(
            ext_handler(json!({ "sessionId": "s3" }), context("x/ping")),
            Err(AcpError::method_not_found("x/ping"))
        );
        let duplicate = router.register(simple_callbacks());
        duplicate.handlers.handle_ext_request(
            "x/ping",
            |value: &Value| Ok(value.clone()),
            Arc::new(|_, _| Ok(json!({}))),
        );
        assert_eq!(client.captured().ext_request_registrations, 1);
        assert_eq!(
            event_log(&recorded),
            vec!["session:s1".to_owned(), "unknown:x/ping:s2".to_owned()]
        );
    }
    #[test]
    fn ext_notifications_register_once_decode_and_route_or_fall_back_to_unknown() {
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
            Arc::new(move |payload| {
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
        assert_eq!(note_handler(json!({ "sessionId": "s1" })), Ok(()));
        assert_eq!(
            note_handler(json!({ "sessionId": "s1", "decodeError": true })),
            Err(AcpError::invalid_extension_payload("x/note", "bad-note"))
        );
        let unknown_session = router.register(simple_callbacks());
        unknown_session.claim(&json!({ "sessionId": "s2" }));
        let unknown_recorded = recorded.clone();
        unknown_session
            .handlers
            .handle_unknown_ext_notification(Arc::new(move |method, params| {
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
        assert_eq!(note_handler(json!({ "sessionId": "s2" })), Ok(()));
        assert_eq!(note_handler(json!({ "sessionId": "missing" })), Ok(()));
        let duplicate = router.register(simple_callbacks());
        duplicate.handlers.handle_ext_notification(
            "x/note",
            |value: &Value| Ok(value.clone()),
            Arc::new(|_| Ok(())),
        );
        assert_eq!(client.captured().ext_notification_registrations, 1);
        assert_eq!(
            event_log(&recorded),
            vec!["note:s1".to_owned(), "unknown:x/note:s2".to_owned()]
        );
        assert_eq!(logs(&router)[0].key, "sessionId=missing");
        assert_eq!(logs(&router)[0].method, "x/note");
    }

    #[test]
    fn install_unknown_ext_handlers_route_or_fail_by_method_and_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let session = router.register(simple_callbacks());
        session.claim(&json!({ "sessionId": "s1" }));
        let unknown_request_recorded = recorded.clone();
        session
            .handlers
            .handle_unknown_ext_request(Arc::new(move |method, payload, _| {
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
            .handle_unknown_ext_notification(Arc::new(move |method, payload| {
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
            ),
            Ok(json!({ "unknown": "x/raw" }))
        );
        assert_eq!(
            unknown_note("x/note".to_owned(), json!({ "sessionId": "s1" })),
            Ok(())
        );
        assert_eq!(
            unknown_request(
                "x/raw".to_owned(),
                json!({ "sessionId": "missing" }),
                context("x/raw")
            ),
            Err(AcpError::invalid_params("No ACP session handles x/raw."))
        );
        assert_eq!(
            unknown_note("x/note".to_owned(), json!({ "sessionId": "missing" })),
            Ok(())
        );
        let plain_session = router.register(simple_callbacks());
        plain_session.claim(&json!({ "sessionId": "s2" }));
        assert_eq!(
            unknown_request(
                "x/raw".to_owned(),
                json!({ "sessionId": "s2" }),
                context("x/raw")
            ),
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

    #[test]
    fn connection_callbacks_forward_request_lifecycle_to_the_routing_session() {
        let router = make_acp_session_router();
        let recorded = events();
        let incoming_recorded = recorded.clone();
        let response_recorded = recorded.clone();
        let failure_recorded = recorded.clone();
        let callbacks = AcpRoutedSessionCallbacks {
            on_incoming_request: Some(Arc::new(move |request_id, method, payload| {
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
            on_outgoing_response: Some(Arc::new(move |request_id| {
                push_event(&response_recorded, format!("response:{request_id}"));
            })),
            on_outgoing_response_failure: Some(Arc::new(move |request_id, error| {
                push_event(
                    &failure_recorded,
                    format!("failure:{request_id}:{}", error.error_message),
                );
            })),
            on_termination: Arc::new(|_| {}),
        };
        let session = router.register(callbacks);
        session.claim(&json!({ "sessionId": "s1" }));
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        );
        assert!(
            lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned());
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned());
        (connection.on_incoming_request)(
            "request-2".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        );
        (connection.on_outgoing_response_failure)(
            "request-2".to_owned(),
            AcpError::invalid_params("boom"),
        );
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-2")
        );
        (connection.on_incoming_request)(
            "request-3".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "missing" }),
        );
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-3")
        );
        (connection.on_outgoing_response)("request-3".to_owned());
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

    #[test]
    fn connection_callbacks_use_the_oldest_session_for_unrouted_and_allow_absent_callbacks() {
        let router = make_acp_session_router();
        let _first = router.register(simple_callbacks());
        let _second = router.register(simple_callbacks());
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({}),
        );
        assert!(
            lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response)("request-1".to_owned());
        assert!(
            !lock_state(&router.state)
                .by_request_id
                .contains_key("request-1")
        );
        (connection.on_outgoing_response_failure)(
            "missing".to_owned(),
            AcpError::invalid_params("boom"),
        );
        assert!(logs(&router).is_empty());
    }

    #[test]
    fn terminate_notifies_remaining_sessions_and_release_removes_every_index() {
        let router = make_acp_session_router();
        let recorded = events();
        let termination_recorded = recorded.clone();
        let terminated = router.register(AcpRoutedSessionCallbacks {
            on_incoming_request: None,
            on_outgoing_response: None,
            on_outgoing_response_failure: None,
            on_termination: Arc::new(move |error| {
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
            on_termination: Arc::new(move |error| {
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
            connect(json!({ "sessionId": "s1" }), context("mcp/connect")),
            Ok(json!({ "connectionId": "connection-1" }))
        );
        let connection = router.connection_callbacks();
        (connection.on_incoming_request)(
            "request-1".to_owned(),
            "fs/read_text_file".to_owned(),
            json!({ "sessionId": "s1" }),
        );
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
            ),
            Err(AcpError::invalid_params(
                "No ACP session handles mcp/message."
            ))
        );
        router.terminate(AcpError::invalid_params("terminated"));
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
}

//! The Claude Agent SDK query protocol over the supervised CLI (P66 `claude_process`): the part
//! of `ClaudeAdapterV2` that `@anthropic-ai/claude-agent-sdk` `query()` does for the TS adapter.
//!
//! The CLI runs with `--input-format stream-json --output-format stream-json`. Each line is one
//! JSON frame:
//!
//! - outgoing: SDK user messages (`prompt.offer` in the replay fixtures), and `control_request`
//!   frames (`initialize`, `interrupt`, …) the CLI answers with a `control_response`;
//! - incoming: SDK messages (`system`, `assistant`, `stream_event`, `result`, …), the CLI's own
//!   `control_request` frames (`can_use_tool`, `elicitation`, `mcp_message`, `hook_callback`, …)
//!   which the client answers with a `control_response`, `control_cancel_request`, and
//!   `keep_alive` / `transcript_mirror` frames the SDK consumes itself.
//!
//! [`ClaudeControlChannel`] is the frame state machine (no I/O). [`ClaudeSession`] drives it over
//! a [`ClaudeTransport`] ([`ClaudeProcess`] in production) and turns the CLI's exit into the
//! errors the TS adapter raises (`ClaudeCodeRootRefusalError`, `ClaudeConversationNotFoundError`,
//! `ClaudeCodeStartupExitError`, the SDK's process exit and error-result errors).

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::process::ExitStatus;

use serde_json::{Map, Value, json};

use crate::claude_process::{ClaudeProcess, ClaudeProcessError};
use crate::provider_failure::provider_process_exit_guidance;

/// Claude Code's refusal of bypassPermissions as root, which it explains only on stderr.
pub const CLAUDE_ROOT_REFUSAL: &str =
    "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons";
/// Claude Code's answer to a `--resume` whose session store is gone, as a result error and on
/// stderr.
pub const CLAUDE_CONVERSATION_NOT_FOUND: &str = "No conversation found with session ID:";

/// Control requests that belong to the machine serving the session's tools; the SDK leaves them
/// unanswered.
const UNANSWERED_REMOTE_SUBTYPES: [&str; 4] = [
    "remote_tool_call",
    "remote_plumbing_call",
    "remote_tools_probe",
    "remote_tools_reannounce",
];

#[derive(Debug, thiserror::Error)]
pub enum ClaudeSessionError {
    #[error(transparent)]
    Process(#[from] ClaudeProcessError),
    #[error("failed to encode a Claude control frame: {0}")]
    Encode(String),
    /// TS `ClaudeCodeRootRefusalError`.
    #[error(
        "Claude Code exited before it started: --dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons"
    )]
    RootRefusal,
    /// TS `ClaudeConversationNotFoundError`.
    #[error(
        "Claude Code could not find this conversation to resume. Send the message again to continue in a new Claude session with this thread's history."
    )]
    ConversationNotFound,
    /// TS `ClaudeCodeStartupExitError`: the CLI exited before its first message.
    #[error("{status} before it started. {guidance}")]
    StartupExit { status: String, guidance: String },
    /// The SDK's exit error after the CLI answered: `message` carries the stderr tail.
    #[error("{message}")]
    ProcessExit {
        message: String,
        /// The SDK's clean status (`Claude Code process exited with code 1`).
        status: String,
        /// `process_exited_nonzero` or `process_killed_by_signal`.
        code: &'static str,
    },
    /// The SDK replaces an exit error with the last error result's text.
    #[error("Claude Code returned an error result: {text}")]
    ErrorResult {
        text: String,
        startup_failure_reason: Option<String>,
    },
    /// The CLI answered a control request with an error.
    #[error("{0}")]
    ControlRequest(String),
    /// The CLI closed stdout before answering `initialize`.
    #[error("Claude Code closed its output before it answered {0}")]
    NoControlResponse(String),
}

impl ClaudeSessionError {
    /// TS `claudeProcessExitFailure`: the turn failure for a CLI that exited.
    pub fn process_exit_failure(&self) -> Option<(String, &'static str)> {
        match self {
            Self::ProcessExit { status, code, .. } => Some((format!("{status}."), code)),
            _ => None,
        }
    }
}

/// How the CLI exited, with what it wrote on stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeExitReport {
    /// `None` when a signal ended it.
    pub code: Option<i32>,
    /// Signal name (`SIGKILL`) when a signal ended it.
    pub signal: Option<String>,
    /// [`ClaudeProcess::stderr_tail`]: empty once the CLI answered.
    pub stderr_tail: String,
}

impl ClaudeExitReport {
    pub fn from_status(status: Option<ExitStatus>, stderr_tail: String) -> Self {
        let code = status.and_then(|status| status.code());
        Self {
            code,
            signal: status.and_then(exit_signal_name),
            stderr_tail,
        }
    }

    /// The SDK's `getProcessExitError`: `None` for a clean exit.
    fn sdk_exit_error(&self) -> Option<ClaudeSessionError> {
        let stderr = self.stderr_tail.trim();
        let tail = if stderr.is_empty() {
            String::new()
        } else {
            format!(". stderr: {stderr}")
        };
        match (self.code, &self.signal) {
            (Some(0), _) => None,
            (Some(code), _) => Some(ClaudeSessionError::ProcessExit {
                message: format!("Claude Code process exited with code {code}{tail}"),
                status: format!("Claude Code process exited with code {code}"),
                code: "process_exited_nonzero",
            }),
            (None, Some(signal)) => {
                let clean = if is_signal_name(signal) {
                    signal.as_str()
                } else {
                    "unknown"
                };
                Some(ClaudeSessionError::ProcessExit {
                    message: format!("Claude Code process terminated by signal {signal}{tail}"),
                    status: format!("Claude Code process terminated by signal {clean}"),
                    code: "process_killed_by_signal",
                })
            }
            (None, None) => None,
        }
    }
}

/// `/^SIG[A-Z0-9]{1,8}$/`.
fn is_signal_name(name: &str) -> bool {
    name.strip_prefix("SIG").is_some_and(|rest| {
        (1..=8).contains(&rest.len())
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    })
}

#[cfg(unix)]
pub(crate) fn exit_signal_name(status: ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    // The numbers POSIX fixes and Linux and macOS share; Node names others too, so they read as
    // `SIG<n>` here and `unknown` in the clean status.
    let number = status.signal()?;
    let name = match number {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return Some(format!("SIG{number}")),
    };
    Some(name.to_owned())
}

#[cfg(not(unix))]
pub(crate) fn exit_signal_name(_status: ExitStatus) -> Option<String> {
    None
}

// ---------------------------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------------------------

/// The CLI asks whether a tool may run (`control_request` `can_use_tool`), read as the SDK hands
/// it to `canUseTool`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeToolPermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub tool_use_id: Option<String>,
    /// `permission_suggestions`.
    pub suggestions: Option<Vec<Value>>,
    pub blocked_path: Option<String>,
    pub decision_reason: Option<String>,
    pub title: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub matched_ask_rule: Option<Value>,
    pub suppress_always_allow_rule: Option<bool>,
    pub agent_id: Option<String>,
    /// The whole `request` object, for fields not read above.
    pub request: Value,
}

/// The SDK callbacks the client installed besides `canUseTool`. A request for one it did not
/// install is answered the way the SDK answers it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeCallbacks {
    /// `onElicitation`.
    pub elicitation: bool,
    /// `onUserDialog`.
    pub user_dialog: bool,
    /// `hooks`.
    pub hooks: bool,
}

/// Which callback a [`ClaudeCallbackRequest`] calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeCallback {
    Elicitation,
    UserDialog,
    Hook,
}

/// The CLI calls an installed callback; what the callback returns goes back with
/// [`ClaudeSession::answer_callback`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCallbackRequest {
    pub request_id: String,
    pub callback: ClaudeCallback,
    /// The whole `request` object.
    pub request: Value,
}

/// What a line from the CLI means for the adapter.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeInbound {
    /// An SDK message for the adapter (`system`, `assistant`, `stream_event`, `result`, …).
    Message(Value),
    /// A `can_use_tool` request; answer it with [`ClaudeSession::answer_permission`].
    ToolPermission(Box<ClaudeToolPermissionRequest>),
    /// A call of another installed callback.
    Callback(Box<ClaudeCallbackRequest>),
    /// The CLI withdrew a request it had sent (`control_cancel_request`).
    RequestCancelled { request_id: String },
    /// The CLI answered a control request the client sent.
    ControlResponse {
        request_id: String,
        subtype: String,
        result: Result<Value, String>,
    },
}

/// The outcome of one line: what to hand the adapter and what to write back to the CLI.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClaudeLineOutcome {
    pub inbound: Option<ClaudeInbound>,
    pub replies: Vec<String>,
}

fn encode(value: &Value) -> Result<String, ClaudeSessionError> {
    serde_json::to_string(value).map_err(|error| ClaudeSessionError::Encode(error.to_string()))
}

fn str_field(object: &Value, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The SDK's request ids: 13 random base-36-like characters.
fn new_request_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    id.chars().take(13).collect()
}

/// The frame state machine: request ids, pending control requests, requests in flight.
#[derive(Debug, Default)]
pub struct ClaudeControlChannel {
    /// Control requests the client sent, by id, with their subtype.
    pending: HashMap<String, String>,
    /// CLI requests the client has not answered yet.
    in_flight: HashSet<String>,
    callbacks: ClaudeCallbacks,
}

impl ClaudeControlChannel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn install_callbacks(&mut self, callbacks: ClaudeCallbacks) {
        self.callbacks = callbacks;
    }

    /// A `control_request` line for `request` (an object with `subtype`), and its id.
    pub fn control_request(
        &mut self,
        request: Map<String, Value>,
    ) -> Result<(String, String), ClaudeSessionError> {
        let request_id = new_request_id();
        let subtype = request
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let line = encode(&json!({
            "request_id": request_id,
            "type": "control_request",
            "request": Value::Object(request),
        }))?;
        self.pending.insert(request_id.clone(), subtype);
        Ok((request_id, line))
    }

    /// The SDK's `interrupt` control request.
    pub fn interrupt_request(
        &mut self,
        cancel_queued: bool,
    ) -> Result<(String, String), ClaudeSessionError> {
        let mut request = Map::new();
        request.insert("subtype".to_owned(), json!("interrupt"));
        if cancel_queued {
            request.insert("cancel_queued".to_owned(), json!(true));
        }
        self.control_request(request)
    }

    /// The `initialize` control request. `fields` are the SDK's `buildInitializeRequest` keys the
    /// caller sets (`systemPrompt`, `appendSystemPrompt`, `agents`, `title`, `promptSuggestions`,
    /// …); `subtype` is written first.
    pub fn initialize_request(
        &mut self,
        fields: Map<String, Value>,
    ) -> Result<(String, String), ClaudeSessionError> {
        let mut request = Map::new();
        request.insert("subtype".to_owned(), json!("initialize"));
        for (key, value) in fields {
            if key != "subtype" {
                request.insert(key, value);
            }
        }
        self.control_request(request)
    }

    /// A `control_response` success line for a CLI request.
    pub fn success_response(
        &mut self,
        request_id: &str,
        response: Value,
    ) -> Result<String, ClaudeSessionError> {
        self.in_flight.remove(request_id);
        encode(&json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request_id, "response": response },
        }))
    }

    /// A `control_response` error line for a CLI request.
    pub fn error_response(
        &mut self,
        request_id: &str,
        error: &str,
    ) -> Result<String, ClaudeSessionError> {
        self.in_flight.remove(request_id);
        encode(&json!({
            "type": "control_response",
            "response": { "subtype": "error", "request_id": request_id, "error": error },
        }))
    }

    /// The answer to a `can_use_tool` request: the permission result (P58
    /// `permission_result_from_decision`) with the request's `toolUseID`, as the SDK writes it.
    pub fn permission_response(
        &mut self,
        request: &ClaudeToolPermissionRequest,
        result: Value,
    ) -> Result<String, ClaudeSessionError> {
        let mut response = match result {
            Value::Object(map) => map,
            other => {
                let mut map = Map::new();
                map.insert("result".to_owned(), other);
                map
            }
        };
        // `{...result, toolUseID: request.tool_use_id}`: an undefined id is dropped by
        // JSON.stringify, and it still overrides the result's own.
        match &request.tool_use_id {
            Some(id) => {
                response.insert("toolUseID".to_owned(), Value::String(id.clone()));
            }
            None => {
                response.remove("toolUseID");
            }
        }
        self.success_response(&request.request_id, Value::Object(response))
    }

    /// Whether a CLI request is still waiting for an answer.
    pub fn is_in_flight(&self, request_id: &str) -> bool {
        self.in_flight.contains(request_id)
    }

    /// Reads one stdout line.
    pub fn handle_line(&mut self, line: &str) -> Result<ClaudeLineOutcome, ClaudeSessionError> {
        if line.trim().is_empty() {
            return Ok(ClaudeLineOutcome::default());
        }
        // The SDK logs and skips stdout that is not JSON.
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            return Ok(ClaudeLineOutcome::default());
        };
        match frame.get("type").and_then(Value::as_str) {
            Some("control_response") => Ok(self.handle_control_response(&frame)),
            Some("control_request") => self.handle_control_request(frame),
            Some("control_cancel_request") => {
                let request_id = str_field(&frame, "request_id").unwrap_or_default();
                let inbound = self
                    .in_flight
                    .remove(&request_id)
                    .then_some(ClaudeInbound::RequestCancelled { request_id });
                Ok(ClaudeLineOutcome {
                    inbound,
                    replies: Vec::new(),
                })
            }
            Some("keep_alive") | Some("transcript_mirror") => Ok(ClaudeLineOutcome::default()),
            _ => Ok(ClaudeLineOutcome {
                inbound: Some(ClaudeInbound::Message(frame)),
                replies: Vec::new(),
            }),
        }
    }

    fn handle_control_response(&mut self, frame: &Value) -> ClaudeLineOutcome {
        let Some(response) = frame.get("response") else {
            return ClaudeLineOutcome::default();
        };
        let request_id = str_field(response, "request_id").unwrap_or_default();
        // The SDK parks unmatched responses for a later waiter; this client never waits late.
        let Some(subtype) = self.pending.remove(&request_id) else {
            return ClaudeLineOutcome::default();
        };
        let result = if response.get("subtype").and_then(Value::as_str) == Some("error") {
            Err(str_field(response, "error").unwrap_or_default())
        } else {
            Ok(response.get("response").cloned().unwrap_or(Value::Null))
        };
        ClaudeLineOutcome {
            inbound: Some(ClaudeInbound::ControlResponse {
                request_id,
                subtype,
                result,
            }),
            replies: Vec::new(),
        }
    }

    fn handle_control_request(
        &mut self,
        frame: Value,
    ) -> Result<ClaudeLineOutcome, ClaudeSessionError> {
        let request_id = str_field(&frame, "request_id").unwrap_or_default();
        let request = frame.get("request").cloned().unwrap_or(Value::Null);
        let subtype = str_field(&request, "subtype").unwrap_or_default();
        // A duplicate delivery of a request still in flight is skipped.
        if !self.in_flight.insert(request_id.clone()) {
            return Ok(ClaudeLineOutcome::default());
        }
        if UNANSWERED_REMOTE_SUBTYPES.contains(&subtype.as_str()) {
            self.in_flight.remove(&request_id);
            return Ok(ClaudeLineOutcome::default());
        }
        let reply = |channel: &mut Self, error: String| -> Result<_, ClaudeSessionError> {
            Ok(ClaudeLineOutcome {
                inbound: None,
                replies: vec![channel.error_response(&request_id, &error)?],
            })
        };
        let callback = match subtype.as_str() {
            "elicitation" if self.callbacks.elicitation => Some(ClaudeCallback::Elicitation),
            "request_user_dialog" if self.callbacks.user_dialog => Some(ClaudeCallback::UserDialog),
            "hook_callback" if self.callbacks.hooks => Some(ClaudeCallback::Hook),
            _ => None,
        };
        if let Some(callback) = callback {
            return Ok(ClaudeLineOutcome {
                inbound: Some(ClaudeInbound::Callback(Box::new(ClaudeCallbackRequest {
                    request_id,
                    callback,
                    request,
                }))),
                replies: Vec::new(),
            });
        }
        match subtype.as_str() {
            "can_use_tool" => Ok(ClaudeLineOutcome {
                inbound: Some(ClaudeInbound::ToolPermission(Box::new(
                    ClaudeToolPermissionRequest {
                        request_id: request_id.clone(),
                        tool_name: str_field(&request, "tool_name").unwrap_or_default(),
                        input: request.get("input").cloned().unwrap_or(Value::Null),
                        tool_use_id: str_field(&request, "tool_use_id"),
                        suggestions: request
                            .get("permission_suggestions")
                            .and_then(Value::as_array)
                            .cloned(),
                        blocked_path: str_field(&request, "blocked_path"),
                        decision_reason: str_field(&request, "decision_reason"),
                        title: str_field(&request, "title"),
                        display_name: str_field(&request, "display_name"),
                        description: str_field(&request, "description"),
                        matched_ask_rule: request
                            .get("matched_ask_rule")
                            .filter(|rule| !rule.is_null())
                            .cloned(),
                        suppress_always_allow_rule: request
                            .get("suppress_always_allow_rule")
                            .and_then(Value::as_bool),
                        agent_id: str_field(&request, "agent_id"),
                        request,
                    },
                ))),
                replies: Vec::new(),
            }),
            // Without an `onElicitation` handler the SDK declines.
            "elicitation" => Ok(ClaudeLineOutcome {
                inbound: None,
                replies: vec![self.success_response(&request_id, json!({ "action": "decline" }))?],
            }),
            // No in-process (SDK) MCP server is registered by this client.
            "mcp_message" => {
                let server = str_field(&request, "server_name").unwrap_or_default();
                reply(self, format!("SDK MCP server not found: {server}"))
            }
            "hook_callback" => {
                let id = str_field(&request, "callback_id").unwrap_or_default();
                reply(self, format!("No hook callback found for ID: {id}"))
            }
            // Without an `onUserDialog` handler the SDK stays silent.
            "request_user_dialog" => {
                self.in_flight.remove(&request_id);
                Ok(ClaudeLineOutcome::default())
            }
            "oauth_token_refresh" => {
                reply(self, "getOAuthToken callback is not provided.".to_owned())
            }
            "remote_control_work_secret" => reply(
                self,
                "refreshWorkSecret callback is not provided.".to_owned(),
            ),
            _ => reply(
                self,
                format!("Unsupported control request subtype: {subtype}"),
            ),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------------------------

pub type TransportFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ClaudeProcessError>> + Send + 'a>>;

/// The line transport under a session: the supervised CLI, or an in-memory fake in tests.
pub trait ClaudeTransport: Send {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()>;
    /// Next stdout line; `None` at EOF. Cancel safe.
    fn next_line(&mut self) -> TransportFuture<'_, Option<String>>;
    /// How the CLI exited, after EOF.
    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport>;
    /// The CLI answered (TS `answered`): stderr no longer counts.
    fn mark_answered(&mut self) {}
    /// An `assistant` message: the CLI is working (descendant polls).
    fn work(&mut self) {}
    /// A `result` message: one last descendant read.
    fn settle(&mut self) -> TransportFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

impl ClaudeTransport for ClaudeProcess {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        Box::pin(ClaudeProcess::write_line(self, line))
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(ClaudeProcess::next_line(self))
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        Box::pin(async move {
            let status = self.wait().await?;
            let stderr = self.stderr_tail().await;
            Ok(ClaudeExitReport::from_status(Some(status), stderr))
        })
    }

    fn mark_answered(&mut self) {
        ClaudeProcess::mark_answered(self);
    }

    fn work(&mut self) {
        ClaudeProcess::work(self);
    }

    fn settle(&mut self) -> TransportFuture<'_, ()> {
        Box::pin(async move {
            ClaudeProcess::settle(self).await;
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------------

/// The SDK's error-result bookkeeping (`lastErrorResultText`, `modelLessTurnEnded`,
/// `errorTextBeforeModelLessTurns`), which replaces an exit error with the result text.
#[derive(Debug, Default)]
struct ErrorResultMemory {
    last_error_text: Option<String>,
    last_startup_failure_reason: Option<String>,
    model_less_turn_ended: bool,
    error_text_before_model_less_turns: Option<String>,
}

impl ErrorResultMemory {
    fn observe(&mut self, message: &Value) {
        let kind = message.get("type").and_then(Value::as_str);
        let subtype = message.get("subtype").and_then(Value::as_str);
        if kind == Some("result") {
            let is_error = message.get("is_error").and_then(Value::as_bool) == Some(true);
            let text = if !is_error {
                None
            } else if subtype == Some("success") {
                str_field(message, "result")
            } else {
                Some(
                    message
                        .get("errors")
                        .and_then(Value::as_array)
                        .map(|errors| {
                            errors
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|error| !error.is_empty())
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                        .unwrap_or_default(),
                )
            };
            self.last_error_text = text.filter(|text| !text.is_empty());
            self.last_startup_failure_reason = if is_error {
                str_field(message, "startup_failure_reason")
            } else {
                None
            };
            self.model_less_turn_ended = subtype == Some("success")
                && !is_error
                && message.get("num_turns").and_then(Value::as_f64) == Some(0.0)
                && message.get("result").and_then(Value::as_str) == Some("");
            if !self.model_less_turn_ended {
                self.error_text_before_model_less_turns = self.last_error_text.clone();
            }
            return;
        }
        if kind == Some("system")
            && matches!(
                subtype,
                Some("session_state_changed") | Some("session_writes_lost")
            )
        {
            return;
        }
        self.last_error_text = None;
        self.last_startup_failure_reason = None;
        if kind == Some("system") && subtype == Some("init") {
            self.model_less_turn_ended = false;
        } else if kind != Some("system") || subtype == Some("compact_boundary") {
            self.error_text_before_model_less_turns = None;
            self.model_less_turn_ended = false;
        }
    }

    fn replacement(&self) -> Option<ClaudeSessionError> {
        let text = self.last_error_text.clone().or_else(|| {
            self.model_less_turn_ended
                .then(|| self.error_text_before_model_less_turns.clone())
                .flatten()
        })?;
        Some(ClaudeSessionError::ErrorResult {
            text,
            startup_failure_reason: self.last_startup_failure_reason.clone(),
        })
    }
}

/// One Claude CLI speaking the SDK query protocol.
pub struct ClaudeSession<T: ClaudeTransport> {
    transport: T,
    channel: ClaudeControlChannel,
    /// Inbound frames read while waiting for a control response.
    buffered: VecDeque<ClaudeInbound>,
    /// TS `answered`: the CLI sent an SDK message.
    answered: bool,
    /// TS `conversationMissing`: a result said the resumed conversation is gone.
    conversation_missing: bool,
    errors: ErrorResultMemory,
    ended: bool,
    startup_exit: Option<ClaudeStartupExit>,
}

/// A CLI that exited before its first message, with the stderr its failure leaves out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeStartupExit {
    pub status: String,
    pub stderr: String,
}

impl<T: ClaudeTransport> ClaudeSession<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            channel: ClaudeControlChannel::new(),
            buffered: VecDeque::new(),
            answered: false,
            conversation_missing: false,
            errors: ErrorResultMemory::default(),
            ended: false,
            startup_exit: None,
        }
    }

    /// Hands the CLI's calls of these callbacks to [`Self::next`].
    pub fn install_callbacks(&mut self, callbacks: ClaudeCallbacks) {
        self.channel.install_callbacks(callbacks);
    }

    /// The CLI closed its output.
    pub fn has_ended(&self) -> bool {
        self.ended
    }

    /// Set once the CLI exited before its first message.
    pub fn startup_exit(&self) -> Option<&ClaudeStartupExit> {
        self.startup_exit.as_ref()
    }

    /// The frames read while waiting for a control response.
    pub fn take_buffered(&mut self) -> VecDeque<ClaudeInbound> {
        std::mem::take(&mut self.buffered)
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Sends `initialize` and waits for its answer (SDK messages read meanwhile are kept for
    /// [`Self::next`]). Returns the CLI's initialize response.
    pub async fn initialize(
        &mut self,
        fields: Map<String, Value>,
    ) -> Result<Value, ClaudeSessionError> {
        let (request_id, line) = self.channel.initialize_request(fields)?;
        self.transport.write_line(&line).await?;
        self.await_control_response(&request_id, "initialize").await
    }

    /// Writes `initialize` without waiting for its answer, which reaches [`Self::next`] as a
    /// control response (the SDK boots on its own when the runner registers no MCP servers).
    /// Returns the request id.
    pub async fn begin_initialize(
        &mut self,
        fields: Map<String, Value>,
    ) -> Result<String, ClaudeSessionError> {
        let (request_id, line) = self.channel.initialize_request(fields)?;
        self.transport.write_line(&line).await?;
        Ok(request_id)
    }

    /// Sends a control request and waits for its answer (the SDK's `Query.request`), keeping
    /// the frames read meanwhile for [`Self::next`]. `subtype` names it in errors.
    pub async fn request(
        &mut self,
        request: Map<String, Value>,
        subtype: &str,
    ) -> Result<Value, ClaudeSessionError> {
        let request_id = self.send_control_request(request).await?;
        self.await_control_response(&request_id, subtype).await
    }

    /// The transport, for a caller that stops the CLI itself.
    pub fn into_transport(self) -> T {
        self.transport
    }

    /// Writes an SDK user message (the replay fixtures' `prompt.offer` frame).
    pub async fn send_message(&mut self, message: &Value) -> Result<(), ClaudeSessionError> {
        let line = encode(message)?;
        self.transport.write_line(&line).await?;
        self.transport.work();
        Ok(())
    }

    /// Writes a plain-text user prompt: `{"type":"user","message":{"role":"user","content":…},
    /// "parent_tool_use_id":null}`.
    pub async fn send_prompt(&mut self, content: Value) -> Result<(), ClaudeSessionError> {
        self.send_message(&user_prompt_message(content)).await
    }

    /// Sends the SDK `interrupt` control request; its answer arrives through [`Self::next`] as a
    /// [`ClaudeInbound::ControlResponse`]. Returns the request id.
    pub async fn interrupt(&mut self, cancel_queued: bool) -> Result<String, ClaudeSessionError> {
        let (request_id, line) = self.channel.interrupt_request(cancel_queued)?;
        self.transport.write_line(&line).await?;
        Ok(request_id)
    }

    /// Sends any control request (`set_permission_mode`, `set_model`, …). Returns its id.
    pub async fn send_control_request(
        &mut self,
        request: Map<String, Value>,
    ) -> Result<String, ClaudeSessionError> {
        let (request_id, line) = self.channel.control_request(request)?;
        self.transport.write_line(&line).await?;
        Ok(request_id)
    }

    /// Answers a `can_use_tool` request with a permission result (P58
    /// `permission_result_from_decision`, or a deny the adapter builds). A request the CLI
    /// already withdrew is not answered.
    pub async fn answer_permission(
        &mut self,
        request: &ClaudeToolPermissionRequest,
        result: Value,
    ) -> Result<bool, ClaudeSessionError> {
        if !self.channel.is_in_flight(&request.request_id) {
            return Ok(false);
        }
        let line = self.channel.permission_response(request, result)?;
        self.transport.write_line(&line).await?;
        Ok(true)
    }

    /// Answers a [`ClaudeCallbackRequest`] with what the callback returned, or with its error. A
    /// request the CLI already withdrew is not answered.
    pub async fn answer_callback(
        &mut self,
        request_id: &str,
        returned: Result<Value, String>,
    ) -> Result<bool, ClaudeSessionError> {
        if !self.channel.is_in_flight(request_id) {
            return Ok(false);
        }
        let line = match returned {
            Ok(response) => self.channel.success_response(request_id, response)?,
            Err(error) => self.channel.error_response(request_id, &error)?,
        };
        self.transport.write_line(&line).await?;
        Ok(true)
    }

    /// The next inbound frame; `Ok(None)` once the CLI ended cleanly. A CLI that exits with a
    /// failure ends the stream with the error the TS adapter raises.
    pub async fn next(&mut self) -> Result<Option<ClaudeInbound>, ClaudeSessionError> {
        if let Some(inbound) = self.buffered.pop_front() {
            return Ok(Some(inbound));
        }
        self.read_inbound().await
    }

    async fn read_inbound(&mut self) -> Result<Option<ClaudeInbound>, ClaudeSessionError> {
        loop {
            if self.ended {
                return Ok(None);
            }
            let line = self.read_line().await?;
            if let Some(inbound) = self.accept_line(line).await? {
                return Ok(Some(inbound));
            }
        }
    }

    /// The next stdout line for [`Self::accept_line`]. Cancel safe, unlike [`Self::next`].
    pub async fn read_line(&mut self) -> Result<Option<String>, ClaudeSessionError> {
        Ok(self.transport.next_line().await?)
    }

    /// What a line from [`Self::read_line`] means; `None` for one the session handles itself.
    /// The end of the output (`None`) waits for the CLI's exit and fails as [`Self::next`] does.
    pub async fn accept_line(
        &mut self,
        line: Option<String>,
    ) -> Result<Option<ClaudeInbound>, ClaudeSessionError> {
        let Some(line) = line else {
            self.ended = true;
            return self.finish().await.map(|()| None);
        };
        let outcome = self.channel.handle_line(&line)?;
        for reply in &outcome.replies {
            self.transport.write_line(reply).await?;
        }
        if let Some(ClaudeInbound::Message(message)) = &outcome.inbound {
            self.observe(message).await?;
        }
        Ok(outcome.inbound)
    }

    async fn await_control_response(
        &mut self,
        request_id: &str,
        subtype: &str,
    ) -> Result<Value, ClaudeSessionError> {
        loop {
            match self.read_inbound().await? {
                None => {
                    return Err(ClaudeSessionError::NoControlResponse(subtype.to_owned()));
                }
                Some(ClaudeInbound::ControlResponse {
                    request_id: id,
                    result,
                    ..
                }) if id == request_id => {
                    return result.map_err(ClaudeSessionError::ControlRequest);
                }
                Some(other) => self.buffered.push_back(other),
            }
        }
    }

    async fn observe(&mut self, message: &Value) -> Result<(), ClaudeSessionError> {
        if !self.answered {
            self.answered = true;
            self.transport.mark_answered();
        }
        self.errors.observe(message);
        match message.get("type").and_then(Value::as_str) {
            Some("result") => {
                if message.get("subtype").and_then(Value::as_str) != Some("success")
                    && message
                        .get("errors")
                        .and_then(Value::as_array)
                        .is_some_and(|errors| {
                            errors
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|error| error.starts_with(CLAUDE_CONVERSATION_NOT_FOUND))
                        })
                {
                    self.conversation_missing = true;
                }
                self.transport.settle().await?;
            }
            Some("assistant") => self.transport.work(),
            _ => {}
        }
        Ok(())
    }

    /// The CLI closed stdout: the SDK's exit error, then the TS adapter's classification.
    async fn finish(&mut self) -> Result<(), ClaudeSessionError> {
        let report = self.transport.exit_report().await?;
        let Some(exit_error) = report.sdk_exit_error() else {
            return Ok(());
        };
        let cause = self.errors.replacement().unwrap_or(exit_error);
        let stderr = if self.answered {
            ""
        } else {
            report.stderr_tail.as_str()
        };
        if !self.answered
            && let ClaudeSessionError::ProcessExit { status, .. } = &cause
        {
            self.startup_exit = Some(ClaudeStartupExit {
                status: status.clone(),
                stderr: stderr.to_owned(),
            });
        }
        if stderr.contains(CLAUDE_ROOT_REFUSAL) {
            return Err(ClaudeSessionError::RootRefusal);
        }
        if self.conversation_missing || stderr.contains(CLAUDE_CONVERSATION_NOT_FOUND) {
            return Err(ClaudeSessionError::ConversationNotFound);
        }
        if !self.answered
            && let ClaudeSessionError::ProcessExit { status, .. } = &cause
        {
            return Err(ClaudeSessionError::StartupExit {
                status: status.clone(),
                guidance: provider_process_exit_guidance(Some(&Value::String(
                    report.stderr_tail.clone(),
                )))
                .to_owned(),
            });
        }
        Err(cause)
    }
}

/// The SDK user message for a prompt (`prompt.offer` in the replay fixtures).
pub fn user_prompt_message(content: Value) -> Value {
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "claude_session_tests.rs"]
mod tests;

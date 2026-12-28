#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! `ClaudeAgentSdkQuerySession` and its errors (`apps/server/src/orchestration-v2/Adapters/
//! ClaudeAdapterV2.ts`), over one task that owns the CLI's [`ClaudeSession`].
//!
//! `canUseTool` is not a callback here: the CLI's permission requests are items of
//! [`ClaudeAgentSdkQuerySession::messages`], answered with
//! [`ClaudeAgentSdkQuerySession::answer_permission`]. So are its calls of `onElicitation`,
//! `onUserDialog` and the hooks, answered with [`ClaudeAgentSdkQuerySession::answer_callback`].

use std::collections::HashMap;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::claude_query_runner::{
    ClaudeQueryOpenError, ClaudeQueryOpened, ClaudeQueryTransport, ClaudeStartupPhase,
};
use crate::claude_session::{
    ClaudeInbound, ClaudeSession, ClaudeSessionError, ClaudeToolPermissionRequest,
};

/// Takes a `ClaudeAgentSdkProtocolLogEvent`.
pub type ClaudeAgentSdkProtocolLogger = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;
/// `Effect.logWarning(message, annotations)`.
pub type LogWarning = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The SDK's rejection of a request that a closed query leaves open.
const QUERY_CLOSED: &str = "Query closed before response received";

/// The `cause` of a `ClaudeAgentSdkQueryRunnerError`.
#[derive(Debug, thiserror::Error)]
pub enum ClaudeQueryRunnerCause {
    #[error(transparent)]
    Open(ClaudeQueryOpenError),
    #[error(transparent)]
    Session(ClaudeSessionError),
    #[error("{0}")]
    Message(String),
}

/// `ClaudeAgentSdkQueryRunnerError`.
#[derive(Debug, thiserror::Error)]
#[error("Claude Agent SDK query failed.")]
pub struct ClaudeAgentSdkQueryRunnerError {
    pub method: &'static str,
    #[source]
    pub cause: ClaudeQueryRunnerCause,
}

impl ClaudeStartupPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::SetMcpServers => "setMcpServers",
        }
    }
}

impl ClaudeAgentSdkQueryRunnerError {
    pub fn message(method: &'static str, cause: impl Into<String>) -> Self {
        Self {
            method,
            cause: ClaudeQueryRunnerCause::Message(cause.into()),
        }
    }

    fn session(method: &'static str, cause: ClaudeSessionError) -> Self {
        Self {
            method,
            cause: ClaudeQueryRunnerCause::Session(cause),
        }
    }

    pub(crate) fn open(cause: ClaudeQueryOpenError) -> Self {
        let method = match &cause {
            ClaudeQueryOpenError::McpRegistrationTimeout(phase) => phase.as_str(),
            ClaudeQueryOpenError::ExitUnconfirmed(_) => "close",
            ClaudeQueryOpenError::Options(_)
            | ClaudeQueryOpenError::Launch(_)
            | ClaudeQueryOpenError::Spawn(_)
            | ClaudeQueryOpenError::Session(_) => "query",
        };
        Self {
            method,
            cause: ClaudeQueryRunnerCause::Open(cause),
        }
    }

    /// `isClaudeMcpRegistrationTimeoutError(error.cause)`.
    pub fn is_mcp_registration_timeout(&self) -> bool {
        matches!(
            self.cause,
            ClaudeQueryRunnerCause::Open(ClaudeQueryOpenError::McpRegistrationTimeout(_))
        )
    }

    /// `isClaudeConversationNotFound`.
    pub fn is_conversation_not_found(&self) -> bool {
        matches!(
            self.cause,
            ClaudeQueryRunnerCause::Session(ClaudeSessionError::ConversationNotFound)
        )
    }

    /// `claudeProcessExitFailure`: the turn failure's message and code for a CLI that exited.
    pub fn process_exit_failure(&self) -> Option<(String, &'static str)> {
        match &self.cause {
            ClaudeQueryRunnerCause::Session(error) => error.process_exit_failure(),
            _ => None,
        }
    }

    /// This error as the `cause` of a `ProviderAdapterV2Error`, which provider failures read.
    pub fn to_cause(&self) -> Value {
        let message = self.cause.to_string();
        let cause = match &self.cause {
            ClaudeQueryRunnerCause::Open(ClaudeQueryOpenError::McpRegistrationTimeout(phase)) => {
                json!({
                    "_tag": "ClaudeMcpRegistrationTimeoutError",
                    "phase": phase.as_str(),
                    "message": message,
                })
            }
            ClaudeQueryRunnerCause::Session(ClaudeSessionError::RootRefusal) => {
                json!({ "_tag": "ClaudeCodeRootRefusalError", "message": message })
            }
            ClaudeQueryRunnerCause::Session(ClaudeSessionError::ConversationNotFound) => {
                json!({ "_tag": "ClaudeConversationNotFoundError", "message": message })
            }
            ClaudeQueryRunnerCause::Session(ClaudeSessionError::StartupExit {
                status,
                guidance,
            }) => json!({
                "_tag": "ClaudeCodeStartupExitError",
                "status": status,
                "guidance": guidance,
                "message": message,
            }),
            ClaudeQueryRunnerCause::Session(ClaudeSessionError::ProcessExit { code, .. }) => {
                json!({ "name": "Error", "errorClass": code, "message": message })
            }
            ClaudeQueryRunnerCause::Open(_)
            | ClaudeQueryRunnerCause::Session(_)
            | ClaudeQueryRunnerCause::Message(_) => json!({ "name": "Error", "message": message }),
        };
        json!({
            "_tag": "ClaudeAgentSdkQueryRunnerError",
            "method": self.method,
            "message": self.to_string(),
            "cause": cause,
        })
    }
}

type RunnerResult<T> = Result<T, ClaudeAgentSdkQueryRunnerError>;

/// `onQueued`.
pub type OnQueued = Box<dyn FnOnce() + Send>;

enum Command {
    Offer {
        message: Value,
        on_queued: Option<OnQueued>,
        done: oneshot::Sender<Result<(), ClaudeSessionError>>,
    },
    Request {
        request: Map<String, Value>,
        done: oneshot::Sender<Result<Value, ClaudeSessionError>>,
    },
    AnswerPermission {
        request: Box<ClaudeToolPermissionRequest>,
        result: Value,
        done: oneshot::Sender<Result<bool, ClaudeSessionError>>,
    },
    AnswerCallback {
        request_id: String,
        returned: Result<Value, String>,
        done: oneshot::Sender<Result<bool, ClaudeSessionError>>,
    },
    Close(oneshot::Sender<()>),
}

impl Command {
    /// For a CLI that ended. Its prompt queue still takes prompts; a request is dropped, which
    /// fails its caller.
    fn answer_ended(self) {
        match self {
            Self::Offer {
                on_queued, done, ..
            } => {
                if let Some(on_queued) = on_queued {
                    on_queued();
                }
                let _ = done.send(Ok(()));
            }
            Self::AnswerPermission { done, .. } | Self::AnswerCallback { done, .. } => {
                let _ = done.send(Ok(false));
            }
            Self::Request { .. } | Self::Close(_) => {}
        }
    }
}

type Messages = mpsc::UnboundedSender<RunnerResult<ClaudeInbound>>;

/// The task behind a session. It ends, and drops the CLI, when the session closes or is dropped.
struct Driver<T: ClaudeQueryTransport> {
    session: ClaudeSession<T>,
    commands: mpsc::UnboundedReceiver<Command>,
    /// `None` once the message stream ended.
    messages: Option<Messages>,
    waiting: HashMap<String, oneshot::Sender<Result<Value, ClaudeSessionError>>>,
    logger: Option<ClaudeAgentSdkProtocolLogger>,
    log_warning: LogWarning,
    thread_id: String,
}

enum Step {
    Command(Option<Command>),
    Line(Result<Option<String>, ClaudeSessionError>),
}

impl<T: ClaudeQueryTransport + 'static> Driver<T> {
    async fn run(mut self, failure: Option<ClaudeSessionError>) {
        for inbound in self.session.take_buffered() {
            self.deliver(inbound).await;
        }
        if self.session.has_ended() {
            self.end(failure);
        }
        loop {
            let step = if self.messages.is_none() {
                Step::Command(self.commands.recv().await)
            } else {
                tokio::select! {
                    biased;
                    command = self.commands.recv() => Step::Command(command),
                    line = self.session.read_line() => Step::Line(line),
                }
            };
            match step {
                Step::Command(None) => return,
                Step::Command(Some(Command::Close(done))) => return self.close(done).await,
                Step::Command(Some(command)) => self.command(command).await,
                Step::Line(Ok(Some(line))) => match self.session.accept_line(Some(line)).await {
                    Ok(Some(inbound)) => self.deliver(inbound).await,
                    Ok(None) => {}
                    Err(error) => self.end(Some(error)),
                },
                Step::Line(Ok(None)) => match self.finish().await {
                    Ok(failure) => self.end(failure),
                    Err(Some(done)) => return self.close(done).await,
                    Err(None) => return,
                },
                Step::Line(Err(error)) => self.end(Some(error)),
            }
        }
    }

    /// Waits for the exit of a CLI that closed its output. A close or a drop meanwhile is the
    /// error, because that CLI may run on.
    async fn finish(&mut self) -> Result<Option<ClaudeSessionError>, Option<oneshot::Sender<()>>> {
        let mut accepted = pin!(self.session.accept_line(None));
        loop {
            tokio::select! {
                accepted = &mut accepted => return Ok(accepted.err()),
                command = self.commands.recv() => match command {
                    None => return Err(None),
                    Some(Command::Close(done)) => return Err(Some(done)),
                    Some(command) => command.answer_ended(),
                },
            }
        }
    }

    async fn close(self, done: oneshot::Sender<()>) {
        // The message stream ends and open requests fail before the CLI is told to exit.
        drop(self.messages);
        drop(self.waiting);
        self.session.into_transport().close().await;
        let _ = done.send(());
    }

    fn end(&mut self, failure: Option<ClaudeSessionError>) {
        self.waiting.clear();
        let Some(messages) = self.messages.take() else {
            return;
        };
        let Some(failure) = failure else { return };
        if let Some(exit) = self.session.startup_exit() {
            // The turn failure omits this output, so the log is the only place it is kept.
            (self.log_warning)(
                "orchestration-v2.claude-startup-exit",
                json!({
                    "threadId": self.thread_id,
                    "status": exit.status,
                    "stderr": exit.stderr,
                }),
            );
        }
        let _ = messages.send(Err(ClaudeAgentSdkQueryRunnerError::session(
            "fromAsyncIterable",
            failure,
        )));
    }

    async fn deliver(&mut self, inbound: ClaudeInbound) {
        match inbound {
            ClaudeInbound::ControlResponse {
                request_id, result, ..
            } => {
                if let Some(done) = self.waiting.remove(&request_id) {
                    let _ = done.send(result.map_err(ClaudeSessionError::ControlRequest));
                }
            }
            inbound => {
                if let ClaudeInbound::Message(message) = &inbound {
                    log_protocol_event(self.logger.as_ref(), "incoming", || message.clone()).await;
                }
                if let Some(messages) = &self.messages {
                    let _ = messages.send(Ok(inbound));
                }
            }
        }
    }

    async fn command(&mut self, command: Command) {
        if self.messages.is_none() {
            return command.answer_ended();
        }
        match command {
            Command::Offer {
                message,
                on_queued,
                done,
            } => {
                let sent = match self.session.send_message(&message).await {
                    // An exited CLI refuses the write, and the message stream reports its exit.
                    Err(ClaudeSessionError::Process(_)) => Ok(()),
                    sent => sent,
                };
                if let Some(on_queued) = on_queued
                    && sent.is_ok()
                {
                    on_queued();
                }
                let _ = done.send(sent);
            }
            Command::Request { request, done } => {
                match self.session.send_control_request(request).await {
                    Ok(request_id) => {
                        self.waiting.insert(request_id, done);
                    }
                    Err(error) => {
                        let _ = done.send(Err(error));
                    }
                }
            }
            Command::AnswerPermission {
                request,
                result,
                done,
            } => {
                let _ = done.send(self.session.answer_permission(&request, result).await);
            }
            Command::AnswerCallback {
                request_id,
                returned,
                done,
            } => {
                let _ = done.send(self.session.answer_callback(&request_id, returned).await);
            }
            Command::Close(_) => {}
        }
    }
}

pub(crate) async fn log_protocol_event(
    logger: Option<&ClaudeAgentSdkProtocolLogger>,
    direction: &str,
    payload: impl FnOnce() -> Value,
) {
    if let Some(logger) = logger {
        logger(json!({ "direction": direction, "stage": "decoded", "payload": payload() })).await;
    }
}

/// One rule of `ClaudePermissionRules`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePermissionRule {
    pub behavior: ClaudePermissionRuleBehavior,
    pub rule: String,
    #[serde(default)]
    pub not_in_effect: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaudePermissionRuleBehavior {
    Allow,
    Deny,
    Ask,
}

#[derive(Deserialize)]
struct ClaudePermissionRules {
    state: ClaudePermissionRulesState,
}

#[derive(Deserialize)]
struct ClaudePermissionRulesState {
    rules: Vec<ClaudePermissionRule>,
    #[serde(default)]
    errors: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeMcpAuthenticateReply {
    #[serde(default)]
    auth_url: Option<String>,
    #[serde(default)]
    requires_user_action: Option<bool>,
}

/// `ClaudeAgentSdkQuerySession`. Dropping it stops the CLI.
pub struct ClaudeAgentSdkQuerySession {
    commands: mpsc::UnboundedSender<Command>,
    messages: Mutex<Option<mpsc::UnboundedReceiver<RunnerResult<ClaudeInbound>>>>,
    logger: Option<ClaudeAgentSdkProtocolLogger>,
}

impl ClaudeAgentSdkQuerySession {
    /// Must run inside a tokio runtime.
    pub(crate) fn start<T: ClaudeQueryTransport + 'static>(
        opened: ClaudeQueryOpened<T>,
        thread_id: String,
        logger: Option<ClaudeAgentSdkProtocolLogger>,
        log_warning: LogWarning,
    ) -> Self {
        let (commands, command_receiver) = mpsc::unbounded_channel();
        let (message_sender, messages) = mpsc::unbounded_channel();
        let driver = Driver {
            session: opened.session,
            commands: command_receiver,
            messages: Some(message_sender),
            waiting: HashMap::new(),
            logger: logger.clone(),
            log_warning,
            thread_id,
        };
        tokio::spawn(driver.run(opened.failure));
        Self {
            commands,
            messages: Mutex::new(Some(messages)),
            logger,
        }
    }

    /// `messages`, with the CLI's permission requests and their withdrawals among them. Only the
    /// first call gets the stream, because one query has one reader.
    pub fn messages(&self) -> BoxStream<'static, RunnerResult<ClaudeInbound>> {
        let messages = self
            .messages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        stream::unfold(messages, |messages| async move {
            let mut messages = messages?;
            let message = messages.recv().await?;
            Some((message, Some(messages)))
        })
        .boxed()
    }

    async fn send<R>(
        &self,
        method: &'static str,
        command: impl FnOnce(oneshot::Sender<Result<R, ClaudeSessionError>>) -> Command,
    ) -> RunnerResult<R> {
        let (done, answered) = oneshot::channel();
        // A driver that ended drops the command and with it `done`.
        let _ = self.commands.send(command(done));
        match answered.await {
            Ok(result) => {
                result.map_err(|error| ClaudeAgentSdkQueryRunnerError::session(method, error))
            }
            Err(_) => Err(ClaudeAgentSdkQueryRunnerError::message(
                method,
                QUERY_CLOSED,
            )),
        }
    }

    /// The SDK's `Query.request`, as its `response`.
    async fn request(&self, method: &'static str, request: Value) -> RunnerResult<Value> {
        let Value::Object(request) = request else {
            return Err(ClaudeAgentSdkQueryRunnerError::message(
                method,
                "A control request is an object",
            ));
        };
        self.send(method, |done| Command::Request { request, done })
            .await
    }

    async fn log(&self, payload: impl FnOnce() -> Value) {
        log_protocol_event(self.logger.as_ref(), "outgoing", payload).await;
    }

    /// `offer`.
    pub async fn offer(&self, message: Value, on_queued: Option<OnQueued>) -> RunnerResult<()> {
        let logged = self.logger.is_some().then(|| message.clone());
        self.send("offer", |done| Command::Offer {
            message,
            on_queued,
            done,
        })
        .await?;
        if let Some(message) = logged {
            self.log(|| json!({ "type": "prompt.offer", "message": message }))
                .await;
        }
        Ok(())
    }

    /// What `canUseTool` returned; `false` when the CLI no longer waits for it.
    pub async fn answer_permission(
        &self,
        request: ClaudeToolPermissionRequest,
        result: Value,
    ) -> RunnerResult<bool> {
        self.send("canUseTool", |done| Command::AnswerPermission {
            request: Box::new(request),
            result,
            done,
        })
        .await
    }

    /// What another callback returned, or the error it threw; `false` when the CLI no longer
    /// waits for it.
    pub async fn answer_callback(
        &self,
        request_id: &str,
        returned: Result<Value, String>,
    ) -> RunnerResult<bool> {
        self.send("answerCallback", |done| Command::AnswerCallback {
            request_id: request_id.to_owned(),
            returned,
            done,
        })
        .await
    }

    /// `setModel`.
    pub async fn set_model(&self, model: &str) -> RunnerResult<()> {
        self.request(
            "setModel",
            json!({ "subtype": "set_model", "model": model }),
        )
        .await?;
        self.log(|| json!({ "type": "query.set_model", "model": model }))
            .await;
        Ok(())
    }

    /// `applyFlagSettings`.
    pub async fn apply_flag_settings(&self, settings: &Value) -> RunnerResult<()> {
        self.request(
            "applyFlagSettings",
            json!({ "subtype": "apply_flag_settings", "settings": settings }),
        )
        .await?;
        self.log(|| json!({ "type": "query.apply_flag_settings", "settings": settings }))
            .await;
        Ok(())
    }

    /// `setPermissionMode`.
    pub async fn set_permission_mode(&self, mode: &str) -> RunnerResult<()> {
        self.request(
            "setPermissionMode",
            json!({ "subtype": "set_permission_mode", "mode": mode }),
        )
        .await?;
        self.log(|| json!({ "type": "query.set_permission_mode", "mode": mode }))
            .await;
        Ok(())
    }

    /// `renameSession`.
    pub async fn rename_session(&self, title: &str) -> RunnerResult<()> {
        self.request(
            "renameSession",
            json!({ "subtype": "rename_session", "title": title, "source": "host" }),
        )
        .await?;
        self.log(|| json!({ "type": "query.rename_session", "title": title }))
            .await;
        Ok(())
    }

    /// `stopTask`.
    pub async fn stop_task(&self, task_id: &str) -> RunnerResult<()> {
        self.request(
            "stopTask",
            json!({ "subtype": "stop_task", "task_id": task_id }),
        )
        .await?;
        self.log(|| json!({ "type": "query.stop_task", "taskId": task_id }))
            .await;
        Ok(())
    }

    /// `backgroundTasks`.
    pub async fn background_tasks(&self, tool_use_id: &str) -> RunnerResult<bool> {
        let response = self
            .request(
                "backgroundTasks",
                json!({ "subtype": "background_tasks", "tool_use_id": tool_use_id }),
            )
            .await?;
        self.log(|| json!({ "type": "query.background_tasks", "toolUseId": tool_use_id }))
            .await;
        Ok(response
            .get("backgrounded")
            .and_then(Value::as_bool)
            .unwrap_or(true))
    }

    /// `mcpServerStatus`.
    pub async fn mcp_server_status(&self) -> RunnerResult<Vec<Value>> {
        let mut response = self
            .request("mcpServerStatus", json!({ "subtype": "mcp_status" }))
            .await?;
        match response.get_mut("mcpServers").map(Value::take) {
            Some(Value::Array(servers)) => Ok(servers),
            _ => Err(ClaudeAgentSdkQueryRunnerError::message(
                "mcpServerStatus",
                "mcp_status answered without mcpServers",
            )),
        }
    }

    /// `readMcpResource`.
    pub async fn read_mcp_resource(&self, server: &str, uri: &str) -> RunnerResult<Value> {
        self.request(
            "readMcpResource",
            json!({ "subtype": "mcp_read_resource", "serverName": server, "uri": uri }),
        )
        .await
    }

    /// `mcpAuthenticate`: starts an MCP server's sign-in. The CLI never opens a browser; `None`
    /// means none is needed.
    pub async fn mcp_authenticate(&self, server: &str) -> RunnerResult<Option<String>> {
        let reply = self
            .request(
                "mcpAuthenticate",
                json!({ "subtype": "mcp_authenticate", "serverName": server }),
            )
            .await?;
        let reply: ClaudeMcpAuthenticateReply = decode("mcpAuthenticate", reply)?;
        Ok(reply
            .auth_url
            .filter(|_| reply.requires_user_action == Some(true)))
    }

    /// `mcpSubmitOAuthCallbackUrl`: finishes it with the address the browser was sent to; the CLI
    /// checks its state.
    pub async fn mcp_submit_oauth_callback_url(
        &self,
        server: &str,
        callback_url: &str,
    ) -> RunnerResult<()> {
        self.request(
            "mcpSubmitOAuthCallbackUrl",
            json!({
                "subtype": "mcp_oauth_callback_url",
                "serverName": server,
                "callbackUrl": callback_url,
            }),
        )
        .await
        .map(drop)
    }

    /// `reconnectMcpServer`.
    pub async fn reconnect_mcp_server(&self, server: &str) -> RunnerResult<()> {
        self.request(
            "reconnectMcpServer",
            json!({ "subtype": "mcp_reconnect", "serverName": server }),
        )
        .await
        .map(drop)
    }

    /// `callMcpTool`: runs an MCP tool without a model turn and returns the server's raw
    /// `CallToolResult`.
    pub async fn call_mcp_tool(
        &self,
        tool: &str,
        arguments: &Map<String, Value>,
    ) -> RunnerResult<Value> {
        self.request(
            "callMcpTool",
            json!({
                "subtype": "mcp_call",
                "tool": tool,
                "arguments": arguments,
                "result_not_for_model": true,
            }),
        )
        .await
    }

    /// `listPermissionRules`.
    pub async fn list_permission_rules(&self) -> RunnerResult<Vec<ClaudePermissionRule>> {
        const METHOD: &str = "listPermissionRules";
        let reply = self
            .request(METHOD, json!({ "subtype": "list_permission_rules" }))
            .await?;
        let ClaudePermissionRules { state } = decode(METHOD, reply)?;
        // A settings file Claude couldn't parse was skipped, so its rules are missing from the
        // list.
        match state.errors.map_or(0, |errors| errors.len()) {
            0 => Ok(state.rules),
            skipped => Err(ClaudeAgentSdkQueryRunnerError::message(
                METHOD,
                format!("Claude skipped {skipped} settings file(s)"),
            )),
        }
    }

    /// `interrupt`.
    pub async fn interrupt(&self) -> RunnerResult<()> {
        self.request("interrupt", json!({ "subtype": "interrupt" }))
            .await?;
        self.log(|| json!({ "type": "query.interrupt" })).await;
        Ok(())
    }

    /// `close`: ends the messages and tells the CLI to exit.
    pub async fn close(&self) {
        let (done, closed) = oneshot::channel();
        let _ = self.commands.send(Command::Close(done));
        // An error is a query that is closed already.
        let _ = closed.await;
        self.log(|| json!({ "type": "query.close" })).await;
    }
}

fn decode<R: for<'de> Deserialize<'de>>(method: &'static str, reply: Value) -> RunnerResult<R> {
    serde_json::from_value(reply)
        .map_err(|error| ClaudeAgentSdkQueryRunnerError::message(method, error.to_string()))
}

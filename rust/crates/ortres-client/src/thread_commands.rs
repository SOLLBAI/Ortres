//! What the message box asks the server to do: send, stop, upload an attachment, find a file.
//! From `packages/client-runtime/src/operations/commands.ts` (`dispatchMessage`,
//! `resendAfterSocketLoss`, `interruptThreadTurn`) and `apps/web/src/lib/attachmentUploadQueue.ts`.

use crate::composer_dispatch::ComposerDispatchMode;
use crate::connection::{Connection, HttpError, Link, RpcError, Session};
use crate::supervisor::reducer::SupervisorConnectionPhase;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// `ORCHESTRATION_V2_WS_METHODS.dispatchCommand`
const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";
/// A frame that kills the socket must not loop.
const MAX_LOST_TRANSPORT_RESENDS: u32 = 2;
/// A live socket can still carry a command the host never answers.
const MESSAGE_DISPATCH_TIMEOUT: Duration = Duration::from_secs(60);
/// `UPLOAD_TIMEOUT_MS`
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CommandError {
    #[error("Not connected")]
    NotConnected,
    #[error("{host} did not confirm the message within 60 seconds.")]
    Unconfirmed { host: String },
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error(transparent)]
    Upload(#[from] HttpError),
    #[error("Upload could not start")]
    UploadNotStarted,
    /// The system gave no random bytes for the command's id.
    #[error("The command could not be created.")]
    Random,
}

/// `ChatAttachment`, already uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAttachment {
    pub id: String,
    pub is_image: bool,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: usize,
    /// `source: { _tag: "pasted-text" }`
    pub pasted_text: bool,
}

impl ChatAttachment {
    pub fn encode(&self) -> Value {
        let mut value = json!({
            "type": if self.is_image { "image" } else { "file" },
            "id": self.id,
            "name": self.name,
            "mimeType": self.mime_type,
            "sizeBytes": self.size_bytes,
        });
        if self.pasted_text {
            value["source"] = json!({"_tag": "pasted-text"});
        }
        value
    }
}

/// A message for an existing thread.
#[derive(Debug, Clone, PartialEq)]
pub struct StartTurn {
    pub thread_id: String,
    pub text: String,
    /// [`ChatAttachment::encode`]d.
    pub attachments: Vec<Value>,
    pub title_seed: String,
    /// The thread's `modelSelection`.
    pub model_selection: Value,
    pub mode: ComposerDispatchMode,
    /// The records the text refers to, each a `ComposerContextRecord`.
    pub context: Vec<Value>,
    /// Starts a provider session that does not see the earlier messages. Never steers.
    pub fresh_context: bool,
}

fn message_context(records: &[Value]) -> Value {
    json!({"version": 1, "records": records})
}

impl StartTurn {
    /// The `message.dispatch` command. A resend must carry the same ids.
    fn command(self, command_id: String, message_id: String) -> Value {
        let mut command = Map::new();
        let mut put = |key: &str, value: Value| command.insert(key.to_owned(), value);
        put("type", json!("message.dispatch"));
        put("commandId", json!(command_id));
        put("createdBy", json!("user"));
        put("creationSource", json!("web"));
        put("threadId", json!(self.thread_id));
        put("messageId", json!(message_id));
        put("text", json!(self.text));
        put("attachments", Value::Array(self.attachments));
        put("titleSeed", json!(self.title_seed));
        put("modelSelection", self.model_selection);
        let intent = match self.mode {
            ComposerDispatchMode::Auto => Some("auto"),
            ComposerDispatchMode::Steer => Some("steer"),
            ComposerDispatchMode::Restart => Some("restart"),
            ComposerDispatchMode::Queue => None,
        };
        if let Some(intent) = intent {
            put("deliveryIntent", json!(intent));
        }
        let mode = if intent.is_some() {
            "start_immediately"
        } else {
            "queue_after_active"
        };
        put("dispatchMode", json!({"type": mode}));
        if !self.context.is_empty() {
            put("context", message_context(&self.context));
        }
        if self.fresh_context {
            put("freshContext", json!(true));
        }
        Value::Object(command)
    }
}

/// How to end the running turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopTurn {
    /// For servers with the `threadStop` capability.
    Thread,
    Run(String),
}

/// What to do with a message that waits for its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedAction {
    /// `resumeThreadQueue`: start a turn with it.
    Start,
    /// `promoteQueuedRun`: send it into this running turn.
    Promote {
        target_run_id: String,
    },
    Cancel,
    /// Put it before that message, or at the end.
    Reorder {
        before_run_id: Option<String>,
    },
}

/// A rewritten queued message; the attachments replace all it had.
#[derive(Debug, Clone, PartialEq)]
pub struct EditQueued {
    pub thread_id: String,
    pub run_id: String,
    pub text: String,
    /// `ChatAttachment` values: those the message had and [`ChatAttachment::encode`]d new ones.
    pub attachments: Vec<Value>,
    pub context: Vec<Value>,
    /// `None` for a message that runs on the thread's selection.
    pub model_selection: Option<Value>,
}

impl EditQueued {
    fn command(self, command_id: &str) -> Value {
        let mut command = json!({
            "type": "queued-run.edit",
            "commandId": command_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "text": self.text,
            "attachments": self.attachments,
            "context": message_context(&self.context),
        });
        if let Some(selection) = self.model_selection {
            command["modelSelection"] = selection;
        }
        command
    }
}

/// What the user decided or answered. The server closes the request it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestResponse {
    /// `respondToThreadApproval`; the decision is a `ProviderApprovalDecision`.
    Approval {
        decision: String,
        feedback: Option<String>,
    },
    /// `respondToThreadUserInput`, both by question id. The attachments are
    /// [`ChatAttachment::encode`]d.
    Answers {
        answers: Map<String, Value>,
        attachments: Map<String, Value>,
    },
    /// `dismissThreadUserInput`: closes a question without an answer.
    Dismiss,
}

impl RequestResponse {
    fn command(self, command_id: &str, thread_id: &str, request_id: &str) -> Value {
        let kind = match self {
            Self::Dismiss => "thread.user-input.dismiss",
            _ => "runtime-request.respond",
        };
        let mut command = json!({
            "type": kind,
            "commandId": command_id,
            "threadId": thread_id,
            "requestId": request_id,
        });
        match self {
            Self::Approval { decision, feedback } => {
                command["decision"] = json!(decision);
                if let Some(feedback) = feedback {
                    command["feedback"] = json!(feedback);
                }
            }
            Self::Answers {
                answers,
                attachments,
            } => {
                command["answers"] = Value::Object(answers);
                if !attachments.is_empty() {
                    command["attachmentsByQuestionId"] = Value::Object(attachments);
                }
            }
            Self::Dismiss => {}
        }
        command
    }
}

fn queued_command(action: &QueuedAction, command_id: &str, thread_id: &str, run_id: &str) -> Value {
    let mut command = match action {
        QueuedAction::Start => json!({"type": "queued-run.start", "runId": run_id}),
        QueuedAction::Cancel => json!({"type": "queued-run.cancel", "runId": run_id}),
        QueuedAction::Promote { target_run_id } => json!({
            "type": "queued-message.promote-to-steer",
            "queuedRunId": run_id,
            "targetRunId": target_run_id,
        }),
        QueuedAction::Reorder { before_run_id } => json!({
            "type": "queued-run.reorder",
            "runId": run_id,
            "beforeRunId": before_run_id,
        }),
    };
    command["commandId"] = json!(command_id);
    command["threadId"] = json!(thread_id);
    command
}

/// A version 4 UUID, as `crypto.randomUUID()` makes.
pub fn uuid_v4() -> Result<String, CommandError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| CommandError::Random)?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let mut text = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text.push_str(&format!("{byte:02x}"));
    }
    Ok(text)
}

/// Sends commands over whichever session the connection currently has.
#[derive(Clone)]
pub struct ThreadCommands(Link);

impl ThreadCommands {
    pub fn new(connection: &Connection) -> Self {
        Self(connection.link())
    }

    fn session(&self) -> Result<Arc<Session>, CommandError> {
        self.0
            .session
            .borrow()
            .clone()
            .ok_or(CommandError::NotConnected)
    }

    /// Waits out a reconnect. `None` when the connection stopped trying.
    async fn session_after(&self, lost: &Arc<Session>) -> Option<Arc<Session>> {
        let mut link = self.0.clone();
        let replaced = link.session.wait_for(|session| {
            session
                .as_ref()
                .is_some_and(|session| !Arc::ptr_eq(session, lost))
        });
        let given_up = link.state.wait_for(|state| {
            matches!(
                state.phase,
                SupervisorConnectionPhase::Available | SupervisorConnectionPhase::Blocked
            )
        });
        tokio::select! {
            session = replaced => session.ok().and_then(|session| session.clone()),
            _ = given_up => None,
        }
    }

    pub async fn start_turn(&self, turn: StartTurn) -> Result<(), CommandError> {
        self.dispatch(turn.command(uuid_v4()?, uuid_v4()?)).await
    }

    pub async fn queued(
        &self,
        thread_id: &str,
        run_id: &str,
        action: &QueuedAction,
    ) -> Result<(), CommandError> {
        let command = queued_command(action, &uuid_v4()?, thread_id, run_id);
        self.dispatch(command).await
    }

    pub async fn edit_queued(&self, edit: EditQueued) -> Result<(), CommandError> {
        self.dispatch(edit.command(&uuid_v4()?)).await
    }

    pub async fn respond(
        &self,
        thread_id: &str,
        request_id: &str,
        response: RequestResponse,
    ) -> Result<(), CommandError> {
        let command = response.command(&uuid_v4()?, thread_id, request_id);
        self.dispatch(command).await
    }

    /// The socket can close after the server accepted a command but before it answered. The
    /// server answers a repeated command id from its receipt, so the same command goes again.
    async fn dispatch(&self, command: Value) -> Result<(), CommandError> {
        let mut session = self.session()?;
        let mut resends = 0;
        loop {
            let call = session.rpc().call(DISPATCH_COMMAND, command.clone());
            let error = match tokio::time::timeout(MESSAGE_DISPATCH_TIMEOUT, call).await {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(error)) => error,
                Err(_) => {
                    return Err(CommandError::Unconfirmed {
                        host: session.label().to_owned(),
                    });
                }
            };
            let lost = matches!(error, RpcError::Disconnected | RpcError::Interrupted);
            if !lost || resends >= MAX_LOST_TRANSPORT_RESENDS {
                return Err(error.into());
            }
            resends += 1;
            session = self.session_after(&session).await.ok_or(error)?;
        }
    }

    /// `interruptThreadTurn`
    pub async fn stop_turn(&self, thread_id: &str, stop: StopTurn) -> Result<(), CommandError> {
        let command_id = uuid_v4()?;
        let command = match stop {
            StopTurn::Thread => {
                json!({"type": "thread.stop", "commandId": command_id, "threadId": thread_id})
            }
            StopTurn::Run(run_id) => json!({
                "type": "run.interrupt",
                "commandId": command_id,
                "threadId": thread_id,
                "runId": run_id,
                "holdQueue": true,
            }),
        };
        self.session()?
            .rpc()
            .call(DISPATCH_COMMAND, command)
            .await?;
        Ok(())
    }

    /// Stores a file on the server and returns the id a message names it by. The server deletes
    /// uploads no message used.
    pub async fn upload(
        &self,
        is_image: bool,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, CommandError> {
        let session = self.session()?;
        let mut input = json!({"name": name, "mimeType": mime_type, "sizeBytes": bytes.len()});
        if !is_image {
            input["type"] = json!("file");
        }
        let issued = session
            .rpc()
            .call("attachments.createUploadUrl", input)
            .await?;
        let text = |key: &str| issued.get(key).and_then(Value::as_str);
        let (Some(id), Some(url)) = (text("attachmentId"), text("relativeUrl")) else {
            return Err(CommandError::UploadNotStarted);
        };
        session
            .http()
            .upload(url, mime_type, bytes, UPLOAD_TIMEOUT)
            .await?;
        Ok(id.to_owned())
    }

    async fn call(&self, method: &str, input: Value) -> Result<Value, CommandError> {
        Ok(self.session()?.rpc().call(method, input).await?)
    }

    /// `server.refreshProviders`: looks for the provider's skills and commands in a folder.
    pub async fn refresh_provider(
        &self,
        instance_id: &str,
        cwd: &str,
    ) -> Result<Value, CommandError> {
        let input = json!({"instanceId": instance_id, "cwd": cwd});
        self.call("server.refreshProviders", input).await
    }

    /// `pullRequests.list` of one project; without a query, the most recent.
    pub async fn list_pull_requests(
        &self,
        project_id: &str,
        query: Option<&str>,
        limit: u32,
    ) -> Result<Value, CommandError> {
        let mut input = json!({"state": "all", "projectId": project_id, "limit": limit});
        if let Some(query) = query {
            input["query"] = json!(query);
        }
        self.call("pullRequests.list", input).await
    }

    /// `pullRequests.detail`
    pub async fn pull_request(
        &self,
        project_id: &str,
        repository: &str,
        number: u64,
    ) -> Result<Value, CommandError> {
        let input = json!({"projectId": project_id, "repository": repository, "number": number});
        self.call("pullRequests.detail", input).await
    }

    /// `projects.searchEntries`
    pub async fn search_entries(
        &self,
        cwd: &str,
        query: &str,
        limit: u32,
    ) -> Result<Value, CommandError> {
        let input = json!({"cwd": cwd, "query": query, "limit": limit});
        self.call("projects.searchEntries", input).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn turn(mode: ComposerDispatchMode) -> Value {
        StartTurn {
            thread_id: "t".to_owned(),
            text: "chào".to_owned(),
            attachments: vec![
                ChatAttachment {
                    id: "a".to_owned(),
                    is_image: false,
                    name: "pasted-text.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    size_bytes: 3,
                    pasted_text: true,
                }
                .encode(),
            ],
            title_seed: "chào".to_owned(),
            model_selection: json!({"instanceId": "devReplay", "model": "showcase"}),
            mode,
            context: Vec::new(),
            fresh_context: false,
        }
        .command("c".to_owned(), "m".to_owned())
    }

    #[test]
    fn encodes_the_command_the_web_app_sends() {
        assert_eq!(
            turn(ComposerDispatchMode::Auto),
            json!({
                "type": "message.dispatch",
                "commandId": "c",
                "createdBy": "user",
                "creationSource": "web",
                "threadId": "t",
                "messageId": "m",
                "text": "chào",
                "attachments": [{"type": "file", "id": "a", "name": "pasted-text.txt",
                    "mimeType": "text/plain", "sizeBytes": 3, "source": {"_tag": "pasted-text"}}],
                "titleSeed": "chào",
                "modelSelection": {"instanceId": "devReplay", "model": "showcase"},
                "deliveryIntent": "auto",
                "dispatchMode": {"type": "start_immediately"},
            })
        );
        assert_eq!(turn(ComposerDispatchMode::Steer)["deliveryIntent"], "steer");
        let queued = turn(ComposerDispatchMode::Queue);
        assert_eq!(queued.get("deliveryIntent"), None);
        assert_eq!(queued["dispatchMode"]["type"], "queue_after_active");
    }

    #[test]
    fn encodes_context_and_a_fresh_session() {
        let turn = StartTurn {
            thread_id: "t".to_owned(),
            text: "x".to_owned(),
            attachments: Vec::new(),
            title_seed: "x".to_owned(),
            model_selection: json!({}),
            mode: ComposerDispatchMode::Queue,
            context: vec![json!({"contextId": "a"})],
            fresh_context: true,
        };
        let command = turn.command("c".to_owned(), "m".to_owned());
        assert_eq!(command["freshContext"], true);
        assert_eq!(
            command["context"],
            json!({"version": 1, "records": [{"contextId": "a"}]})
        );
    }

    #[test]
    fn encodes_what_happens_to_a_queued_message() {
        let command = |action| queued_command(&action, "c", "t", "r");
        assert_eq!(
            command(QueuedAction::Start),
            json!({"type": "queued-run.start", "runId": "r", "commandId": "c", "threadId": "t"})
        );
        assert_eq!(command(QueuedAction::Cancel)["type"], "queued-run.cancel");
        assert_eq!(
            command(QueuedAction::Reorder {
                before_run_id: None
            }),
            json!({"type": "queued-run.reorder", "runId": "r", "beforeRunId": null,
                "commandId": "c", "threadId": "t"})
        );
        let promote = QueuedAction::Promote {
            target_run_id: "active".to_owned(),
        };
        assert_eq!(
            command(promote),
            json!({"type": "queued-message.promote-to-steer", "queuedRunId": "r",
                "targetRunId": "active", "commandId": "c", "threadId": "t"})
        );
        let edit = EditQueued {
            thread_id: "t".to_owned(),
            run_id: "r".to_owned(),
            text: "new".to_owned(),
            attachments: vec![json!({"id": "a"})],
            context: Vec::new(),
            model_selection: None,
        };
        assert_eq!(
            edit.command("c"),
            json!({"type": "queued-run.edit", "commandId": "c", "threadId": "t", "runId": "r",
                "text": "new", "attachments": [{"id": "a"}],
                "context": {"version": 1, "records": []}})
        );
    }

    #[test]
    fn encodes_decisions_and_answers() {
        let command = |response: RequestResponse| response.command("c", "t", "q");
        let approval = |feedback| {
            command(RequestResponse::Approval {
                decision: "decline".to_owned(),
                feedback,
            })
        };
        assert_eq!(
            approval(None),
            json!({"type": "runtime-request.respond", "commandId": "c", "threadId": "t",
                "requestId": "q", "decision": "decline"})
        );
        assert_eq!(approval(Some("safer".to_owned()))["feedback"], "safer");
        let map = |value: Value| value.as_object().cloned().unwrap();
        let answers = |attachments| {
            command(RequestResponse::Answers {
                answers: map(json!({"scope": ["a", "b"], "why": "vì"})),
                attachments: map(attachments),
            })
        };
        assert_eq!(
            answers(json!({})),
            json!({"type": "runtime-request.respond", "commandId": "c", "threadId": "t",
                "requestId": "q", "answers": {"scope": ["a", "b"], "why": "vì"}})
        );
        assert_eq!(
            answers(json!({"why": [{"id": "f"}]}))["attachmentsByQuestionId"],
            json!({"why": [{"id": "f"}]})
        );
        assert_eq!(
            command(RequestResponse::Dismiss),
            json!({"type": "thread.user-input.dismiss", "commandId": "c", "threadId": "t",
                "requestId": "q"})
        );
    }

    #[test]
    fn makes_version_4_uuids() {
        let (first, second) = (uuid_v4().unwrap(), uuid_v4().unwrap());
        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'4');
        assert!(matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }
}

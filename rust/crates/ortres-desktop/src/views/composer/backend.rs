//! What the composer asks of the server. A trait, so tests can press real keys without one.

use std::sync::{Arc, mpsc};

use eframe::egui;
use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::connection::HttpError;
use ortres_client::thread_commands::{
    ChatAttachment, CommandError, EditQueued, QueuedAction, RequestResponse, StartTurn, StopTurn,
    ThreadCommands,
};
use serde_json::{Map, Value};

use super::attachments::Prepared;
use super::draft::{DraftAttachment, Notice};
use super::menu::{Catalog, Entry, ListTarget, NumberTarget, SearchTarget};
use crate::server::Server;

/// `COMPOSER_PATH_SEARCH_LIMIT`
const PATH_SEARCH_LIMIT: u32 = 80;
/// `COMPOSER_PULL_REQUEST_LIST_LIMIT`
const PULL_REQUEST_LIST_LIMIT: u32 = 99;

/// The `ProviderApprovalDecision` a message gives instead of the user.
pub const DECLINE: &str = "decline";

/// `(environment id, thread id)`
pub type DraftKey = (String, String);

pub enum Reply {
    Sent {
        key: DraftKey,
        result: Result<(), CommandError>,
    },
    Prepared {
        key: DraftKey,
        id: u64,
        result: Result<Prepared, Notice>,
    },
    Stopped {
        key: DraftKey,
        result: Result<(), CommandError>,
    },
    Found {
        target: SearchTarget,
        result: Result<Vec<Entry>, CommandError>,
    },
    /// The answer to a scan for skills and commands asked for at `requested_at`.
    Scanned {
        catalog: Catalog,
        requested_at: i64,
        result: Result<Value, CommandError>,
    },
    PullRequests {
        target: ListTarget,
        result: Result<Value, CommandError>,
    },
    PullRequest {
        target: NumberTarget,
        result: Result<Value, CommandError>,
    },
    /// A queued message was sent on or removed.
    Queued {
        key: DraftKey,
        run_id: String,
        action: QueuedAction,
        result: Result<(), CommandError>,
    },
    /// `key` is the edit's.
    Edited {
        key: DraftKey,
        result: Result<(), CommandError>,
    },
    /// A decision, an answer or a dismissal reached the server or not.
    Responded {
        key: DraftKey,
        request_id: String,
        kind: ResponseKind,
        result: Result<(), CommandError>,
    },
    /// The approvals a message replaces were declined.
    Declined {
        key: DraftKey,
        result: Result<(), CommandError>,
    },
}

/// Hands results from background work to the next frame.
#[derive(Clone)]
pub struct Mailbox {
    pub sender: mpsc::Sender<Reply>,
    pub ctx: egui::Context,
}

impl Mailbox {
    pub fn post(&self, reply: Reply) {
        // The receiver is gone only when the window is.
        let _ = self.sender.send(reply);
        self.ctx.request_repaint();
    }
}

pub struct Submission {
    pub key: DraftKey,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    pub title_seed: String,
    pub model_selection: Value,
    pub mode: ComposerDispatchMode,
    pub context: Vec<Value>,
    pub fresh_context: bool,
}

/// A queued message as the user rewrote it.
pub struct EditSubmission {
    /// The draft of the edit.
    pub key: DraftKey,
    pub thread_id: String,
    pub run_id: String,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    pub context: Vec<Value>,
    pub model_selection: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseKind {
    Approval,
    Answers,
    Dismiss,
}

/// What the user decided or answered.
#[derive(Clone)]
pub enum Response {
    Approval {
        decision: String,
        feedback: Option<String>,
    },
    Answers {
        answers: Map<String, Value>,
        /// By question id.
        attachments: Vec<(String, Vec<DraftAttachment>)>,
    },
    Dismiss,
}

impl Response {
    pub fn kind(&self) -> ResponseKind {
        match self {
            Self::Approval { .. } => ResponseKind::Approval,
            Self::Answers { .. } => ResponseKind::Answers,
            Self::Dismiss => ResponseKind::Dismiss,
        }
    }
}

pub trait Backend {
    fn is_connected(&self) -> bool;
    /// Whether paths dropped on the window exist on the server.
    fn is_local(&self) -> bool;
    fn config(&self) -> Option<Arc<Value>>;
    fn send(&self, submission: Submission, mailbox: Mailbox);
    fn stop(&self, key: DraftKey, stop: StopTurn, mailbox: Mailbox);
    fn search(&self, target: SearchTarget, mailbox: Mailbox);
    fn scan(&self, catalog: Catalog, requested_at: i64, mailbox: Mailbox);
    fn list_pull_requests(&self, target: ListTarget, mailbox: Mailbox);
    fn pull_request(&self, target: NumberTarget, mailbox: Mailbox);
    fn queued(&self, key: DraftKey, run_id: String, action: QueuedAction, mailbox: Mailbox);
    fn save_edit(&self, edit: EditSubmission, mailbox: Mailbox);
    /// `key` is the thread's.
    fn respond(&self, key: DraftKey, request_id: String, response: Response, mailbox: Mailbox);
    /// Declines all of them, one after the other.
    fn decline(&self, key: DraftKey, request_ids: Vec<String>, mailbox: Mailbox);
    fn run_blocking(&self, work: Box<dyn FnOnce() + Send>);
}

/// Uploads what the server does not have yet.
async fn upload_all(
    commands: &ThreadCommands,
    held: Vec<DraftAttachment>,
) -> Result<Vec<Value>, CommandError> {
    let mut attachments = Vec::with_capacity(held.len());
    for held in held {
        if let Some(stored) = held.stored {
            attachments.push(stored);
            continue;
        }
        let id = commands
            .upload(
                held.is_image,
                &held.name,
                &held.mime_type,
                held.bytes.to_vec(),
            )
            .await?;
        let attachment = ChatAttachment {
            id,
            is_image: held.is_image,
            size_bytes: held.bytes.len(),
            name: held.name,
            mime_type: held.mime_type,
            pasted_text: held.pasted_text,
        };
        attachments.push(attachment.encode());
    }
    Ok(attachments)
}

async fn save(commands: &ThreadCommands, edit: EditSubmission) -> Result<(), CommandError> {
    let edit = EditQueued {
        thread_id: edit.thread_id,
        run_id: edit.run_id,
        text: edit.text,
        attachments: upload_all(commands, edit.attachments).await?,
        context: edit.context,
        model_selection: edit.model_selection,
    };
    commands.edit_queued(edit).await
}

async fn deliver(commands: &ThreadCommands, submission: Submission) -> Result<(), CommandError> {
    let attachments = upload_all(commands, submission.attachments).await?;
    let turn = StartTurn {
        thread_id: submission.key.1,
        text: submission.text,
        attachments,
        title_seed: submission.title_seed,
        model_selection: submission.model_selection,
        mode: submission.mode,
        context: submission.context,
        fresh_context: submission.fresh_context,
    };
    commands.start_turn(turn).await
}

async fn respond(
    commands: &ThreadCommands,
    thread_id: &str,
    request_id: &str,
    response: Response,
) -> Result<(), CommandError> {
    let response = match response {
        Response::Approval { decision, feedback } => {
            RequestResponse::Approval { decision, feedback }
        }
        Response::Answers {
            answers,
            attachments: held,
        } => {
            let mut attachments = Map::new();
            for (question_id, files) in held {
                let files = upload_all(commands, files).await?;
                attachments.insert(question_id, Value::Array(files));
            }
            RequestResponse::Answers {
                answers,
                attachments,
            }
        }
        Response::Dismiss => RequestResponse::Dismiss,
    };
    commands.respond(thread_id, request_id, response).await
}

async fn decline(
    commands: &ThreadCommands,
    thread_id: &str,
    request_ids: Vec<String>,
) -> Result<(), CommandError> {
    for request_id in request_ids {
        let decline = Response::Approval {
            decision: DECLINE.to_owned(),
            feedback: None,
        };
        respond(commands, thread_id, &request_id, decline).await?;
    }
    Ok(())
}

impl Backend for Server {
    fn is_connected(&self) -> bool {
        self.connection.session().is_some()
    }

    fn is_local(&self) -> bool {
        self.connection.is_loopback()
    }

    fn config(&self) -> Option<Arc<Value>> {
        self.connection.session()?.server_config()
    }

    fn send(&self, submission: Submission, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let key = submission.key.clone();
            let result = deliver(&commands, submission).await;
            mailbox.post(Reply::Sent { key, result });
        });
    }

    fn stop(&self, key: DraftKey, stop: StopTurn, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let result = commands.stop_turn(&key.1, stop).await;
            mailbox.post(Reply::Stopped { key, result });
        });
    }

    fn search(&self, target: SearchTarget, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let found = commands
                .search_entries(&target.cwd, &target.query, PATH_SEARCH_LIMIT)
                .await;
            let result = found.map(|value| Entry::read_all(&value));
            mailbox.post(Reply::Found { target, result });
        });
    }

    fn scan(&self, catalog: Catalog, requested_at: i64, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let result = commands
                .refresh_provider(&catalog.instance_id, &catalog.cwd)
                .await;
            mailbox.post(Reply::Scanned {
                catalog,
                requested_at,
                result,
            });
        });
    }

    fn list_pull_requests(&self, target: ListTarget, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let query = target.query.as_deref();
            let result = commands
                .list_pull_requests(&target.project_id, query, PULL_REQUEST_LIST_LIMIT)
                .await;
            mailbox.post(Reply::PullRequests { target, result });
        });
    }

    fn pull_request(&self, target: NumberTarget, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let result = commands
                .pull_request(&target.project_id, &target.repository, target.number)
                .await;
            mailbox.post(Reply::PullRequest { target, result });
        });
    }

    fn queued(&self, key: DraftKey, run_id: String, action: QueuedAction, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let result = commands.queued(&key.1, &run_id, &action).await;
            mailbox.post(Reply::Queued {
                key,
                run_id,
                action,
                result,
            });
        });
    }

    fn save_edit(&self, edit: EditSubmission, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let key = edit.key.clone();
            let result = save(&commands, edit).await;
            mailbox.post(Reply::Edited { key, result });
        });
    }

    fn respond(&self, key: DraftKey, request_id: String, response: Response, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let kind = response.kind();
            let result = respond(&commands, &key.1, &request_id, response).await;
            mailbox.post(Reply::Responded {
                key,
                request_id,
                kind,
                result,
            });
        });
    }

    fn decline(&self, key: DraftKey, request_ids: Vec<String>, mailbox: Mailbox) {
        let commands = ThreadCommands::new(&self.connection);
        self.runtime().spawn(async move {
            let result = decline(&commands, &key.1, request_ids).await;
            mailbox.post(Reply::Declined { key, result });
        });
    }

    fn run_blocking(&self, work: Box<dyn FnOnce() + Send>) {
        self.runtime().spawn_blocking(work);
    }
}

pub fn not_connected() -> Notice {
    Notice::error("Not connected: message not sent")
        .then("Reconnecting to the environment. Try again once it is connected.")
}

/// Why a message did not go out, in the web app's words.
pub fn send_failure(error: CommandError) -> Notice {
    match error {
        CommandError::NotConnected => not_connected(),
        CommandError::Unconfirmed { host } => {
            Notice::error("{host} did not confirm the message within 60 seconds.").var("host", host)
        }
        CommandError::Upload(HttpError::UndeclaredStatus { status, .. }) => {
            Notice::error("Upload rejected ({status})").var("status", status.to_string())
        }
        CommandError::Upload(HttpError::Timeout { .. }) => Notice::error("Upload timed out"),
        CommandError::Upload(_) => Notice::error("Upload failed"),
        other => Notice::error(other.to_string()),
    }
}

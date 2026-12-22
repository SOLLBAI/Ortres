//! What the composer asks of the server. A trait, so tests can press real keys without one.

use std::sync::{Arc, mpsc};

use eframe::egui;
use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::connection::HttpError;
use ortres_client::thread_commands::{
    ChatAttachment, CommandError, StartTurn, StopTurn, ThreadCommands,
};
use serde_json::Value;

use super::attachments::Prepared;
use super::draft::{DraftAttachment, Notice};
use super::menu::{Entry, SearchTarget};
use crate::server::Server;

/// `COMPOSER_PATH_SEARCH_LIMIT`
const PATH_SEARCH_LIMIT: u32 = 80;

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
}

pub trait Backend {
    fn is_connected(&self) -> bool;
    /// Whether paths dropped on the window exist on the server.
    fn is_local(&self) -> bool;
    fn config(&self) -> Option<Arc<Value>>;
    fn send(&self, submission: Submission, mailbox: Mailbox);
    fn stop(&self, key: DraftKey, stop: StopTurn, mailbox: Mailbox);
    fn search(&self, target: SearchTarget, mailbox: Mailbox);
    fn run_blocking(&self, work: Box<dyn FnOnce() + Send>);
}

async fn deliver(commands: &ThreadCommands, submission: Submission) -> Result<(), CommandError> {
    let mut attachments = Vec::with_capacity(submission.attachments.len());
    for held in submission.attachments {
        let id = commands
            .upload(
                held.is_image,
                &held.name,
                &held.mime_type,
                held.bytes.to_vec(),
            )
            .await?;
        attachments.push(ChatAttachment {
            id,
            is_image: held.is_image,
            size_bytes: held.bytes.len(),
            name: held.name,
            mime_type: held.mime_type,
            pasted_text: held.pasted_text,
        });
    }
    let turn = StartTurn {
        thread_id: submission.key.1,
        text: submission.text,
        attachments,
        title_seed: submission.title_seed,
        model_selection: submission.model_selection,
        mode: submission.mode,
    };
    commands.start_turn(turn).await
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

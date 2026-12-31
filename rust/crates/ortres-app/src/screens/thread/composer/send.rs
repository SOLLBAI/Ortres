//! What the message box asks of the server.

use std::future::Future;
use std::sync::Arc;

use gpui_kit::*;
use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::connection::{HttpError, RpcError};
use ortres_client::thread_commands::{
    ChatAttachment, CommandError, StartTurn, ThreadCommands, uuid_v4,
};
use serde_json::{Map, Value, json};

use super::draft::{DraftAttachment, Notice};
use super::state::Composer;
use super::strings as copy;
use crate::data::{Data, DataError};
use crate::live;
use crate::screens::thread::page::NewThread;

pub const DISPATCH: &str = "orchestration.dispatchCommand";
const LAUNCH: &str = "orchestration.launchThread";

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error("{0}")]
    Refused(&'static str),
}

impl SendError {
    /// Why a message did not go out, in the web app's words.
    pub fn notice(&self) -> Notice {
        match self {
            Self::Data(
                DataError::NotConnected
                | DataError::NoActiveEnvironment
                | DataError::Rpc {
                    error: RpcError::Disconnected,
                    ..
                },
            )
            | Self::Command(CommandError::NotConnected) => not_connected(),
            Self::Data(DataError::PermissionRequired { .. } | DataError::Authorization { .. }) => {
                Notice::error(copy::CANNOT_CHANGE_THREADS)
            }
            Self::Command(CommandError::Upload(HttpError::UndeclaredStatus { status, .. })) => {
                Notice::error(format!("Upload rejected ({status})"))
            }
            Self::Command(CommandError::Upload(HttpError::Timeout { .. })) => {
                Notice::error(copy::UPLOAD_TIMED_OUT)
            }
            Self::Command(CommandError::Upload(_)) => Notice::error(copy::UPLOAD_FAILED),
            other => Notice::error(other.to_string()),
        }
    }
}

pub fn not_connected() -> Notice {
    Notice::error(copy::NOT_SENT).detail(copy::RECONNECTING)
}

/// Uploads what the server does not have yet.
pub async fn upload_all(
    commands: &ThreadCommands,
    held: Vec<DraftAttachment>,
) -> Result<Vec<Value>, CommandError> {
    let mut attachments = Vec::with_capacity(held.len());
    for held in held {
        if let Some(stored) = held.stored {
            attachments.push(stored);
            continue;
        }
        let bytes = held.bytes.to_vec();
        let id = commands
            .upload(held.is_image, &held.name, &held.mime_type, bytes)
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

/// A message for a thread that exists.
pub struct Message {
    pub thread_id: String,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    pub title_seed: String,
    pub model_selection: Value,
    pub mode: ComposerDispatchMode,
    pub context: Vec<Value>,
    pub fresh_context: bool,
}

pub async fn deliver(data: Arc<Data>, message: Message) -> Result<(), SendError> {
    let commands = data.thread_commands()?;
    let turn = StartTurn {
        thread_id: message.thread_id,
        attachments: upload_all(&commands, message.attachments).await?,
        text: message.text,
        title_seed: message.title_seed,
        model_selection: message.model_selection,
        mode: message.mode,
        context: message.context,
        fresh_context: message.fresh_context,
    };
    Ok(commands.start_turn(turn).await?)
}

/// Where a new thread works.
#[derive(Clone)]
pub enum Workspace {
    /// The project's own folder.
    Local,
    /// A new worktree from the default branch of `cwd`.
    Worktree {
        cwd: String,
        from_origin: bool,
        repositories: Option<Vec<String>>,
    },
    /// What the branch bar says, in the server's shape.
    Chosen(Value),
}

fn repository_list(paths: &[String]) -> Value {
    paths.iter().map(|path| json!({ "path": path })).collect()
}

/// The `workspaceStrategy` of what the branch bar holds, as `startThreadTurn` builds it. `None`
/// while the bar has not settled, or has no base branch for its new worktree yet.
pub fn chosen_workspace(new_thread: &NewThread) -> Option<Value> {
    let with_branch = |mut strategy: Value| {
        if let Some(branch) = &new_thread.branch {
            strategy["branch"] = json!(branch);
        }
        strategy
    };
    if let Some(path) = &new_thread.worktree_path {
        let strategy = json!({ "type": "existing_worktree", "worktreePath": path });
        return Some(with_branch(strategy));
    }
    if !new_thread.new_worktree? {
        return Some(with_branch(json!({ "type": "root" })));
    }
    let base = new_thread.branch.as_ref()?;
    let mut strategy = json!({ "type": "worktree", "baseRef": base });
    if new_thread.start_from_origin {
        strategy["startFromOrigin"] = json!(true);
    }
    if let Some(repositories) = &new_thread.repositories {
        strategy["repositories"] = repository_list(repositories);
    }
    Some(strategy)
}

/// The first message of a new thread.
pub struct Launch {
    /// The same one when the message is sent again, so that a lost answer cannot make two.
    pub thread_id: String,
    pub project_id: String,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    pub title_seed: String,
    pub model_selection: Value,
    pub runtime_mode: String,
    pub context: Vec<Value>,
    pub workspace: Workspace,
    /// The agent profile the thread starts as; fixed once the thread exists.
    pub profile: Option<Value>,
}

/// `resolveDefaultWorktreeBaseBranch`
fn base_branch(refs: &Value) -> Option<&str> {
    let refs = refs.get("refs")?.as_array()?;
    let marked = |key: &str| refs.iter().find(|name| name.get(key) == Some(&json!(true)));
    marked("isDefault")
        .or(marked("current"))?
        .get("name")?
        .as_str()
}

pub(super) async fn strategy(data: &Data, workspace: Workspace) -> Result<Value, SendError> {
    let (cwd, from_origin, repositories) = match workspace {
        Workspace::Local => return Ok(json!({ "type": "root" })),
        Workspace::Chosen(strategy) => return Ok(strategy),
        Workspace::Worktree {
            cwd,
            from_origin,
            repositories,
        } => (cwd, from_origin, repositories),
    };
    let refs = data
        .call(None, "vcs.listRefs", json!({ "cwd": cwd }))
        .await?;
    if refs.get("isRepo") == Some(&json!(false)) {
        return Ok(json!({ "type": "root" }));
    }
    let base = base_branch(&refs).ok_or(SendError::Refused(copy::NO_BASE_BRANCH))?;
    let mut strategy = json!({ "type": "worktree", "baseRef": base });
    if from_origin {
        strategy["startFromOrigin"] = json!(true);
    }
    if let Some(repositories) = repositories {
        strategy["repositories"] = repository_list(&repositories);
    }
    Ok(strategy)
}

pub async fn launch(data: Arc<Data>, launch: Launch) -> Result<(), SendError> {
    let workspace = strategy(&data, launch.workspace).await?;
    let attachments = if launch.attachments.is_empty() {
        Vec::new()
    } else {
        upload_all(&data.thread_commands()?, launch.attachments).await?
    };
    let mut message = Map::new();
    message.insert("messageId".into(), json!(uuid_v4()?));
    message.insert("text".into(), json!(launch.text));
    message.insert("attachments".into(), Value::Array(attachments));
    if !launch.context.is_empty() {
        let context = json!({ "version": 1, "records": launch.context });
        message.insert("context".into(), context);
    }
    let mut payload = json!({
        "commandId": uuid_v4()?,
        "creationSource": "web",
        "threadId": launch.thread_id,
        "projectId": launch.project_id,
        "title": launch.title_seed,
        "generateTitle": true,
        "modelSelection": launch.model_selection,
        "runtimeMode": launch.runtime_mode,
        "interactionMode": "default",
        "workspaceStrategy": workspace,
        "initialMessage": message,
    });
    if let Some(profile) = launch.profile {
        payload["agentProfileId"] = profile["id"].clone();
        if let Some(mode) = profile["interactionMode"].as_str() {
            payload["interactionMode"] = json!(mode);
        }
    }
    data.call(None, LAUNCH, payload).await?;
    Ok(())
}

impl Composer {
    /// Runs `work` against the server and `done` in the composer's window.
    pub fn ask<T, F>(
        &self,
        cx: &mut Context<Self>,
        work: impl FnOnce(Arc<Data>) -> F,
        done: impl FnOnce(&mut Self, Result<T, SendError>, &mut Window, &mut Context<Self>) + 'static,
    ) where
        T: Send + 'static,
        F: Future<Output = Result<T, SendError>> + Send + 'static,
    {
        live::run(
            cx,
            |data| {
                let work = work(data);
                async move { Ok(work.await) }
            },
            move |this: &mut Self, result, cx| {
                let result = result.unwrap_or_else(|error| Err(error.into()));
                this.in_window(cx, move |this, window, cx| done(this, result, window, cx));
            },
        );
    }

    /// One command of the thread, such as `thread.runtime-mode.set`.
    pub fn command(
        &self,
        cx: &mut Context<Self>,
        kind: &'static str,
        fields: Value,
        done: impl FnOnce(&mut Self, Result<Value, SendError>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let thread_id = self.thread_id().map(str::to_owned);
        self.ask(
            cx,
            move |data| async move {
                let mut command = json!({
                    "type": kind,
                    "commandId": uuid_v4()?,
                    "threadId": thread_id,
                });
                if let (Some(command), Value::Object(fields)) = (command.as_object_mut(), fields) {
                    command.extend(fields);
                }
                Ok(data.call(None, DISPATCH, command).await?)
            },
            done,
        );
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn bar(new_worktree: Option<bool>, branch: Option<&str>) -> NewThread {
        NewThread {
            new_worktree,
            branch: branch.map(str::to_owned),
            ..NewThread::default()
        }
    }

    #[test]
    fn a_new_worktree_takes_the_base_origin_and_repositories_of_the_bar() {
        let plain = bar(Some(true), Some("dev"));
        assert_eq!(
            chosen_workspace(&plain),
            Some(json!({ "type": "worktree", "baseRef": "dev" }))
        );
        let chosen = NewThread {
            start_from_origin: true,
            repositories: Some(vec!["api".to_owned()]),
            ..plain
        };
        assert_eq!(
            chosen_workspace(&chosen),
            Some(json!({
                "type": "worktree",
                "baseRef": "dev",
                "startFromOrigin": true,
                "repositories": [{ "path": "api" }],
            }))
        );
    }

    #[test]
    fn a_picked_folder_is_an_existing_worktree() {
        let chosen = NewThread {
            worktree_path: Some("/w/a".to_owned()),
            ..bar(Some(false), Some("a"))
        };
        assert_eq!(
            chosen_workspace(&chosen),
            Some(json!({ "type": "existing_worktree", "worktreePath": "/w/a", "branch": "a" }))
        );
    }

    #[test]
    fn the_project_folder_is_the_root_with_its_branch() {
        assert_eq!(
            chosen_workspace(&bar(Some(false), Some("main"))),
            Some(json!({ "type": "root", "branch": "main" }))
        );
        assert_eq!(
            chosen_workspace(&bar(Some(false), None)),
            Some(json!({ "type": "root" }))
        );
    }

    #[test]
    fn an_unsettled_bar_decides_nothing() {
        assert_eq!(chosen_workspace(&bar(None, Some("main"))), None);
        assert_eq!(chosen_workspace(&bar(Some(true), None)), None);
    }

    #[test]
    fn a_worktree_starts_from_the_default_branch_or_the_checked_out_one() {
        let refs = json!({ "refs": [
            { "name": "feature", "current": true, "isDefault": false },
            { "name": "main", "current": false, "isDefault": true },
        ] });
        assert_eq!(base_branch(&refs), Some("main"));
        let refs = json!({ "refs": [{ "name": "feature", "current": true }] });
        assert_eq!(base_branch(&refs), Some("feature"));
        assert_eq!(base_branch(&json!({ "refs": [] })), None);
    }
}

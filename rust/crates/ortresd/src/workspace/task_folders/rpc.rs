//! What `ws.ts` answers with a task folder: `workspace.addTaskFolderRepository`, and the parts of
//! `vcs.createWorktree` and `vcs.removeWorktree` that come before a single worktree.

use std::sync::Arc;

use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::TaskFolderService;
use super::types::{AddRepository, ProjectCommandsNow, ProjectFolderWorktree};
use crate::layout_command_approvals::TaskFolderError;
use crate::list_refs::trim_ascii;
use crate::vcs_branch::VcsState;
use crate::vcs_write::{WriteLease, WriteLock, refresh_status_after, refresh_status_after_removal};
use crate::workspace::restore_missing_worktree::ProjectCommands;

const OPERATE_SCOPES: [&str; 2] = ["orchestration:operate", "terminal:operate"];

/// A project's layout command is its owner's code: only a session that may already run commands on
/// the host has it run from a worktree request.
pub fn project_commands_for_session(scopes: &[String]) -> ProjectCommands {
    if (scopes.iter()).any(|scope| OPERATE_SCOPES.contains(&scope.as_str())) {
        ProjectCommands::Permitted
    } else {
        ProjectCommands::RequestNotPermitted
    }
}

/// A `TrimmedNonEmptyString`.
fn text(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// A `GitRefName`.
fn ref_name(value: &Value) -> Option<String> {
    let name = trim_ascii(value.as_str()?);
    (!name.is_empty()).then(|| name.to_owned())
}

impl ProjectFolderWorktree {
    /// `VcsCreateWorktreeInput`. `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        let optional = |key: &str| match payload.get(key) {
            None => Some(None),
            Some(value) => ref_name(value).map(Some),
        };
        Some(Self {
            cwd: text(payload.get("cwd")?)?,
            ref_name: ref_name(payload.get("refName")?)?,
            new_ref_name: optional("newRefName")?,
            base_ref_name: optional("baseRefName")?,
            path: match payload.get("path")? {
                Value::Null => None,
                path => Some(text(path)?),
            },
        })
    }
}

/// `VcsRemoveWorktreeInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveWorktree {
    pub cwd: String,
    pub path: String,
    pub force: bool,
}

impl RemoveWorktree {
    /// `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            cwd: text(payload.get("cwd")?)?,
            path: text(payload.get("path")?)?,
            force: match payload.get("force") {
                None => false,
                Some(force) => force.as_bool()?,
            },
        })
    }
}

impl AddRepository {
    /// `WorkspaceAddTaskFolderRepositoryInput`. `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            thread_id: text(payload.get("threadId")?)?,
            repository_path: text(payload.get("repositoryPath")?)?,
            start_from_origin: None,
        })
    }
}

fn git_command_error(
    operation: &str,
    command: &str,
    cwd: &str,
    error: &TaskFolderError,
) -> Failure {
    Failure::Fail(json!({
        "_tag": "GitCommandError",
        "operation": operation,
        "command": command,
        "cwd": cwd,
        "detail": error.detail,
    }))
}

/// `None` when the request stays a single worktree. A project that tracks repositories gets a task
/// folder, as its new worktree threads do.
pub async fn create_worktree(
    vcs: &Arc<VcsState>,
    service: &Arc<TaskFolderService>,
    input: &ProjectFolderWorktree,
    project_commands: ProjectCommandsNow,
) -> Result<Option<Value>, Failure> {
    let created = service.create_for_project_folder(input, project_commands);
    let created = created.await.map_err(|error| {
        git_command_error("TaskFolders.create", "git worktree add", &input.cwd, &error)
    })?;
    Ok(created.map(|worktree| {
        refresh_status_after(vcs, &input.cwd);
        json!({ "worktree": { "path": worktree.path, "refName": worktree.ref_name } })
    }))
}

/// Whether the worktree was a task folder, which is then gone with its repositories' worktrees.
pub async fn remove_worktree(
    vcs: &Arc<VcsState>,
    service: &Arc<TaskFolderService>,
    input: &RemoveWorktree,
    project_commands: ProjectCommandsNow,
) -> Result<bool, Failure> {
    let removed = service.remove_if_task_folder(&input.path, input.force, project_commands);
    let removed = removed.await.map_err(|error| {
        git_command_error(
            "TaskFolders.remove",
            "git worktree remove",
            &input.cwd,
            &error,
        )
    })?;
    if removed {
        refresh_status_after_removal(vcs, &input.cwd, &input.path);
    }
    Ok(removed)
}

/// Node refreshes no status after it.
pub async fn add_task_folder_repository(
    vcs: &Arc<VcsState>,
    service: &Arc<TaskFolderService>,
    input: AddRepository,
) -> Result<Value, Failure> {
    let failed = |error: TaskFolderError| Failure::Fail(error.to_json());
    let requested = service.requested_addition(input).await.map_err(failed)?;
    // Node's storage cleanup, rewinds and restores write the same record under it.
    let lease = WriteLease::acquire(vcs.node(), &requested.workspace, WriteLock::Workspace).await;
    let Some(lease) = lease else {
        let busy = TaskFolderError {
            operation: "add-repository".to_owned(),
            detail: "Another action is still using this. Try again when it is done.".to_owned(),
            cause: None,
        };
        return Err(Failure::Fail(busy.to_json()));
    };
    let added = service.add_repository(requested, lease).await;
    Ok(json!(added.map_err(failed)?))
}

#[cfg(test)]
#[path = "rpc_tests.rs"]
mod tests;

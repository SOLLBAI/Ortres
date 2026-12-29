//! `workspace.taskFolder`, `layoutCommands`, `listFolders` and `scanFolders` where there is no Node
//! to leave a doubtful one to. [`crate::task_folder`] and [`crate::list_folders`] answer beside
//! Node, and take only projects without scripts, an icon or a model.

use ortres_protocol::Failure;
use ortres_shared::t3_project_file::parse_t3_project_file;
use ortres_store::project_store::get_project;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use super::task_folders::store::{find_among, spellings};
use super::workspace_folders::{
    FolderFileSystem as _, HostFolderFileSystem, PROJECT_TRACKED_FOLDERS_MAX, ProjectFolders,
    WorkspaceFoldersError, listed_folders, scan_folders,
};
use crate::db::Store;
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind, is_approved};
use crate::project::project_service::defect::store_defect;
use crate::workspace_paths::{path_is_absolute, path_resolve};

fn encoded(answer: &impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(answer).map_err(|error| Failure::Die(json!(error.to_string())))
}

fn folders_failure(error: &WorkspaceFoldersError) -> Failure {
    Failure::Fail(json!({
        "_tag": "WorkspaceFoldersError",
        "operation": error.operation,
        "detail": error.detail,
    }))
}

fn task_folder_failure(detail: String, cause: Option<Value>) -> Failure {
    let operation = "read".to_owned();
    let error = TaskFolderError {
        operation,
        detail,
        cause,
    };
    Failure::Fail(error.to_json())
}

/// `workspace.taskFolder`.
pub fn task_folder(db: &Store, worktree_path: &str) -> Result<Value, Failure> {
    if !path_is_absolute(worktree_path) {
        return Ok(json!({ "taskFolder": null }));
    }
    let candidates = spellings(worktree_path);
    let found = db.read(|connection| Some(find_among(connection, &candidates)));
    let unread = || task_folder_failure("Could not read task folders.".to_owned(), None);
    let found = found
        .ok_or_else(unread)?
        .map_err(|error| Failure::Fail(error.to_json()))?;
    encoded(&json!({ "taskFolder": found }))
}

/// `workspace.layoutCommands`.
pub fn layout_commands(db: &Store, project_id: &str) -> Result<Value, Failure> {
    let commands = db.read(|connection| Some(commands_of(connection, project_id)));
    commands.unwrap_or_else(|| {
        let detail = "Could not read the project".to_owned();
        Err(task_folder_failure(detail, None))
    })
}

fn commands_of(connection: &Connection, project_id: &str) -> Result<Value, Failure> {
    let project = get_project(connection, project_id, false).map_err(|error| {
        let cause = store_defect(&error);
        let message = cause["message"].as_str().unwrap_or_default();
        let detail = format!("Could not read the project: {message}");
        task_folder_failure(detail, Some(cause))
    })?;
    let project = project
        .ok_or_else(|| task_folder_failure(format!("Project {project_id} was not found."), None))?;
    let file = path_resolve(&[&project.workspace_root, "t3.json"]);
    let file = HostFolderFileSystem.read_file_string(&file).ok();
    let file = file.and_then(|text| parse_t3_project_file(&text));
    let layout = file.as_ref().and_then(|file| file.get("worktreeLayout"));
    let mut commands = Vec::new();
    for kind in [
        WorktreeLayoutCommandKind::Create,
        WorktreeLayoutCommandKind::Remove,
    ] {
        let command = layout.and_then(|layout| layout.get(kind.as_str())?.as_str());
        let Some(command) = command else {
            continue;
        };
        let approved = is_approved(connection, project_id, kind, command)
            .map_err(|error| Failure::Fail(error.to_json()))?;
        commands.push(json!({ "kind": kind, "command": command, "approved": approved }));
    }
    Ok(json!({ "commands": commands }))
}

fn unlisted(detail: String) -> Failure {
    Failure::Fail(json!({
        "_tag": "WorkspaceFoldersError",
        "operation": "list",
        "detail": detail,
    }))
}

fn project_of(connection: &Connection, project_id: &str) -> Result<ProjectFolders, Failure> {
    let project = get_project(connection, project_id, false)
        .map_err(|_| unlisted("Failed to read project.".to_owned()))?
        .ok_or_else(|| unlisted(format!("Project {project_id} was not found.")))?;
    Ok(ProjectFolders {
        workspace_root: project.workspace_root,
        // The store decoded the column as this list.
        tracked_folders: serde_json::from_value(project.tracked_folders).unwrap_or_default(),
    })
}

/// `workspace.listFolders`. The folders are read after the database is free again.
pub fn list_folders(db: &Store, project_id: &str, home: &str) -> Result<Value, Failure> {
    let project = db.read(|connection| Some(project_of(connection, project_id)));
    let project = project.ok_or_else(|| unlisted("Failed to read project.".to_owned()))??;
    folders_in(&project, home)
}

fn folders_in(project: &ProjectFolders, home: &str) -> Result<Value, Failure> {
    encoded(&listed_folders(&HostFolderFileSystem, home, project))
}

/// `workspace.scanFolders`.
pub fn scan(workspace_root: &str, home: &str) -> Result<Value, Failure> {
    let limit = Some(PROJECT_TRACKED_FOLDERS_MAX);
    match scan_folders(&HostFolderFileSystem, home, workspace_root, limit) {
        Ok(found) => encoded(&found),
        Err(error) => Err(folders_failure(&error)),
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
#[path = "folder_answers_tests.rs"]
mod tests;

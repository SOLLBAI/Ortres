#![allow(dead_code)]

//! `workspace.approveLayoutCommands`: `apps/server/src/workspace/LayoutCommandApprovalWrites.ts`,
//! and the answer of `layoutCommands` in `TaskFolders.ts` that follows the write.
//!
//! An approval lets the server run that text, so only a person may give one: nothing an agent can
//! call may use this. The table has one writer, [`OwnedTables`]. Nothing here hands a request back
//! once it is written, or Node would write it as well.

use std::path::Path;

use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use ortres_shared::t3_project_file::parse_t3_project_file;
use ortres_store::project_store::get_project;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::layout_command_approvals::{
    TaskFolderError, WorktreeLayoutCommandKind, command_hash, failed,
};
use crate::nested_defect::sql_defect;
use crate::owned_tables::{Caller, OwnedTables, Written, now_iso};
use crate::project::project_service::blocking;
use crate::project::project_service::defect::store_defect;
use crate::workspace_paths::path_resolve;

const COMMAND_MAX_LENGTH: usize = 4096;
const KINDS: [WorktreeLayoutCommandKind; 2] = [
    WorktreeLayoutCommandKind::Create,
    WorktreeLayoutCommandKind::Remove,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub kind: WorktreeLayoutCommandKind,
    /// `None` withdraws the approval.
    pub command: Option<String>,
}

/// `WorkspaceApproveLayoutCommandsInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApproveLayoutCommandsInput {
    pub project_id: String,
    pub approvals: Vec<Approval>,
}

impl ApproveLayoutCommandsInput {
    /// `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        let project_id = js_trim(payload.get("projectId")?.as_str()?);
        let approvals = payload
            .get("approvals")?
            .as_array()?
            .iter()
            .map(|approval| {
                let kind = match approval.get("kind")?.as_str()? {
                    "create" => WorktreeLayoutCommandKind::Create,
                    "remove" => WorktreeLayoutCommandKind::Remove,
                    _ => return None,
                };
                let command = match approval.get("command")? {
                    Value::Null => None,
                    Value::String(command)
                        if command.encode_utf16().count() <= COMMAND_MAX_LENGTH =>
                    {
                        Some(command.clone())
                    }
                    _ => return None,
                };
                Some(Approval { kind, command })
            });
        let approvals = approvals.collect::<Option<Vec<_>>>()?;
        (!project_id.is_empty()).then(|| Self {
            project_id: project_id.to_owned(),
            approvals,
        })
    }
}

fn sql_failed(cause: rusqlite::Error) -> TaskFolderError {
    failed(sql_defect(&cause))
}

fn failure(error: TaskFolderError) -> Failure {
    Failure::Fail(error.to_json())
}

/// `LayoutCommandApprovalWrites.set`.
pub fn set(
    connection: &Connection,
    project_id: &str,
    approval: &Approval,
    approved_at: &str,
) -> Result<(), TaskFolderError> {
    let kind = approval.kind.as_str();
    let written = match &approval.command {
        None => connection.execute(
            "DELETE FROM layout_command_approvals WHERE project_id = ?1 AND kind = ?2",
            params![project_id, kind],
        ),
        Some(command) => connection.execute(
            "INSERT INTO layout_command_approvals (project_id, kind, command_hash, approved_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (project_id, kind) DO UPDATE SET
               command_hash = excluded.command_hash,
               approved_at = excluded.approved_at",
            params![project_id, kind, command_hash(command)?, approved_at],
        ),
    };
    written.map(|_| ()).map_err(sql_failed)
}

/// What the answer needs of the database, read in the transaction that writes.
struct Stored {
    workspace_root: Result<String, TaskFolderError>,
    /// The approved hash of each of [`KINDS`].
    hashes: [Option<String>; 2],
}

/// `readProject`, for the project's folder.
fn workspace_root(connection: &Connection, project_id: &str) -> Result<String, TaskFolderError> {
    let error = |detail: String, cause: Option<Value>| TaskFolderError {
        operation: "read".to_owned(),
        detail,
        cause,
    };
    match get_project(connection, project_id, false) {
        Ok(Some(project)) => Ok(project.workspace_root),
        Ok(None) => Err(error(format!("Project {project_id} was not found."), None)),
        Err(cause) => {
            let detail = format!("Could not read the project: {cause}");
            Err(error(detail, Some(store_defect(&cause))))
        }
    }
}

fn stored(connection: &Connection, project_id: &str) -> rusqlite::Result<Stored> {
    let hash = |kind: WorktreeLayoutCommandKind| {
        connection
            .query_row(
                "SELECT command_hash FROM layout_command_approvals
                 WHERE project_id = ?1 AND kind = ?2",
                [project_id, kind.as_str()],
                |row| row.get(0),
            )
            .optional()
    };
    Ok(Stored {
        workspace_root: workspace_root(connection, project_id),
        hashes: [hash(KINDS[0])?, hash(KINDS[1])?],
    })
}

/// `layoutCommands` of `TaskFolders.ts`.
fn layout_commands(stored: Stored) -> Result<Value, TaskFolderError> {
    let file = Path::new(&path_resolve(&[&stored.workspace_root?])).join("t3.json");
    // `readFileString` decodes as `TextDecoder` does: without the mark, bad bytes replaced.
    let contents = std::fs::read(file).unwrap_or_default();
    let contents = String::from_utf8_lossy(&contents);
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    let file = parse_t3_project_file(contents);
    let layout = file.as_ref().and_then(|file| file.get("worktreeLayout"));
    let mut commands = Vec::new();
    for (kind, hash) in KINDS.into_iter().zip(stored.hashes) {
        let command = layout.and_then(|layout| layout.get(kind.as_str())?.as_str());
        if let Some(command) = command {
            let approved = hash.as_deref() == Some(command_hash(command)?.as_str());
            commands.push(json!({
                "kind": kind.as_str(),
                "command": command,
                "approved": approved,
            }));
        }
    }
    Ok(json!({ "commands": commands }))
}

/// The handler. All of the approvals are written, or none.
pub async fn approve_layout_commands(
    tables: &OwnedTables,
    input: ApproveLayoutCommandsInput,
) -> Result<Value, Failure> {
    let stored = tables
        .write(
            Caller::Client,
            |cause| failure(sql_failed(cause)),
            move |connection| {
                let now = now_iso();
                for approval in &input.approvals {
                    set(connection, &input.project_id, approval, &now).map_err(failure)?;
                }
                let stored = stored(connection, &input.project_id);
                stored
                    .map(Written::unchanged)
                    .map_err(|cause| failure(sql_failed(cause)))
            },
        )
        .await?;
    blocking(move || layout_commands(stored))
        .await
        .map_err(failure)
}

#[cfg(test)]
#[path = "layout_command_approval_writes_tests.rs"]
mod tests;

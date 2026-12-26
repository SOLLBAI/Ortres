#![allow(dead_code)]
//! Port of `apps/server/src/workspace/LayoutCommandApprovals.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// `TaskFolderError` from `@ortres/contracts` (`operation`, `detail`, optional `cause`; its
/// `message` is `detail`).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskFolderError {
    pub operation: String,
    pub detail: String,
    pub cause: Option<Value>,
}

impl TaskFolderError {
    pub fn message(&self) -> String {
        self.detail.clone()
    }

    /// The error as it goes over the wire.
    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "_tag": "TaskFolderError",
            "operation": self.operation,
            "detail": self.detail,
        });
        if let Some(cause) = &self.cause {
            error["cause"] = cause.clone();
        }
        error
    }
}

impl std::fmt::Display for TaskFolderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for TaskFolderError {}

/// `WorktreeLayoutCommandKind` from `@ortres/contracts`: `"create"` or `"remove"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeLayoutCommandKind {
    Create,
    Remove,
}

impl WorktreeLayoutCommandKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Remove => "remove",
        }
    }
}

/// `failed`: a read failure becomes a `TaskFolderError` with operation `"approve"`.
pub fn failed(cause: Value) -> TaskFolderError {
    TaskFolderError {
        operation: "approve".to_string(),
        detail: "Could not read the worktree layout command approvals.".to_string(),
        cause: Some(cause),
    }
}

fn hex_sha256(command: &str) -> String {
    Sha256::digest(command.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `commandHash`: what an approval is of: the text itself, so one changed character asks again.
/// SHA-256 of the UTF-8 bytes as lowercase hex; TS maps a digest failure through `failed`.
pub fn command_hash(command: &str) -> Result<String, TaskFolderError> {
    Ok(hex_sha256(command))
}

/// `LayoutCommandApprovals`: which of a project's `worktreeLayout` commands a person approved,
/// by the hash of the exact text. This side only reads. The TS `Context.Service` tag is
/// `ortres/workspace/LayoutCommandApprovals`; the SQL client is the owned connection.
pub struct LayoutCommandApprovals {
    connection: Connection,
}

fn find_hash(
    connection: &Connection,
    project_id: &str,
    kind: &str,
) -> Result<Option<String>, rusqlite::Error> {
    connection
        .prepare(
            "SELECT command_hash AS \"commandHash\" FROM layout_command_approvals
             WHERE project_id = ?1 AND kind = ?2",
        )?
        .query_row(params![project_id, kind], |row| row.get::<_, String>(0))
        .optional()
}

/// [`LayoutCommandApprovals::is_approved`] over a connection of the caller's.
pub fn is_approved(
    connection: &Connection,
    project_id: &str,
    kind: WorktreeLayoutCommandKind,
    command: &str,
) -> Result<bool, TaskFolderError> {
    let approved = find_hash(connection, project_id, kind.as_str())
        .map_err(|error| failed(Value::String(error.to_string())))?;
    let Some(command_hash_stored) = approved else {
        return Ok(false);
    };
    Ok(command_hash_stored == command_hash(command)?)
}

impl LayoutCommandApprovals {
    /// `isApproved`: whether the exact command text was approved for this project and kind. A
    /// missing approval is `false`; any read failure is `failed(cause)`.
    pub fn is_approved(
        &self,
        project_id: &str,
        kind: WorktreeLayoutCommandKind,
        command: &str,
    ) -> Result<bool, TaskFolderError> {
        is_approved(&self.connection, project_id, kind, command)
    }
}

/// `make`.
pub fn make(connection: Connection) -> LayoutCommandApprovals {
    LayoutCommandApprovals { connection }
}

/// `layer`.
pub fn layer(connection: Connection) -> LayoutCommandApprovals {
    make(connection)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE layout_command_approvals (
                    project_id TEXT NOT NULL, kind TEXT NOT NULL, command_hash TEXT NOT NULL,
                    approved_at TEXT NOT NULL, PRIMARY KEY (project_id, kind));",
            )
            .unwrap();
        connection
    }

    fn approve(connection: &Connection, project_id: &str, kind: &str, command: &str) {
        connection
            .execute(
                "INSERT INTO layout_command_approvals VALUES (?1, ?2, ?3, 'x')",
                params![project_id, kind, hex_sha256(command)],
            )
            .unwrap();
    }

    #[test]
    fn command_hash_is_sha256_lowercase_hex() {
        assert_eq!(
            command_hash("abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(command_hash("abc").unwrap().len(), 64);
        assert!(
            command_hash("abc")
                .unwrap()
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        );
    }

    #[test]
    fn failed_builds_the_task_folder_error_for_the_approve_operation() {
        let error = failed(json!("db down"));
        assert_eq!(error.operation, "approve");
        assert_eq!(
            error.detail,
            "Could not read the worktree layout command approvals."
        );
        assert_eq!(error.cause, Some(json!("db down")));
        assert_eq!(error.message(), error.detail);
        assert_eq!(error.to_string(), error.detail);
    }

    #[test]
    fn kind_serializes_to_the_contract_literals() {
        assert_eq!(WorktreeLayoutCommandKind::Create.as_str(), "create");
        assert_eq!(WorktreeLayoutCommandKind::Remove.as_str(), "remove");
        assert_eq!(
            serde_json::to_string(&WorktreeLayoutCommandKind::Create).unwrap(),
            "\"create\""
        );
        assert_eq!(
            serde_json::to_string(&WorktreeLayoutCommandKind::Remove).unwrap(),
            "\"remove\""
        );
        assert_eq!(
            serde_json::from_str::<WorktreeLayoutCommandKind>("\"create\"").unwrap(),
            WorktreeLayoutCommandKind::Create
        );
    }

    #[test]
    fn is_approved_is_false_without_an_approval_row() {
        let approvals = layer(connection());
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Create, "make layout"),
            Ok(false)
        );
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Remove, "rm -rf x"),
            Ok(false)
        );
    }

    #[test]
    fn is_approved_compares_the_exact_command_text() {
        let database = connection();
        approve(&database, "p-1", "create", "make layout");
        let approvals = make(database);
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Create, "make layout"),
            Ok(true)
        );
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Create, "make layout "),
            Ok(false)
        );
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Create, "Make layout"),
            Ok(false)
        );
        assert_eq!(
            approvals.is_approved("p-2", WorktreeLayoutCommandKind::Create, "make layout"),
            Ok(false)
        );
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Remove, "make layout"),
            Ok(false)
        );
    }

    #[test]
    fn is_approved_keeps_create_and_remove_approvals_separate() {
        let database = connection();
        approve(&database, "p-1", "remove", "rm -rf x");
        let approvals = layer(database);
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Remove, "rm -rf x"),
            Ok(true)
        );
        assert_eq!(
            approvals.is_approved("p-1", WorktreeLayoutCommandKind::Create, "rm -rf x"),
            Ok(false)
        );
    }

    #[test]
    fn is_approved_maps_a_read_failure_through_failed() {
        let approvals = layer(Connection::open_in_memory().unwrap());
        let error = approvals
            .is_approved("p-1", WorktreeLayoutCommandKind::Create, "make layout")
            .unwrap_err();
        assert_eq!(error.operation, "approve");
        assert_eq!(
            error.detail,
            "Could not read the worktree layout command approvals."
        );
        let cause = error.cause.unwrap();
        assert!(
            cause
                .as_str()
                .is_some_and(|message| message.contains("layout_command_approvals")),
            "cause: {cause}"
        );
    }

    #[test]
    fn is_approved_maps_a_wrongly_typed_hash_column_through_failed() {
        let database = connection();
        database
            .execute(
                "INSERT INTO layout_command_approvals VALUES ('p-1', 'create', X'07', 'x')",
                [],
            )
            .unwrap();
        let approvals = make(database);
        let error = approvals
            .is_approved("p-1", WorktreeLayoutCommandKind::Create, "make layout")
            .unwrap_err();
        assert_eq!(error.operation, "approve");
        assert_eq!(
            error.detail,
            "Could not read the worktree layout command approvals."
        );
        assert!(error.cause.is_some());
    }
}

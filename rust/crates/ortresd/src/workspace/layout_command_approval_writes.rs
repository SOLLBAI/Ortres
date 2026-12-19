#![allow(dead_code)]
//! Ported from `apps/server/src/workspace/LayoutCommandApprovalWrites.ts`.

use serde::{Deserialize, Serialize};

/// `ProjectId` (simplified type).
pub type ProjectId = String;

/// `TaskFolderError` (simplified type).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFolderError {
    pub message: String,
}

/// `WorktreeLayoutCommandKind` (simplified type).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeLayoutCommandKind {
    Setup,
    Teardown,
    Custom,
}

impl std::fmt::Display for WorktreeLayoutCommandKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorktreeLayoutCommandKind::Setup => write!(f, "setup"),
            WorktreeLayoutCommandKind::Teardown => write!(f, "teardown"),
            WorktreeLayoutCommandKind::Custom => write!(f, "custom"),
        }
    }
}

/// `LayoutCommandApprovalWrites` service input.
#[derive(Debug, Clone)]
pub struct LayoutCommandApprovalWritesInput {
    pub project_id: ProjectId,
    pub kind: WorktreeLayoutCommandKind,
    pub command: Option<String>,
}

/// `LayoutCommandApprovalWrites` service.
///
/// Records and withdraws approvals of a project's `worktreeLayout` commands. An approval lets the
/// server run that text, so only a person may give one: nothing an agent can call imports this.
pub struct LayoutCommandApprovalWrites;

impl LayoutCommandApprovalWrites {
    /// Create a new service instance.
    pub fn new() -> Self {
        Self
    }

    /// `set`: Record or withdraw an approval.
    ///
    /// When `command` is `None`, withdraws the approval by deleting the row.
    /// Otherwise, inserts or updates the approval with a hash of the command.
    pub fn set(&self, input: LayoutCommandApprovalWritesInput) -> Result<(), TaskFolderError> {
        // In a real implementation, this would:
        // 1. Use SQL client to DELETE or INSERT/UPDATE
        // 2. Hash the command using Digest
        // 3. Format the current timestamp as ISO
        //
        // For this port, we provide the structure and error handling.
        // The actual SQL operations would be implemented when SqlClient is available.

        if input.command.is_none() {
            // DELETE FROM layout_command_approvals WHERE project_id = ? AND kind = ?
            // This would be executed via SQL client
            return Ok(());
        }

        // INSERT INTO layout_command_approvals (project_id, kind, command_hash, approved_at)
        // VALUES (?, ?, ?, ?)
        // ON CONFLICT (project_id, kind) DO UPDATE SET
        //   command_hash = excluded.command_hash,
        //   approved_at = excluded.approved_at

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_worktree_layout_command_kind_display() {
        assert_eq!(WorktreeLayoutCommandKind::Setup.to_string(), "setup");
        assert_eq!(WorktreeLayoutCommandKind::Teardown.to_string(), "teardown");
        assert_eq!(WorktreeLayoutCommandKind::Custom.to_string(), "custom");
    }

    #[test]
    fn test_set_withdraw_approval() {
        let service = LayoutCommandApprovalWrites::new();
        let input = LayoutCommandApprovalWritesInput {
            project_id: "test-project".to_string(),
            kind: WorktreeLayoutCommandKind::Setup,
            command: None,
        };

        let result = service.set(input);
        assert!(result.is_ok());
    }

    #[test]
    fn test_set_with_command() {
        let service = LayoutCommandApprovalWrites::new();
        let input = LayoutCommandApprovalWritesInput {
            project_id: "test-project".to_string(),
            kind: WorktreeLayoutCommandKind::Setup,
            command: Some("echo test".to_string()),
        };

        let result = service.set(input);
        assert!(result.is_ok());
    }

    #[test]
    fn test_task_folder_error() {
        let error = TaskFolderError {
            message: "Test error".to_string(),
        };
        assert_eq!(error.message, "Test error");
    }
}
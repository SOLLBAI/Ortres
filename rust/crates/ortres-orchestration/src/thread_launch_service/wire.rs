//! The service's errors and results as JSON, for Node and for clients.

use serde_json::{Value, json};

use super::intake::launch_input;
use super::{
    ThreadLaunchError, ThreadLaunchFailure, ThreadLaunchInput, ThreadLaunchResult,
    WorktreeBaseError,
};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorError;
use crate::thread_management_service::ThreadManagementFailure;
use crate::thread_management_service::errors::{defect, encoded};

/// An error of the threads keeps its `_tag`, by which `ThreadMessageIntake.launchThread` knows
/// whether the message was stored.
fn cause_value(cause: &WriteCause) -> Value {
    let typed = match cause.downcast_ref::<ThreadManagementFailure>() {
        Some(failure) => failure.to_value(),
        None => cause
            .downcast_ref::<OrchestratorError>()
            .map(OrchestratorError::to_value),
    };
    typed.unwrap_or_else(|| defect(cause.as_ref()))
}

impl ThreadLaunchInput {
    /// Reads its contract JSON.
    pub fn read(input: &Value) -> Option<Self> {
        launch_input(input)
    }
}

impl ThreadLaunchResult {
    /// Without the projection, which Node reads from the database itself.
    pub fn to_receipt(&self) -> Value {
        let mut receipt = json!({ "threadId": self.thread_id, "resumed": self.resumed });
        if let Some(sequence) = self.sequence {
            receipt["sequence"] = json!(sequence);
        }
        receipt
    }
}

impl ThreadLaunchError {
    /// As the schema of its class encodes it.
    pub fn to_value(&self) -> Value {
        let mut fields = json!({
            "_tag": "ThreadLaunchError",
            "operation": self.operation.as_str(),
            "commandId": self.command_id,
            "projectId": self.project_id,
            "cause": cause_value(&self.cause),
        });
        if let Some(thread_id) = &self.thread_id {
            fields["threadId"] = json!(thread_id);
        }
        fields
    }
}

impl ThreadLaunchFailure {
    /// `None` for a defect.
    pub fn to_value(&self) -> Option<Value> {
        match self {
            Self::Launch(error) => Some(error.to_value()),
            Self::Management(failure) => failure.to_value(),
        }
    }
}

impl WorktreeBaseError {
    /// As the schema of its class encodes it.
    pub fn to_value(&self) -> Value {
        let (mut fields, cause) = match self {
            Self::BaseRef {
                project_id,
                project_title,
                workspace_root,
                base_ref,
                cause,
            } => (
                json!({
                    "projectId": project_id,
                    "projectTitle": project_title,
                    "workspaceRoot": workspace_root,
                    "baseRef": base_ref,
                }),
                cause.as_ref(),
            ),
            Self::BranchExists {
                project_id,
                project_title,
                branch,
            } => (
                json!({
                    "projectId": project_id,
                    "projectTitle": project_title,
                    "branch": branch,
                }),
                None,
            ),
            Self::BranchConflict {
                project_id,
                project_title,
                branch,
                conflicting_branch,
            } => (
                json!({
                    "projectId": project_id,
                    "projectTitle": project_title,
                    "branch": branch,
                    "conflictingBranch": conflicting_branch,
                }),
                None,
            ),
            Self::NotRepository {
                project_id,
                project_title,
                workspace_root,
            } => (
                json!({
                    "projectId": project_id,
                    "projectTitle": project_title,
                    "workspaceRoot": workspace_root,
                }),
                None,
            ),
            // `checkWorktreeBase` asks the task folders for a plan and nothing else.
            Self::TaskFolder(cause) => (
                json!({ "operation": "plan", "detail": cause.to_string() }),
                None,
            ),
        };
        fields["_tag"] = json!(self.tag());
        encoded(fields, cause)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::ThreadLaunchOperation;
    use super::*;
    use crate::thread_management_service::ThreadManagementError;

    fn failed(cause: WriteCause) -> ThreadLaunchError {
        ThreadLaunchError {
            operation: ThreadLaunchOperation::DispatchMessage,
            command_id: "command".to_owned(),
            project_id: "project".to_owned(),
            thread_id: Some("thread".to_owned()),
            cause,
        }
    }

    #[test]
    fn a_refused_message_keeps_the_tag_of_its_refusal() {
        let refusal = OrchestratorError::SubagentThreadReadOnly {
            command_id: "command".to_owned(),
            thread_id: "thread".to_owned(),
        };
        let cause = json!({
            "_tag": "OrchestratorSubagentThreadReadOnlyError",
            "commandId": "command",
            "threadId": "thread",
        });
        let error = failed(ThreadManagementFailure::from(refusal).into());
        assert_eq!(
            error.to_value(),
            json!({
                "_tag": "ThreadLaunchError",
                "operation": "dispatch-message",
                "commandId": "command",
                "projectId": "project",
                "threadId": "thread",
                "cause": cause,
            })
        );
        assert_eq!(
            failed("Disk full.".into()).to_value()["cause"],
            json!({ "name": "Error", "message": "Disk full." })
        );
    }

    #[test]
    fn a_disabled_provider_is_an_error_of_its_own() {
        let disabled = ThreadManagementError::ProviderInstanceDisabled {
            project_id: "project".to_owned(),
            instance_id: "codex".to_owned(),
        };
        let failure = ThreadLaunchFailure::Management(disabled.into());
        assert_eq!(
            failure.to_value(),
            Some(json!({
                "_tag": "ThreadManagementProviderInstanceDisabledError",
                "projectId": "project",
                "instanceId": "codex",
            }))
        );
    }

    #[test]
    fn a_worktree_that_cannot_be_made_says_why() {
        let conflict = WorktreeBaseError::BranchConflict {
            project_id: "project".to_owned(),
            project_title: "Project".to_owned(),
            branch: "a/b".to_owned(),
            conflicting_branch: "a".to_owned(),
        };
        assert_eq!(
            conflict.to_value(),
            json!({
                "_tag": "ThreadLaunchBranchConflictError",
                "projectId": "project",
                "projectTitle": "Project",
                "branch": "a/b",
                "conflictingBranch": "a",
            })
        );
        assert_eq!(
            WorktreeBaseError::TaskFolder("No folder.".into()).to_value(),
            json!({ "_tag": "TaskFolderError", "operation": "plan", "detail": "No folder." })
        );
    }
}

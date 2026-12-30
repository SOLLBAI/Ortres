//! The project of a clone (OrtresdProjectClones.ts), in the project service of this process.

use ortres_protocol::CauseReason;
use serde_json::{Value, json};

use super::work_answers::{Answer, died, text};
use crate::project::project_service::{
    ProjectCreateInput, ProjectService, ProjectServiceError, ProjectUpdateInput,
};

const CLONE_FAILED: &str = "Could not update the cloned project";

/// The clone keeps its command ids, so a repeat after a restart changes nothing.
pub async fn clone_created(projects: &ProjectService, payload: &Value) -> Answer {
    let project_id = text(payload, "projectId")?;
    let created = projects.create(ProjectCreateInput {
        command_id: format!("project-clone-create:{project_id}"),
        title: text(payload, "title")?,
        workspace_root: text(payload, "workspaceRoot")?,
        create_workspace_root_if_missing: Some(true),
        project_id,
        ..ProjectCreateInput::default()
    });
    match created.await {
        Ok(_) => Ok(json!({ "status": "created" })),
        Err(ProjectServiceError::Conflict(conflict)) => Ok(json!({
            "status": "conflict",
            "conflictingProjectId": conflict.conflicting_project_id,
        })),
        Err(error) => Err(clone_failed(&error)),
    }
}

pub async fn clone_done(projects: &ProjectService, payload: &Value) -> Answer {
    let project_id = text(payload, "projectId")?;
    let updated = projects.update(ProjectUpdateInput {
        command_id: format!("project-clone-done:{project_id}"),
        project_id,
        ..ProjectUpdateInput::default()
    });
    match updated.await {
        Ok(_) => Ok(Value::Null),
        Err(error) => Err(clone_failed(&error)),
    }
}

fn clone_failed(error: &ProjectServiceError) -> Vec<CauseReason> {
    tracing::warn!(%error, "{CLONE_FAILED}");
    died(CLONE_FAILED)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_clones_tests.rs"]
mod tests;

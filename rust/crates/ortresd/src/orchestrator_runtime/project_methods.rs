//! `projects.mutate` while ortresd runs the threads (`apps/server/src/ws.ts` and
//! `apps/server/src/project/ProjectMutation.ts`). While Node runs them, and for what [`is_here`]
//! refuses, the request goes on to Node.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::run;
use crate::mcp::toolkits::project::tools::{
    added_folder, array, optional, project_create_params, project_delete_params,
    project_update_params,
};
use crate::methods::require_scope;
use crate::project::project_clone_host::{PROJECT_CLONES, ProjectClones};
use crate::project::project_service::{
    Project, ProjectCreateInput, ProjectDeleteInput, ProjectService, ProjectServiceError,
    ProjectUpdateInput,
};
use crate::rpc_scopes::required_scope;
use crate::workspace::workspace_folders::PROJECT_TRACKED_FOLDERS_MAX;
use ortres_store::payload_scalars::trimmed_non_empty;

pub const MUTATE: &str = "projects.mutate";

/// `ProjectMutation`.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ProjectMutation {
    Create(ProjectCreateInput),
    Update(Box<ProjectUpdateInput>),
    Delete(ProjectDeleteInput),
}

/// `None` for what Node's schema refuses, and for a `null` that it reads as a field left out: Node
/// answers those.
pub(super) fn read(payload: &Value) -> Option<ProjectMutation> {
    let mut fields = payload.as_object()?.clone();
    // Only the MCP tools take this one; here it is an unknown field.
    fields.shift_remove("environmentId");
    let command_id = trimmed_non_empty(fields.get("commandId")?)?;
    let project_id = trimmed_non_empty(fields.get("projectId")?)?;
    let kind = fields.get("type")?.as_str()?.to_owned();
    let fields = Value::Object(fields);
    match kind.as_str() {
        "project.create" => {
            let read = project_create_params(&fields).ok()?;
            Some(ProjectMutation::Create(ProjectCreateInput {
                command_id,
                project_id,
                title: read.title,
                workspace_root: read.workspace_root?,
                create_workspace_root_if_missing: read.create_workspace_root_if_missing,
                scripts: read.scripts,
                tracked_folders: read.tracked_folders,
            }))
        }
        "project.update" => {
            let map = fields.as_object()?;
            let folders = array(PROJECT_TRACKED_FOLDERS_MAX, added_folder);
            Some(ProjectMutation::Update(Box::new(ProjectUpdateInput {
                command_id,
                create_workspace_root_if_missing: optional(
                    map,
                    "createWorkspaceRootIfMissing",
                    Value::as_bool,
                )
                .ok()?,
                track_folders: optional(map, "trackFolders", folders).ok()?,
                untrack_folders: optional(
                    map,
                    "untrackFolders",
                    array(usize::MAX, trimmed_non_empty),
                )
                .ok()?,
                ..project_update_params(&fields).ok()?.input
            })))
        }
        "project.delete" => Some(ProjectMutation::Delete(ProjectDeleteInput {
            command_id,
            ..project_delete_params(&fields).ok()?.input
        })),
        _ => None,
    }
}

/// A deleted project's clone must stop, so a delete goes to the server that has the clones.
fn is_answerable(payload: &Value, clones: &ProjectClones) -> bool {
    match read(payload) {
        Some(ProjectMutation::Delete(_)) => clones.are_here(),
        mutation => mutation.is_some(),
    }
}

/// Asked for each request: Node can leave the threads to ortresd while a client is connected.
pub fn is_here(payload: &Value) -> bool {
    run::running().is_ok() && is_answerable(payload, &PROJECT_CLONES)
}

/// `requiredScopesForProjectMutation`: the host runs a project's scripts, so whoever saves them
/// must also be allowed to change settings.
fn authorize(scopes: &[String], payload: &Value) -> Result<(), Failure> {
    require_scope(scopes, required_scope(MUTATE).ok_or_else(invalid)?)?;
    let carries_scripts = match read(payload).ok_or_else(invalid)? {
        ProjectMutation::Create(input) => input.scripts.is_some(),
        ProjectMutation::Update(input) => input.scripts.is_some(),
        ProjectMutation::Delete(_) => false,
    };
    if carries_scripts {
        require_scope(scopes, "settings:write")?;
    }
    Ok(())
}

fn invalid() -> Failure {
    Failure::Die(json!(format!("Invalid input for {MUTATE}")))
}

fn refused(command_id: &str, error: &ProjectServiceError) -> Failure {
    let message = match error {
        ProjectServiceError::NotEmpty(_) | ProjectServiceError::Invalid(_) => error.message(),
        _ => "Failed to mutate project.".to_owned(),
    };
    Failure::Fail(json!({
        "_tag": "ProjectMutationError",
        "commandId": command_id,
        "message": message,
        "cause": error.to_defect(),
    }))
}

/// `mutateProjectWithClone`.
pub(super) async fn mutate(
    projects: &ProjectService,
    clones: &ProjectClones,
    mutation: ProjectMutation,
) -> Result<Value, Failure> {
    let (command_id, mutated): (String, Result<Project, ProjectServiceError>) = match mutation {
        ProjectMutation::Create(input) => (input.command_id.clone(), projects.create(input).await),
        ProjectMutation::Update(input) => (input.command_id.clone(), projects.update(*input).await),
        ProjectMutation::Delete(input) => {
            let (command_id, project_id) = (input.command_id.clone(), input.project_id.clone());
            let deleted = projects.delete(input).await;
            if deleted.is_ok() {
                clones.discard(&project_id).await;
            }
            (command_id, deleted)
        }
    };
    let project = mutated.map_err(|error| refused(&command_id, &error))?;
    serde_json::to_value(project).map_err(|error| Failure::Die(json!(error.to_string())))
}

/// In a task of its own: once the project is deleted, its clone must stop whether or not the client
/// still waits.
async fn mutate_to_the_end(
    projects: Arc<ProjectService>,
    clones: &'static ProjectClones,
    mutation: ProjectMutation,
) -> Result<Value, Failure> {
    let mutated = tokio::spawn(async move { mutate(&projects, clones, mutation).await });
    let failed = |error: tokio::task::JoinError| Failure::Die(json!(error.to_string()));
    mutated.await.map_err(failed)?
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>) -> Router {
    let scopes = Arc::clone(scopes);
    router.unary(MUTATE, move |payload, _| {
        let scopes = Arc::clone(&scopes);
        async move {
            authorize(&scopes, &payload)?;
            let mutation = read(&payload).ok_or_else(invalid)?;
            let threads = run::running().map_err(|error| Failure::Die(json!(error)))?;
            mutate_to_the_end(Arc::clone(&threads.projects), &PROJECT_CLONES, mutation).await
        }
        .boxed()
    })
}

#[cfg(test)]
#[path = "project_methods_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

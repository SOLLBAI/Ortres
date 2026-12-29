//! The project changes that Node is asked for: over HTTP, by its MCP tools and by its own services
//! (`layerProjectService` of OrtresdThreads.ts). One [`ProjectService`] makes them and those of
//! `projects.mutate`, because its locks are what keeps a folder to one project.

use ortres_orchestration::event_store::OrchestrationEventStore;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::node_threads::{Answer, invalid, text};
use super::project_methods::{ProjectMutation, read};
use crate::project::project_service::ProjectService;

const MUTATE: &str = "projects.mutate";
const SYNC_FOLDERS: &str = "projects.syncFolders";

pub fn is_project_method(method: &str) -> bool {
    matches!(method, MUTATE | SYNC_FOLDERS)
}

pub async fn call(
    projects: &ProjectService,
    events: &impl OrchestrationEventStore,
    method: &str,
    input: Value,
) -> Answer {
    match method {
        MUTATE => {
            let mutated = match read(&input).ok_or_else(|| invalid(method))? {
                ProjectMutation::Create(input) => projects.create(input).await,
                ProjectMutation::Update(input) => projects.update(*input).await,
                ProjectMutation::Delete(input) => projects.delete(input).await,
            };
            let project = mutated.map_err(|error| Failure::Fail(error.to_value()))?;
            // The change is stored: without this number Node only hears of it a little later.
            let latest = events.latest_application_sequence().await.unwrap_or(0.0);
            Ok(json!({ "project": project, "publishThrough": latest }))
        }
        SYNC_FOLDERS => {
            let project_id = text(method, &input)?;
            let synced = projects.sync_folders(&project_id).await;
            synced
                .map(|()| Value::Null)
                .map_err(|error| Failure::Fail(error.to_value()))
        }
        _ => Err(invalid(method)),
    }
}

#[cfg(test)]
#[path = "node_project_writes_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

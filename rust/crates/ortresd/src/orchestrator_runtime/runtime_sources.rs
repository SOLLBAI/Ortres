#![allow(dead_code)]

//! What the orchestrator reads of the model servers, the teams and the folders.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::provider_session_manager::ProviderSessionTeams;
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartInferenceServers, ServedContextWindow,
};
use ortres_orchestration::runtime_policy::RuntimePolicySources;
use ortres_orchestration::sql_client::SqlClient;
use ortres_provider::provider_adapter_input::{ProviderAdapterV2RuntimeWorkspace, RuntimeMode};
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::project_store::get_project;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::Value;

use super::node_instances::NodeInstances;
use crate::inference::inference_host::INFERENCE;
use crate::inference::inference_server_registry::served_context_window_for_model::{
    ServedContextWindowInput, served_context_window_for_model,
};
use crate::workspace::workspace_folders::WorkspaceFolders;

/// The model servers this process watches. Before the first look at them nothing is known.
pub struct ModelServers;

fn served_window(
    settings: &ServerSettings,
    selection: &ModelSelection,
    snapshots: &[Value],
) -> ServedContextWindow {
    let instances = settings.get("providerInstances");
    let served = served_context_window_for_model(&ServedContextWindowInput {
        instance: instances.and_then(|instances| instances.get(&selection.instance_id)),
        inference_servers: settings.get("inferenceServers").unwrap_or(&Value::Null),
        snapshots,
        model: &selection.model,
    });
    ServedContextWindow {
        window: served.window.as_ref().and_then(Value::as_u64),
        unmatched: served.unmatched,
    }
}

impl ProviderTurnStartInferenceServers for ModelServers {
    fn served_context_window_for_model<'a>(
        &'a self,
        settings: &'a ServerSettings,
        selection: &'a ModelSelection,
    ) -> BoxFuture<'a, ServedContextWindow> {
        let services = INFERENCE.get().and_then(|host| host.current());
        let snapshots = services.map(|services| services.registry.current());
        let served = served_window(settings, selection, &snapshots.unwrap_or_default());
        std::future::ready(served).boxed()
    }
}

/// `TeamWorkspaceService.get`, from the table that Node's service writes.
pub struct Teams(pub SqlClient);

/// `memberForThread` on the document as Node takes it: only the four lists are checked, so one that
/// the typed decoder refuses still has its members.
fn names_member(state: &str, thread_id: &str) -> bool {
    let Ok(document) = serde_json::from_str::<Value>(state) else {
        return false;
    };
    let lists = ["agents", "groups", "edges", "tasks"].map(|key| document[key].as_array());
    let [Some(agents), Some(groups), Some(_), Some(_)] = lists else {
        return false;
    };
    let agent = agents.iter().find(|agent| agent["threadId"] == thread_id);
    agent.is_some_and(|agent| {
        let group_id = &agent["groupId"];
        !group_id.is_null() && groups.iter().any(|group| group["id"] == *group_id)
    })
}

fn is_member(connection: &Connection, project_id: &str, thread_id: &str) -> rusqlite::Result<bool> {
    let state: Option<String> = connection
        .query_row(
            "SELECT state_json FROM agent_team_workspaces WHERE project_id = ?1",
            [project_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(state.is_some_and(|state| names_member(&state, thread_id)))
}

impl ProviderSessionTeams for Teams {
    fn is_member<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, BoxError>> {
        async move {
            let read = |connection: &Connection| is_member(connection, project_id, thread_id);
            let member = self.0.read(read).await;
            member.map_err(|error| Arc::new(error) as BoxError)
        }
        .boxed()
    }
}

pub struct PolicySources {
    pub sql: SqlClient,
    pub instances: NodeInstances,
    pub folders: WorkspaceFolders,
}

impl RuntimePolicySources for PolicySources {
    fn workspace_root(
        &self,
        project_id: &str,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let (sql, project_id) = (self.sql.clone(), project_id.to_owned());
        async move {
            let project = sql.read(|connection| get_project(connection, &project_id, false));
            let project = project.await.map_err(|error| error.to_string())?;
            Ok(project.map(|project| project.workspace_root))
        }
        .boxed()
    }

    fn supported_runtime_modes(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Option<Vec<RuntimeMode>>> {
        let modes = self.instances.supported_runtime_modes(instance_id);
        std::future::ready(modes).boxed()
    }

    fn workspace_for_thread(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>> {
        let found = self.folders.for_thread(project_id, worktree_path);
        async move {
            let workspace = found.await.map_err(|error| error.to_string())?;
            Ok(workspace.into())
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_the_teams_own_threads_only() {
        let connection = Connection::open_in_memory().unwrap();
        ortres_store::migrations::run_migration_module(143, &connection).unwrap();
        assert_eq!(is_member(&connection, "project-1", "thread-1"), Ok(false));
        let insert = |state: &str| {
            connection
                .execute(
                    "INSERT OR REPLACE INTO agent_team_workspaces VALUES ('project-1', ?1, '')",
                    [state],
                )
                .unwrap();
        };
        insert("not a team");
        assert_eq!(is_member(&connection, "project-1", "thread-1"), Ok(false));
        let team = json!({
            "agents": [{
                "id": "agent-1", "name": "Ada", "role": "Reviewer",
                "providerInstanceId": "replay", "harness": "Replay", "model": "multi-turn",
                "skills": [], "status": "idle", "currentTask": "", "progress": 0,
                "parentId": null, "groupId": "team-1", "threadId": "thread-1",
                "instructions": "", "maxDelegationDepth": 1, "executionMode": "full-access",
                "x": 0, "y": 0,
            }],
            "edges": [],
            "groups": [{ "id": "team-1", "name": "Team" }],
            "tasks": [],
            "updatedAt": "2026-01-01T00:00:00.000Z",
        });
        insert(&team.to_string());
        assert_eq!(is_member(&connection, "project-1", "thread-1"), Ok(true));
        assert_eq!(is_member(&connection, "project-1", "thread-2"), Ok(false));
        assert_eq!(is_member(&connection, "project-2", "thread-1"), Ok(false));
        let old = json!({
            "agents": [{ "threadId": "thread-1", "groupId": "team-1" }, { "threadId": "thread-2" }],
            "edges": [], "groups": [{ "id": "team-1" }], "tasks": [],
        });
        insert(&old.to_string());
        assert_eq!(is_member(&connection, "project-1", "thread-1"), Ok(true));
        assert_eq!(is_member(&connection, "project-1", "thread-2"), Ok(false));
    }

    #[test]
    fn reads_the_window_of_the_linked_server() {
        let settings = json!({
            "providerInstances": { "pi": { "inferenceServerId": "local" } },
            "inferenceServers": { "local": { "enabled": true } },
        });
        let settings = settings.as_object().unwrap();
        let snapshots = [json!({
            "id": "local",
            "status": "ready",
            "models": [{ "id": "small", "servedContextWindow": 8192 }],
        })];
        let window = |model: &str| {
            let selection = ModelSelection {
                instance_id: "pi".to_owned(),
                model: model.to_owned(),
                options: None,
            };
            served_window(settings, &selection, &snapshots)
        };
        assert_eq!(window("local/small").window, Some(8192));
        assert_eq!(window("other").unmatched.as_deref(), Some("local"));
    }
}

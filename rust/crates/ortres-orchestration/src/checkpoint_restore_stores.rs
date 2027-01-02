//! The reads of `CheckpointRestoreSafety.ts` over the server's database: [`RestoreSafetyStores`]
//! for [`SqlClient`].

use std::fmt;
use std::io;

use ortres_store::checkpoint_context::{
    get_checkpoint_context, get_restore_isolation_paths as read_restore_isolation_paths,
};
use ortres_store::control_reads::ControlReadError;
use ortres_store::control_reads::contexts::get_thread_provider_context;
use ortres_store::project_store::{ProjectStoreV2Error, get_project};
use ortres_store::shell_snapshot::read_shell_snapshot;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::records::get_thread_records;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::checkpoint_restore_safety::{
    CheckpointContext, ProviderSession, ProviderThread, RestoreIsolationPaths, RestoreSafetyStores,
    ShellSnapshot, Subagent, ThreadRecords, ThreadRecordsFilter, ThreadShell,
};
use crate::sql_client::SqlClient;

#[derive(Debug)]
pub enum RestoreSafetyStoreError {
    Io(io::Error),
    Projection(ControlReadError),
    /// `getShellSnapshot` failed: SQLite did, or a stored row does not decode.
    ShellSnapshot,
    Project(ProjectStoreV2Error),
}

impl fmt::Display for RestoreSafetyStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Projection(error) => error.fmt(formatter),
            Self::ShellSnapshot => {
                formatter.write_str("Failed to read the orchestration shell snapshot.")
            }
            Self::Project(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RestoreSafetyStoreError {}

impl From<io::Error> for RestoreSafetyStoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ControlReadError> for RestoreSafetyStoreError {
    fn from(error: ControlReadError) -> Self {
        Self::Projection(error)
    }
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn text(value: &Value) -> String {
    optional(value).unwrap_or_default()
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn thread_shell(shell: &Value) -> ThreadShell {
    let lineage = &shell["lineage"];
    let forked_from = &shell["forkedFrom"];
    ThreadShell {
        id: text(&shell["id"]),
        project_id: text(&shell["projectId"]),
        deleted_at: optional(&shell["deletedAt"]),
        worktree_path: optional(&shell["worktreePath"]),
        active_run_id: optional(&shell["activeRunId"]),
        activity_run_status: optional(&shell["activityRunStatus"]),
        creation_source: text(&shell["creationSource"]),
        forked_from_node_id: (forked_from["type"] == "node").then(|| text(&forked_from["nodeId"])),
        status: text(&shell["status"]),
        pending_runtime_request: Some(shell["pendingRuntimeRequest"].clone())
            .filter(|request| !request.is_null()),
        pending_background_tasks: list(&shell["pendingBackgroundTasks"]),
        parent_thread_id: optional(&lineage["parentThreadId"]),
        relationship_to_parent: optional(&lineage["relationshipToParent"]),
        side_chat: lineage["sideChat"] == true,
    }
}

fn record_field(field: &str) -> Option<ProjectionRecordField> {
    match field {
        "subagents" => Some(ProjectionRecordField::Subagents),
        "turnItems" => Some(ProjectionRecordField::TurnItems),
        "providerThreads" => Some(ProjectionRecordField::ProviderThreads),
        _ => None,
    }
}

fn owned(values: Option<&[&str]>) -> Option<Vec<String>> {
    values.map(|values| values.iter().map(|&value| value.to_owned()).collect())
}

impl RestoreSafetyStores for SqlClient {
    type Error = RestoreSafetyStoreError;

    async fn get_shell_snapshot(&self) -> Result<ShellSnapshot, Self::Error> {
        let snapshot = self
            .read(|connection| read_shell_snapshot(connection, &ShellRowOptions::default()))
            .await
            .and_then(|read| read.by_value().decode_ignoring_pull_requests())
            .ok_or(RestoreSafetyStoreError::ShellSnapshot)?;
        let shells = |key: &str| {
            (snapshot[key].as_array().into_iter().flatten())
                .map(thread_shell)
                .collect()
        };
        Ok(ShellSnapshot {
            threads: shells("threads"),
            archived_threads: shells("archivedThreads"),
        })
    }

    async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[&str],
        filter: ThreadRecordsFilter<'_>,
    ) -> Result<ThreadRecords, Self::Error> {
        let fields: Vec<_> = fields.iter().copied().filter_map(record_field).collect();
        let filter = ProjectionRecordFilter {
            subagent_ids: filter.subagent_ids.map(<[String]>::to_vec),
            turn_item_types: owned(filter.turn_item_types),
            turn_item_statuses: owned(filter.turn_item_statuses),
            ..ProjectionRecordFilter::default()
        };
        let records = self
            .read(|connection| get_thread_records(connection, thread_id, &fields, &filter))
            .await?;
        Ok(ThreadRecords {
            turn_items: records.turn_items,
            subagents: (records.subagents.iter())
                .map(|task| Subagent {
                    id: text(&task["id"]),
                    provider_instance_id: text(&task["providerInstanceId"]),
                    child_thread_id: optional(&task["childThreadId"]),
                    origin: text(&task["origin"]),
                    status: text(&task["status"]),
                })
                .collect(),
            provider_threads: (records.provider_threads.iter())
                .map(|thread| ProviderThread {
                    provider_instance_id: text(&thread["providerInstanceId"]),
                    status: text(&thread["status"]),
                    pending_background_tasks: list(&thread["pendingBackgroundTasks"]),
                })
                .collect(),
        })
    }

    async fn get_checkpoint_context(
        &self,
        thread_id: &str,
    ) -> Result<CheckpointContext, Self::Error> {
        let context = self
            .read(|connection| get_checkpoint_context(connection, thread_id))
            .await?;
        Ok(CheckpointContext {
            run_statuses: context.runs.into_iter().map(|run| run.status).collect(),
            checkpoint_scope_cwds: (context.checkpoint_scopes.into_iter())
                .map(|scope| scope.cwd)
                .collect(),
        })
    }

    async fn get_provider_sessions(
        &self,
        thread_id: &str,
    ) -> Result<Vec<ProviderSession>, Self::Error> {
        let context = self
            .read(|connection| get_thread_provider_context(connection, thread_id, None))
            .await?;
        Ok((context.provider_sessions.iter())
            .map(|session| ProviderSession {
                cwd: text(&session["cwd"]),
                status: text(&session["status"]),
                supports_multiple_provider_threads_per_session: session["capabilities"]["sessions"]
                    ["supportsMultipleProviderThreadsPerSession"]
                    == true,
            })
            .collect())
    }

    async fn get_project_workspace_root(
        &self,
        project_id: &str,
    ) -> Result<Option<String>, Self::Error> {
        let project = self
            .read(|connection| get_project(connection, project_id, true))
            .await
            .map_err(RestoreSafetyStoreError::Project)?;
        Ok(project.map(|project| project.workspace_root))
    }

    async fn get_restore_isolation_paths(
        &self,
    ) -> Result<Option<Vec<RestoreIsolationPaths>>, Self::Error> {
        let rows = self
            .read(|connection| read_restore_isolation_paths(connection))
            .await?;
        Ok(Some(
            rows.into_iter()
                .map(|row| RestoreIsolationPaths {
                    thread_id: row.thread_id,
                    paths: row.paths,
                })
                .collect(),
        ))
    }
}

#[cfg(test)]
#[path = "checkpoint_restore_stores_tests.rs"]
mod tests;

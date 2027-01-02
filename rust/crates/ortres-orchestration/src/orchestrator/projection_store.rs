//! `ProjectionStoreV2`, the reads that the orchestrator makes. They see what is committed.

use std::collections::HashMap;

use ortres_store::control_reads::contexts::{
    self, DelegatedChildControlRecords, RunningTurnContext, RuntimeResponseContext,
    ThreadProviderContext,
};
use ortres_store::control_reads::{ControlReadError, ReadCause, single_records};
use ortres_store::project_store::{self, ProjectRow, ProjectStoreV2Error};
use ortres_store::recovery_thread_ids::{RecoveryKind, get_recovery_thread_ids};
use ortres_store::thread_records::records::{
    self, ProjectionProviderControlContext, ProjectionProviderControlTarget, ThreadRecords,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use ortres_store::{
    run_checks, shell_snapshot, thread_attachment_ids, thread_counts, thread_lookups,
};
use rusqlite::Connection;
use serde_json::Value;

use super::services::RenderAttachmentIds;
use crate::sql_client::SqlClient;

pub(crate) type Read<T> = Result<T, ControlReadError>;

/// The error for a read that some rows of the thread do not allow.
fn unreadable(thread_id: &str) -> ControlReadError {
    ControlReadError::read(thread_id, ReadCause::Deferred)
}

/// `shellProjectionError` names this instead of a thread.
pub(crate) const SHELL: &str = "thread:shell";

pub(crate) struct ProjectionStore {
    sql: SqlClient,
    render_attachment_ids: RenderAttachmentIds,
}

impl ProjectionStore {
    pub(super) fn new(sql: SqlClient, render_attachment_ids: RenderAttachmentIds) -> Self {
        Self {
            sql,
            render_attachment_ids,
        }
    }

    /// Any other read of `ortres-store`.
    pub(crate) async fn read<T>(&self, statements: impl FnOnce(&Connection) -> T) -> T {
        self.sql.read(statements).await
    }

    /// `listChildrenWithActiveWork`: candidates with a running/queued run, active subagent or
    /// pending turn item, including through their descendant threads, in one query.
    pub(crate) async fn list_children_with_active_work(
        &self,
        thread_ids: &[String],
    ) -> Read<Vec<String>> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; thread_ids.len()].join(", ");
        self.read(|connection| {
            let sql = format!(
                r#"WITH RECURSIVE subtree(root_id, thread_id) AS (
                  SELECT thread_id, thread_id
                  FROM orchestration_v2_projection_threads
                  WHERE thread_id IN ({placeholders})
                  UNION ALL
                  SELECT s.root_id, t.thread_id
                  FROM orchestration_v2_projection_threads AS t
                  JOIN subtree AS s
                    ON json_extract(t.payload_json, '$.lineage.parentThreadId') = s.thread_id
                )
                SELECT DISTINCT s.root_id
                FROM subtree AS s
                WHERE EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_runs AS r
                  WHERE r.thread_id = s.thread_id
                    AND r.status IN ('preparing', 'starting', 'running', 'queued')
                )
                OR EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_subagents AS a
                  WHERE a.thread_id = s.thread_id
                    AND a.status IN ('preparing', 'starting', 'running', 'queued')
                )
                OR EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_turn_items AS i
                  WHERE i.thread_id = s.thread_id
                    AND i.status IN ('pending', 'running', 'waiting')
                    AND i.type IN ('command_execution', 'dynamic_tool', 'subagent', 'link_request')
                )
                ORDER BY s.root_id"#
            );
            let mut statement = connection
                .prepare(&sql)
                .map_err(|_| unreadable(thread_ids.first().map(String::as_str).unwrap_or(SHELL)))?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(thread_ids), |row| {
                    row.get::<_, String>(0)
                })
                .map_err(|_| unreadable(thread_ids.first().map(String::as_str).unwrap_or(SHELL)))?;
            let mut active = Vec::new();
            for row in rows {
                active.push(row.map_err(|_| {
                    unreadable(thread_ids.first().map(String::as_str).unwrap_or(SHELL))
                })?);
            }
            Ok(active)
        })
        .await
    }

    pub(crate) async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<ThreadRecords> {
        self.read(|connection| records::get_thread_records(connection, thread_id, fields, &filter))
            .await
    }

    pub(crate) async fn find_thread(&self, thread_id: &str) -> Read<Option<Value>> {
        self.read(|connection| single_records::find_thread(connection, thread_id))
            .await
    }

    pub(crate) async fn get_thread(&self, thread_id: &str) -> Read<Value> {
        self.read(|connection| single_records::get_thread(connection, thread_id))
            .await
    }

    pub(crate) async fn get_plan(&self, thread_id: &str, plan_id: &str) -> Read<Option<Value>> {
        self.read(|connection| single_records::get_plan(connection, thread_id, plan_id))
            .await
    }

    pub(crate) async fn get_runtime_request(
        &self,
        thread_id: &str,
        request_id: &str,
    ) -> Read<Option<Value>> {
        self.read(|connection| {
            single_records::get_runtime_request(connection, thread_id, request_id)
        })
        .await
    }

    pub(crate) async fn get_run_message(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Read<Option<Value>> {
        self.read(|connection| single_records::get_run_message(connection, thread_id, run_id))
            .await
    }

    pub(crate) async fn get_run(&self, thread_id: &str, run_id: &str) -> Read<Option<Value>> {
        self.read(|connection| single_records::get_run(connection, thread_id, run_id))
            .await
    }

    pub(crate) async fn get_held_queued_runs(&self, thread_id: &str) -> Read<Vec<Value>> {
        self.read(|connection| single_records::get_held_queued_runs(connection, thread_id))
            .await
    }

    pub(crate) async fn get_turn_item(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Read<Option<Value>> {
        self.read(|connection| single_records::get_turn_item(connection, thread_id, item_id))
            .await
    }

    pub(crate) async fn get_messages_by_id(
        &self,
        thread_id: &str,
        message_ids: &[String],
    ) -> Read<HashMap<String, Value>> {
        self.read(|connection| {
            single_records::get_messages_by_id(connection, thread_id, message_ids)
        })
        .await
    }

    pub(crate) async fn get_running_turn_context(
        &self,
        thread_id: &str,
    ) -> Read<RunningTurnContext> {
        self.read(|connection| contexts::get_running_turn_context(connection, thread_id))
            .await
    }

    pub(crate) async fn get_thread_provider_context(
        &self,
        thread_id: &str,
        target_instance_id: Option<&str>,
    ) -> Read<ThreadProviderContext> {
        self.read(|connection| {
            contexts::get_thread_provider_context(connection, thread_id, target_instance_id)
        })
        .await
    }

    pub(crate) async fn get_runtime_response_context(
        &self,
        thread_id: &str,
        request_id: &str,
    ) -> Read<RuntimeResponseContext> {
        self.read(|connection| {
            contexts::get_runtime_response_context(connection, thread_id, request_id)
        })
        .await
    }

    pub(crate) async fn get_run_provider_records(
        &self,
        thread_id: &str,
        run_id: &str,
        node_id: &str,
    ) -> Read<ThreadRecords> {
        self.read(|connection| {
            contexts::get_run_provider_records(connection, thread_id, run_id, node_id)
        })
        .await
    }

    pub(crate) async fn get_run_card_records(
        &self,
        thread_id: &str,
        run_id: &str,
        node_id: &str,
        card_type: &str,
    ) -> Read<ThreadRecords> {
        self.read(|connection| {
            contexts::get_run_card_records(connection, thread_id, run_id, node_id, card_type)
        })
        .await
    }

    pub(crate) async fn get_delegated_child_controls(
        &self,
        child_thread_id: &str,
        task_ids: &[String],
        window_size: u32,
    ) -> Read<DelegatedChildControlRecords> {
        self.read(|connection| {
            contexts::get_delegated_child_controls(
                connection,
                child_thread_id,
                task_ids,
                window_size,
            )
        })
        .await
    }

    pub(crate) async fn get_provider_control_context(
        &self,
        thread_id: &str,
        target: &ProjectionProviderControlTarget,
    ) -> Read<ProjectionProviderControlContext> {
        self.read(|connection| records::get_provider_control_context(connection, thread_id, target))
            .await
    }

    pub(crate) async fn has_run_interrupt_request(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Read<bool> {
        self.read(|connection| run_checks::has_run_interrupt_request(connection, thread_id, run_id))
            .await
            .ok_or_else(|| unreadable(thread_id))?
            .ok_or_else(|| ControlReadError::thread_not_found(thread_id))
    }

    pub(crate) async fn can_start_queued_run(&self, thread_id: &str) -> Read<bool> {
        self.read(|connection| run_checks::can_start_queued_run(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))?
            .ok_or_else(|| ControlReadError::thread_not_found(thread_id))
    }

    pub(crate) async fn has_pending_delegated_completion(
        &self,
        child_thread_id: &str,
    ) -> Read<bool> {
        self.read(|connection| {
            run_checks::has_pending_delegated_completion(connection, child_thread_id)
        })
        .await
        .ok_or_else(|| unreadable(child_thread_id))
    }

    pub(crate) async fn get_next_turn_item_ordinal(&self, thread_id: &str) -> Read<i64> {
        self.read(|connection| thread_counts::next_turn_item_ordinal(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn get_subagent_count(&self, thread_id: &str) -> Read<i64> {
        self.read(|connection| thread_counts::subagent_count(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn get_message_count(&self, thread_id: &str) -> Read<i64> {
        self.read(|connection| thread_counts::message_count(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn get_run_count(&self, thread_id: &str) -> Read<i64> {
        self.read(|connection| thread_counts::run_count(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn count_threads(&self) -> Read<i64> {
        self.read(thread_counts::count_threads)
            .await
            .ok_or_else(|| unreadable(SHELL))
    }

    pub(crate) async fn list_app_owned_child_thread_ids(
        &self,
        thread_id: &str,
    ) -> Read<Vec<String>> {
        self.read(|connection| thread_lookups::app_owned_child_thread_ids(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn list_active_subagent_thread_ids(&self) -> Read<Vec<String>> {
        self.read(thread_lookups::active_subagent_thread_ids)
            .await
            .ok_or_else(|| unreadable(SHELL))
    }

    pub(crate) async fn find_guest_share_thread_id(&self, share_id: &str) -> Read<Option<String>> {
        self.read(|connection| thread_lookups::guest_share_thread_id(connection, share_id))
            .await
            .ok_or_else(|| unreadable(SHELL))
    }

    pub(crate) async fn get_thread_attachment_ids(&self, thread_id: &str) -> Read<Vec<String>> {
        let render = &self.render_attachment_ids;
        self.read(|connection| {
            thread_attachment_ids::get_thread_attachment_ids(
                connection,
                thread_id,
                false,
                &|thread_id, items| render(thread_id, items),
            )
        })
        .await
        .ok_or_else(|| unreadable(thread_id))
    }

    pub(crate) async fn get_recovery_thread_ids(&self, kind: RecoveryKind) -> Read<Vec<String>> {
        self.read(|connection| get_recovery_thread_ids(connection, kind, None, None))
            .await
            .ok_or_else(|| unreadable(SHELL))
    }

    pub(crate) async fn get_thread_shell(&self, thread_id: &str) -> Read<Option<Value>> {
        self.read(|connection| shell_snapshot::get_thread_shell_by_value(connection, thread_id))
            .await
            .ok_or_else(|| unreadable(thread_id))
    }

    /// `projects.get(projectId)`.
    pub(crate) async fn get_project(
        &self,
        project_id: &str,
    ) -> Result<Option<ProjectRow>, ProjectStoreV2Error> {
        self.read(|connection| project_store::get_project(connection, project_id, false))
            .await
    }
}

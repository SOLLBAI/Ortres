//! `getCheckpointCaptureContext` of `ProjectionStore.ts`.

use rusqlite::{Connection, OptionalExtension, Params, params};
use serde_json::Value;

use super::single_records::{one, rows};
use super::{ControlReadError, control_read_error, in_read_transaction};
use crate::projection_provider_payloads::{
    decode_checkpoint_scope_payload, decode_provider_thread_payload,
};
use crate::projection_run_payloads::{decode_node_payload, decode_run_payload};
use crate::thread_records::providers::NODES_OWNING_PROVIDER_THREADS;

/// A checkpoint that a retried capture leaves as it is.
const PRESERVED_CHECKPOINT: &str =
    "(status = 'ready' OR (status IN ('missing', 'error') AND run_id IS NOT NULL))";

/// `ProjectionCheckpointCaptureContext`. The records are in their stored form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointCaptureContext {
    pub project_id: String,
    pub worktree_path: Option<String>,
    pub side_chat: bool,
    pub run: Option<Value>,
    pub root_node: Option<Value>,
    pub scope: Option<Value>,
    pub provider_thread: Option<Value>,
    pub preserved_checkpoint_ordinals: Vec<i64>,
    /// The scopes that the thread's tracked repositories already have.
    pub repository_scopes: Vec<Value>,
    /// Those with a checkpoint of how the run found them.
    pub repository_scopes_with_baseline: Vec<String>,
}

type Read<T> = Result<T, ControlReadError>;

pub fn get_checkpoint_capture_context(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
    scope_id: &str,
) -> Read<CheckpointCaptureContext> {
    in_read_transaction(connection, thread_id, |connection| {
        read(connection, thread_id, run_id, scope_id)
    })
}

fn column<T: rusqlite::types::FromSql>(
    connection: &Connection,
    thread_id: &str,
    sql: &str,
    params: impl Params,
) -> Read<Vec<T>> {
    connection
        .prepare_cached(sql)
        .and_then(|mut statement| statement.query_map(params, |row| row.get(0))?.collect())
        .map_err(control_read_error(thread_id))
}

fn read(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
    scope_id: &str,
) -> Read<CheckpointCaptureContext> {
    let (side_chat, project_id, worktree_path) = connection
        .prepare_cached(
            "SELECT json_extract(payload_json, '$.lineage.sideChat'),
              json_extract(payload_json, '$.projectId'),
              json_extract(payload_json, '$.worktreePath')
            FROM orchestration_v2_projection_threads WHERE thread_id = ?1 LIMIT 1",
        )
        .and_then(|mut statement| {
            statement
                .query_row([thread_id], |row| {
                    Ok((row.get::<_, Option<i64>>(0)?, row.get(1)?, row.get(2)?))
                })
                .optional()
        })
        .map_err(control_read_error(thread_id))?
        .ok_or_else(|| ControlReadError::thread_not_found(thread_id))?;
    let run = one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_runs
            WHERE thread_id = ?1 AND run_id = ?2",
        [thread_id, run_id],
        decode_run_payload,
    )?;
    let of_run = |key: &str| run.as_ref().and_then(|run| run[key].as_str());
    let root_node = one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_nodes
            WHERE thread_id = ?1 AND node_id = ?2",
        params![thread_id, of_run("rootNodeId")],
        decode_node_payload,
    )?;
    let scope = one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
            WHERE thread_id = ?1 AND scope_id = ?2",
        [thread_id, scope_id],
        decode_checkpoint_scope_payload,
    )?;
    let provider_thread = one(
        connection,
        thread_id,
        &format!(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
            WHERE provider_thread_id = ?2
              AND (thread_id = ?1
                OR owner_node_id IN ({NODES_OWNING_PROVIDER_THREADS})
                OR provider_thread_id IN (SELECT provider_thread_id FROM orchestration_v2_projection_subagents WHERE thread_id = ?1))"
        ),
        params![thread_id, of_run("providerThreadId")],
        decode_provider_thread_payload,
    )?;
    let preserved_checkpoint_ordinals = column(
        connection,
        thread_id,
        &format!(
            "SELECT ordinal_within_scope FROM orchestration_v2_projection_checkpoints
            WHERE thread_id = ?1 AND scope_id = ?2 AND {PRESERVED_CHECKPOINT}"
        ),
        [thread_id, scope_id],
    )?;
    let repository_scopes = rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
            WHERE thread_id = ?1 AND kind = 'manual' ORDER BY scope_id ASC",
        [thread_id],
        decode_checkpoint_scope_payload,
    )?;
    let ordinal = run.as_ref().and_then(|run| run["ordinal"].as_i64());
    let repository_scopes_with_baseline = column(
        connection,
        thread_id,
        &format!(
            "SELECT scope_id FROM orchestration_v2_projection_checkpoints
            WHERE thread_id = ?1 AND ordinal_within_scope = ?2
              AND scope_id IN (SELECT scope_id FROM orchestration_v2_projection_checkpoint_scopes
                WHERE thread_id = ?1 AND kind = 'manual')
              AND {PRESERVED_CHECKPOINT}"
        ),
        params![thread_id, (ordinal.unwrap_or(0) - 1).max(0)],
    )?;
    Ok(CheckpointCaptureContext {
        project_id,
        worktree_path,
        side_chat: side_chat == Some(1),
        run,
        root_node,
        scope,
        provider_thread,
        preserved_checkpoint_ordinals,
        repository_scopes,
        repository_scopes_with_baseline,
    })
}

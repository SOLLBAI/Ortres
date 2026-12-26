//! `getCheckpointRollbackContext` of `ProjectionStore.ts`.

use rusqlite::{Connection, params};
use serde_json::Value;

use super::single_records::{get_thread, one, rows};
use super::{ControlReadError, ReadCause, control_read_error, in_read_transaction};
use crate::payload_scalars::trimmed_non_empty;
use crate::projection_provider_payloads::{
    decode_checkpoint_payload, decode_checkpoint_scope_payload, decode_provider_session_payload,
    decode_provider_thread_payload, decode_provider_turn_payload,
};
use crate::projection_run_payloads::{decode_node_payload, decode_run_payload};
use crate::thread_records::providers::NODES_OWNING_PROVIDER_THREADS;

/// What the rollback asks about.
#[derive(Debug, Clone, Copy)]
pub struct CheckpointRollbackTarget<'a> {
    pub provider_thread_id: &'a str,
    pub checkpoint_id: &'a str,
    pub scope_id: &'a str,
}

/// The attempt of the run the checkpoint was taken after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackTargetAttempt {
    pub id: String,
    pub provider_turn_id: Option<String>,
}

/// `ProjectionCheckpointRollbackContext`. Everything after `scope` is empty when the four before it
/// do not describe a rollback that could run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointRollbackContext {
    pub thread: Value,
    pub provider_thread: Option<Value>,
    pub checkpoint: Option<Value>,
    pub scope: Option<Value>,
    pub provider_session: Option<Value>,
    pub target_attempt: Option<RollbackTargetAttempt>,
    pub provider_turns: Vec<Value>,
    pub rolled_back_attempt_ids: Vec<String>,
    pub runs_to_rollback: Vec<Value>,
    pub root_nodes: Vec<Value>,
    /// Ready checkpoints of the target scope and of repository scopes that the rollback discards.
    pub stale_checkpoints: Vec<Value>,
}

type Read<T> = Result<T, ControlReadError>;

pub fn get_checkpoint_rollback_context(
    connection: &Connection,
    thread_id: &str,
    target: CheckpointRollbackTarget<'_>,
) -> Read<CheckpointRollbackContext> {
    in_read_transaction(connection, thread_id, |connection| {
        read(connection, thread_id, target)
    })
}

fn read(
    connection: &Connection,
    thread_id: &str,
    target: CheckpointRollbackTarget<'_>,
) -> Read<CheckpointRollbackContext> {
    let thread = get_thread(connection, thread_id)?;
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
        [thread_id, target.provider_thread_id],
        decode_provider_thread_payload,
    )?;
    let checkpoint = one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoints
            WHERE thread_id = ?1 AND checkpoint_id = ?2",
        [thread_id, target.checkpoint_id],
        decode_checkpoint_payload,
    )?;
    let scope = one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
            WHERE thread_id = ?1 AND scope_id = ?2",
        [thread_id, target.scope_id],
        decode_checkpoint_scope_payload,
    )?;
    let mut context = CheckpointRollbackContext {
        thread,
        provider_thread,
        checkpoint,
        scope,
        ..CheckpointRollbackContext::default()
    };
    let (Some(provider_thread), Some(checkpoint), Some(scope)) = (
        &context.provider_thread,
        &context.checkpoint,
        &context.scope,
    ) else {
        return Ok(context);
    };
    let thread = &context.thread;
    let Some(provider_session_id) = provider_thread["providerSessionId"].as_str() else {
        return Ok(context);
    };
    if checkpoint["scopeId"] != scope["id"]
        || checkpoint["status"] == "stale"
        || provider_thread["id"] != thread["activeProviderThreadId"]
        || provider_thread["providerInstanceId"] != thread["modelSelection"]["instanceId"]
    {
        return Ok(context);
    }
    let scope_id = scope["id"].as_str().unwrap_or_default();
    let target_ordinal = checkpoint["appRunOrdinal"].as_i64().unwrap_or(0);

    let attempts: Vec<(Option<String>, Option<String>)> = connection
        .prepare_cached(
            "SELECT attempt.attempt_id, attempt.provider_turn_id
            FROM orchestration_v2_projection_run_attempts AS attempt
            JOIN orchestration_v2_projection_runs AS run
              ON attempt.attempt_id = json_extract(run.payload_json, '$.activeAttemptId')
            WHERE run.thread_id = ?1 AND run.ordinal = ?2
              AND run.status != 'rolled_back' AND attempt.thread_id = ?1",
        )
        .and_then(|mut statement| {
            statement
                .query_map(params![thread_id, target_ordinal], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect()
        })
        .map_err(control_read_error(thread_id))?;
    let runs_to_rollback = rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_runs
            WHERE thread_id = ?1 AND ordinal > ?2
              AND status IN ('completed', 'interrupted', 'failed', 'cancelled')
            ORDER BY ordinal ASC",
        params![thread_id, target_ordinal],
        decode_run_payload,
    )?;
    let provider_session = one(
        connection,
        thread_id,
        "SELECT session.payload_json
            FROM orchestration_v2_projection_provider_sessions AS session
            JOIN orchestration_v2_projection_provider_session_bindings AS binding
              ON binding.provider_session_id = session.provider_session_id
            WHERE binding.thread_id = ?1
              AND session.provider_session_id = ?2",
        [thread_id, provider_session_id],
        decode_provider_session_payload,
    )?;
    let rolled_back_attempt_ids: Vec<String> = connection
        .prepare_cached(
            "SELECT attempt.attempt_id
            FROM orchestration_v2_projection_run_attempts AS attempt
            JOIN orchestration_v2_projection_runs AS run ON run.run_id = attempt.run_id
            WHERE run.thread_id = ?1 AND run.status = 'rolled_back'
              AND attempt.thread_id = ?1",
        )
        .and_then(|mut statement| {
            statement
                .query_map([thread_id], |row| row.get(0))?
                .collect()
        })
        .map_err(control_read_error(thread_id))?;
    let stale_checkpoints = rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoints
            WHERE thread_id = ?1 AND status = 'ready'
              AND ((scope_id = ?2 AND app_run_ordinal > ?3)
                -- Repository checkpoints carry no app run ordinal; theirs is the run's ordinal.
                OR (ordinal_within_scope > ?3 AND scope_id IN (
                  SELECT scope_id FROM orchestration_v2_projection_checkpoint_scopes
                  WHERE thread_id = ?1 AND kind = 'manual')))
            ORDER BY scope_id = ?2 DESC, scope_id ASC, ordinal_within_scope ASC",
        params![thread_id, scope_id, target_ordinal],
        decode_checkpoint_payload,
    )?;

    // `decodeRollbackTargetAttempts` decodes every row, and only the first is used.
    let attempts = attempts
        .into_iter()
        .map(|(id, provider_turn_id)| {
            let rejected = || ControlReadError::read(thread_id, ReadCause::Rejected);
            let decoded = |id: String| trimmed_non_empty(&Value::String(id)).ok_or_else(rejected);
            Ok(RollbackTargetAttempt {
                id: decoded(id.ok_or_else(rejected)?)?,
                provider_turn_id: provider_turn_id.map(decoded).transpose()?,
            })
        })
        .collect::<Read<Vec<_>>>()?;
    let target_attempt = attempts.into_iter().next();

    let root_node_ids: Vec<&str> = runs_to_rollback
        .iter()
        .filter_map(|run| run["rootNodeId"].as_str())
        .collect();
    let root_nodes = rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_nodes
            WHERE thread_id = ?1 AND node_id IN (SELECT value FROM json_each(?2))
            ORDER BY node_id ASC",
        params![thread_id, Value::from(root_node_ids).to_string()],
        decode_node_payload,
    )?;
    let provider_turns = rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_provider_turns
            WHERE thread_id = ?1 AND (
              provider_thread_id = ?2
              OR provider_turn_id = ?3
              OR run_attempt_id = ?4)
            ORDER BY provider_thread_id ASC, ordinal ASC",
        params![
            thread_id,
            provider_thread["id"].as_str(),
            target_attempt
                .as_ref()
                .and_then(|attempt| attempt.provider_turn_id.as_deref()),
            target_attempt.as_ref().map(|attempt| attempt.id.as_str()),
        ],
        decode_provider_turn_payload,
    )?;

    context.target_attempt = target_attempt;
    context.runs_to_rollback = runs_to_rollback;
    context.provider_session = provider_session;
    context.rolled_back_attempt_ids = rolled_back_attempt_ids;
    context.root_nodes = root_nodes;
    context.provider_turns = provider_turns;
    context.stale_checkpoints = stale_checkpoints;
    Ok(context)
}

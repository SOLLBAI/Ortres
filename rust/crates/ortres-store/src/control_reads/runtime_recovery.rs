//! `getRuntimeRecoveryProjection` of `ProjectionStore.ts`: what a restarted server needs of a
//! thread to settle the work it lost, without the thread's settled history.

use rusqlite::Connection;

use super::single_records::{get_thread, rows};
use super::{ControlReadError, in_read_transaction};
use crate::projection_provider_payloads::{
    decode_provider_session_payload, decode_provider_thread_payload, decode_provider_turn_payload,
    decode_runtime_request_payload,
};
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_node_payload, decode_run_attempt_payload,
    decode_run_payload, decode_subagent_payload,
};
use crate::thread_records::records::ThreadRecords;
use crate::turn_item_payload::decode_turn_item_payload;

const LIVE_RUNS: &str = "SELECT run_id FROM orchestration_v2_projection_runs
                WHERE thread_id = ?1
                  AND status IN ('queued', 'preparing', 'starting', 'running', 'waiting')";

const PROVIDER_THREADS_OF_LIVE_RUNS: &str = "SELECT run.provider_thread_id
                FROM orchestration_v2_projection_runs AS run
                WHERE run.thread_id = ?1
                  AND run.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')";

const LIVE_RUNLESS_ROOT_TURNS: &str = "SELECT node_id FROM orchestration_v2_projection_nodes
                WHERE thread_id = ?1
                  AND run_id IS NULL
                  AND kind = 'root_turn'
                  AND status IN ('pending', 'running', 'waiting')";

const LIVE_SUBAGENT_ITEMS: &str = "SELECT json_extract(item.payload_json, '$.subagentId')
                FROM orchestration_v2_projection_turn_items AS item
                WHERE item.thread_id = ?1 AND item.type = 'subagent'
                  AND item.status IN ('pending', 'running', 'waiting')";

const RUNS: &str = "SELECT payload_json FROM orchestration_v2_projection_runs AS run
              WHERE run.thread_id = ?1
                AND (
                  run.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
                  OR run.run_id = (
                    SELECT latest.run_id FROM orchestration_v2_projection_runs AS latest
                    WHERE latest.thread_id = ?1
                    ORDER BY latest.ordinal DESC LIMIT 1
                  )
                  -- Retain the latest ended run for each provider thread with lost
                  -- background work, including owners used before a handoff. An
                  -- unfinished run is read above and may prove never started.
                  OR run.run_id IN (
                    SELECT (
                      SELECT ended.run_id FROM orchestration_v2_projection_runs AS ended
                      WHERE ended.thread_id = ?1
                        AND ended.provider_thread_id = roster.provider_thread_id
                        AND ended.status NOT IN (
                          'queued', 'preparing', 'starting', 'running', 'waiting', 'rolled_back'
                        )
                        -- A run that never started (see neverStarted) owns no work.
                        AND NOT (
                          json_type(ended.payload_json, '$.startedAt') = 'null'
                          AND json_type(ended.payload_json, '$.restartContinuationOfRunId') IS NULL
                        )
                      ORDER BY ended.completed_at IS NULL DESC, ended.completed_at DESC,
                        ended.ordinal DESC
                      LIMIT 1
                    )
                    FROM orchestration_v2_projection_provider_threads AS roster
                    WHERE roster.thread_id = ?1
                      AND CASE WHEN json_valid(roster.payload_json)
                        THEN json_array_length(roster.payload_json, '$.pendingBackgroundTasks') > 0
                        ELSE 0 END
                  )
                  OR run.run_id IN (
                    SELECT item.run_id FROM orchestration_v2_projection_turn_items AS item
                    WHERE item.thread_id = ?1
                      AND item.type IN ('command_execution', 'dynamic_tool', 'subagent')
                      AND item.status IN ('pending', 'running', 'waiting')
                      AND item.run_id IS NOT NULL
                  )
                )
              ORDER BY run.ordinal ASC";

const RUNTIME_REQUESTS: &str =
    "SELECT payload_json FROM orchestration_v2_projection_runtime_requests
              WHERE thread_id = ?1 AND status = 'pending'
              ORDER BY created_at ASC, runtime_request_id ASC";

// CROSS JOIN keeps empty run cohorts out of message history; the run index bounds each lookup.
const MESSAGES: &str = "SELECT message.payload_json
              FROM orchestration_v2_projection_runs AS message_run
              CROSS JOIN orchestration_v2_projection_messages AS message
                INDEXED BY orchestration_v2_projection_messages_run_idx ON message.run_id = message_run.run_id
              WHERE message_run.thread_id = ?1
                AND message_run.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
                AND message.thread_id = ?1 AND message.streaming = 1
              ORDER BY message.created_at ASC, message.message_id ASC";

fn attempts() -> String {
    format!(
        "SELECT attempt.payload_json
              FROM orchestration_v2_projection_run_attempts AS attempt
              WHERE attempt.thread_id = ?1
                AND attempt.run_id IN ({LIVE_RUNS})
              ORDER BY attempt.run_id ASC, attempt.attempt_ordinal ASC"
    )
}

fn nodes() -> String {
    format!(
        "SELECT node.payload_json FROM orchestration_v2_projection_nodes AS node
                INDEXED BY orchestration_v2_projection_nodes_live_idx
              WHERE node.thread_id = ?1
                AND node.status IN ('pending', 'starting', 'running', 'waiting')
                AND (
                  (node.run_id IS NULL AND node.kind = 'root_turn')
                  OR node.node_id IN (
                    SELECT node_id FROM orchestration_v2_projection_runtime_requests
                    WHERE thread_id = ?1 AND status = 'pending' AND kind = 'user_input'
                  )
                  OR node.run_id IN ({LIVE_RUNS})
                  OR node.node_id IN (
                    SELECT item.node_id FROM orchestration_v2_projection_turn_items AS item
                    WHERE item.thread_id = ?1
                      AND item.type IN ('command_execution', 'dynamic_tool', 'subagent')
                      AND item.status IN ('pending', 'running', 'waiting')
                  )
                  OR node.node_id IN ({LIVE_SUBAGENT_ITEMS})
                  OR node.node_id IN (
                    SELECT subagent_id FROM orchestration_v2_projection_subagents
                    WHERE thread_id = ?1 AND origin = 'provider_native'
                      AND status IN ('pending', 'running', 'waiting')
                  )
                )
              ORDER BY COALESCE(node.started_at, ''), node.node_id ASC"
    )
}

fn subagents() -> String {
    format!(
        "SELECT subagent.payload_json FROM orchestration_v2_projection_subagents AS subagent
              WHERE subagent.thread_id = ?1
                AND subagent.status IN ('pending', 'starting', 'running', 'waiting')
                AND (
                  subagent.origin = 'provider_native'
                  OR subagent.run_id IN ({LIVE_RUNS})
                  OR subagent.subagent_id IN ({LIVE_SUBAGENT_ITEMS})
                )
              ORDER BY COALESCE(subagent.started_at, ''), subagent.subagent_id ASC"
    )
}

fn provider_sessions() -> String {
    format!(
        "SELECT session.payload_json
              FROM orchestration_v2_projection_provider_sessions AS session
              WHERE (
                  session.provider_session_id IN (
                    SELECT binding.provider_session_id
                    FROM orchestration_v2_projection_provider_session_bindings AS binding
                    WHERE binding.thread_id = ?1
                  )
                  AND (
                    session.status NOT IN ('stopped', 'error')
                    OR (session.status = 'error' AND CASE WHEN json_valid(session.payload_json)
                      THEN json_array_length(session.payload_json, '$.extensionStatuses') > 0
                      ELSE 0 END)
                    OR session.provider_session_id IN (
                      SELECT provider_thread.provider_session_id
                      FROM orchestration_v2_projection_provider_threads AS provider_thread
                      WHERE provider_thread.provider_thread_id IN ({PROVIDER_THREADS_OF_LIVE_RUNS})
                    )
                  )
                )
                -- This thread detached it, which keeps its status. Its process
                -- did not outlive the server either, so recovery stops it.
                OR (
                  session.thread_id = ?1
                  AND session.status NOT IN ('stopped', 'error')
                  AND NOT EXISTS (
                    SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS binding
                    WHERE binding.provider_session_id = session.provider_session_id
                  )
                )
              ORDER BY session.updated_at ASC, session.provider_session_id ASC"
    )
}

fn provider_threads() -> String {
    format!(
        "SELECT provider_thread.payload_json
              FROM orchestration_v2_projection_provider_threads AS provider_thread
              WHERE provider_thread.provider_thread_id IN (
                  SELECT provider_thread_id FROM orchestration_v2_projection_provider_threads
                  WHERE thread_id = ?1
                  UNION
                  -- Start with non-null owners; a thread can have a large settled node history.
                  SELECT owned.provider_thread_id
                  FROM orchestration_v2_projection_provider_threads AS owned
                    INDEXED BY orchestration_v2_projection_provider_threads_owner_idx
                  CROSS JOIN orchestration_v2_projection_nodes AS owner
                    ON owner.node_id = owned.owner_node_id
                  WHERE owned.owner_node_id IS NOT NULL AND owner.thread_id = ?1
                  UNION
                  SELECT provider_thread_id FROM orchestration_v2_projection_subagents
                  WHERE thread_id = ?1 AND provider_thread_id IS NOT NULL
                    AND origin = 'provider_native'
                )
                AND (
                  provider_thread.status = 'active'
                  OR CASE WHEN json_valid(provider_thread.payload_json)
                    THEN json_array_length(provider_thread.payload_json, '$.pendingBackgroundTasks') > 0
                    ELSE 0 END
                  OR provider_thread.provider_thread_id IN ({PROVIDER_THREADS_OF_LIVE_RUNS})
                  OR provider_thread.provider_thread_id IN (
                    SELECT item.provider_thread_id
                    FROM orchestration_v2_projection_turn_items AS item
                    WHERE item.thread_id = ?1
                      AND item.status IN ('pending', 'running', 'waiting')
                  )
                  -- A native subagent's item names its own provider thread; the
                  -- run that waits on it (see awaitingProviderThreadId) is woken.
                  OR provider_thread.provider_thread_id IN (
                    SELECT run.provider_thread_id
                    FROM orchestration_v2_projection_turn_items AS item
                    JOIN orchestration_v2_projection_runs AS run ON run.run_id = item.run_id
                    WHERE item.thread_id = ?1
                      AND item.status IN ('pending', 'running', 'waiting')
                  )
                )
              ORDER BY COALESCE(provider_thread.first_run_ordinal, 0), provider_thread.provider_thread_id ASC"
    )
}

fn provider_turns() -> String {
    format!(
        "SELECT provider_turn.payload_json
              FROM orchestration_v2_projection_provider_turns AS provider_turn
              WHERE provider_turn.thread_id = ?1
                AND provider_turn.status IN ('pending', 'starting', 'running', 'waiting')
                AND (
                  provider_turn.run_attempt_id IN (
                    SELECT attempt_id FROM orchestration_v2_projection_run_attempts
                    WHERE thread_id = ?1
                      AND run_id IN ({LIVE_RUNS})
                  )
                  OR (
                    provider_turn.run_attempt_id IS NULL
                    AND provider_turn.node_id IN ({LIVE_RUNLESS_ROOT_TURNS})
                  )
                )
              ORDER BY provider_turn.provider_thread_id ASC, provider_turn.ordinal ASC"
    )
}

fn turn_items() -> String {
    format!(
        "SELECT item.payload_json FROM orchestration_v2_projection_turn_items AS item
              WHERE item.thread_id = ?1
                AND item.status IN ('pending', 'running', 'waiting')
                AND (
                  item.run_id IN ({LIVE_RUNS})
                  OR item.type IN ('command_execution', 'dynamic_tool', 'subagent')
                  OR (
                    item.type = 'user_input_request'
                    AND json_extract(item.payload_json, '$.requestId') IN (
                      SELECT runtime_request_id FROM orchestration_v2_projection_runtime_requests
                      WHERE thread_id = ?1 AND status = 'pending' AND kind = 'user_input'
                    )
                  )
                  OR (
                    item.run_id IS NULL
                    AND item.node_id IN ({LIVE_RUNLESS_ROOT_TURNS})
                  )
                )
              ORDER BY item.ordinal ASC, item.turn_item_id ASC"
    )
}

/// `getRuntimeRecoveryProjection`. The collections that recovery does not use are empty.
pub fn get_runtime_recovery_projection(
    connection: &Connection,
    thread_id: &str,
) -> Result<ThreadRecords, ControlReadError> {
    in_read_transaction(connection, thread_id, |connection| {
        let read = |sql: &str, decode: fn(&str) -> ProjectionPayload| {
            rows(connection, thread_id, sql, [thread_id], decode)
        };
        Ok(ThreadRecords {
            thread: get_thread(connection, thread_id)?,
            runs: read(RUNS, decode_run_payload)?,
            attempts: read(&attempts(), decode_run_attempt_payload)?,
            nodes: read(&nodes(), decode_node_payload)?,
            subagents: read(&subagents(), decode_subagent_payload)?,
            provider_sessions: read(&provider_sessions(), decode_provider_session_payload)?,
            provider_threads: read(&provider_threads(), decode_provider_thread_payload)?,
            provider_turns: read(&provider_turns(), decode_provider_turn_payload)?,
            runtime_requests: read(RUNTIME_REQUESTS, decode_runtime_request_payload)?,
            messages: read(MESSAGES, decode_message_payload)?,
            turn_items: read(&turn_items(), |row| decode_turn_item_payload(row).into())?,
            ..ThreadRecords::default()
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

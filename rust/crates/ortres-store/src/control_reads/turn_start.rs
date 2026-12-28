//! `getTurnStartContext` and `getTurnStartHistory` of `ProjectionStore.ts`: what a provider turn
//! needs of its thread to start, without the thread's transcript.

use ortres_shared::orchestration_v2_manual_continuation::{
    OrchestrationV2ProviderTurn, OrchestrationV2Run, OrchestrationV2RunAttempt,
    OrchestrationV2ThreadProjection, unsent_manual_continuation_source,
};
use rusqlite::{Connection, params};
use serde_json::Value;

use super::single_records::{get_thread, rows};
use super::{ControlReadError, control_read_error, in_read_transaction};
use crate::deferred_command_message::{
    DEFERRED_COMMAND_MESSAGE_CONDITION, JAVASCRIPT_TRIM_WHITESPACE,
};
use crate::projection_provider_payloads::{
    decode_checkpoint_scope_payload, decode_context_handoff_payload,
    decode_context_transfer_payload, decode_provider_session_payload,
    decode_provider_thread_payload, decode_provider_turn_payload,
};
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_node_payload, decode_run_attempt_payload,
    decode_run_payload, decode_subagent_payload,
};
use crate::thread_records::records::ThreadRecords;
use crate::turn_item_payload::decode_turn_item_payload;

/// What `getTurnStartContext` answers. `runs`, `attempts`, `nodes`, `subagents`,
/// `provider_sessions`, `provider_threads`, `provider_turns`, `messages`, `checkpoint_scopes`,
/// `context_handoffs`, `context_transfers` and `turn_items` are read; the rest stays empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnStartContext {
    pub records: ThreadRecords,
    pub has_conversation: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn owned(value: &Value, key: &str) -> Option<String> {
    text(value, key).map(str::to_owned)
}

/// A fork inherits its source's history before it has messages of its own, unless a portable
/// handoff's budget left none of that history to deliver.
fn inherits_fork_conversation(thread: &Value, transfers: &[Value], handoffs: &[Value]) -> bool {
    if text(&thread["forkedFrom"], "type") != Some("run") {
        return false;
    }
    let fork = transfers.iter().find(|transfer| {
        text(transfer, "type") == Some("fork") && transfer["targetThreadId"] == thread["id"]
    });
    let resolution = fork.map_or(&Value::Null, |transfer| &transfer["resolution"]);
    text(resolution, "strategy") != Some("portable_context")
        || handoffs.iter().any(|handoff| {
            handoff["id"] == resolution["contextHandoffId"]
                && handoff["history"]["messages"]
                    .as_array()
                    .is_some_and(|messages| !messages.is_empty())
        })
}

/// `unsentManualContinuationSource` over stored records.
fn unsent_source_id(
    run_id: &str,
    runs: &[Value],
    attempts: &[Value],
    provider_turns: &[Value],
) -> Option<String> {
    let projection = OrchestrationV2ThreadProjection {
        runs: (runs.iter())
            .filter_map(|run| {
                Some(OrchestrationV2Run {
                    id: owned(run, "id")?,
                    manual_continuation_of_run_id: owned(run, "manualContinuationOfRunId"),
                })
            })
            .collect(),
        attempts: (attempts.iter())
            .filter_map(|attempt| {
                Some(OrchestrationV2RunAttempt {
                    id: owned(attempt, "id")?,
                    run_id: owned(attempt, "runId")?,
                    attempt_ordinal: attempt["attemptOrdinal"].as_i64()?,
                    reason: owned(attempt, "reason")?,
                })
            })
            .collect(),
        provider_turns: (provider_turns.iter())
            .map(|turn| OrchestrationV2ProviderTurn {
                run_attempt_id: owned(turn, "runAttemptId"),
                prompt_dropped: turn["promptDropped"].as_bool(),
            })
            .collect(),
    };
    let run = projection.runs.iter().find(|run| run.id == run_id);
    unsent_manual_continuation_source(run, &projection).map(|source| source.id.clone())
}

fn id_list<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    Value::from(ids.collect::<Vec<_>>()).to_string()
}

/// `getTurnStartContext`.
pub fn get_turn_start_context(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Result<TurnStartContext, ControlReadError> {
    in_read_transaction(connection, thread_id, |connection| {
        let thread = get_thread(connection, thread_id)?;
        let of_thread = |sql: &str, decode: fn(&str) -> ProjectionPayload| {
            rows(connection, thread_id, sql, [thread_id], decode)
        };
        let runs = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1 ORDER BY ordinal ASC",
            decode_run_payload,
        )?;
        let attempts = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_run_attempts
              WHERE thread_id = ?1 ORDER BY run_id ASC, attempt_ordinal ASC",
            decode_run_attempt_payload,
        )?;
        let nodes = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_nodes
              -- Look up the root node by key, not every node in the thread.
              INDEXED BY sqlite_autoindex_orchestration_v2_projection_nodes_1
              WHERE thread_id = ?1 AND node_id IN (
                SELECT json_extract(payload_json, '$.rootNodeId')
                FROM orchestration_v2_projection_runs WHERE thread_id = ?1 AND run_id = ?2
              ) ORDER BY node_id ASC",
            [thread_id, run_id],
            decode_node_payload,
        )?;
        // Only the completed provider-native ones are routed. A long thread holds thousands of
        // delegated ones.
        let subagents = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_subagents
              WHERE thread_id = ?1 AND origin = 'provider_native' AND status = 'completed'
              ORDER BY subagent_id ASC",
            decode_subagent_payload,
        )?;
        let provider_threads = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
              WHERE thread_id = ?1
              ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC",
            decode_provider_thread_payload,
        )?;
        let provider_turns = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
              WHERE thread_id = ?1 ORDER BY provider_thread_id ASC, ordinal ASC",
            decode_provider_turn_payload,
        )?;
        let scope_ids = id_list(
            nodes
                .iter()
                .filter_map(|node| text(node, "checkpointScopeId")),
        );
        let checkpoint_scopes = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
              WHERE thread_id = ?1 AND scope_id IN (SELECT value FROM json_each(?2))
              ORDER BY ordinal_within_parent ASC, scope_id ASC",
            [thread_id, &scope_ids],
            decode_checkpoint_scope_payload,
        )?;
        let context_handoffs = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_context_handoffs
              WHERE thread_id = ?1 ORDER BY rowid ASC",
            decode_context_handoff_payload,
        )?;
        // The fork into this thread and the transfers its handoffs came from, not the thousands of
        // delegated results.
        let context_transfers = of_thread(
            "SELECT payload_json FROM orchestration_v2_projection_context_transfers
              WHERE (target_thread_id = ?1 AND type = 'fork')
                OR context_transfer_id IN (
                  SELECT json_extract(payload_json, '$.transferId')
                  FROM orchestration_v2_projection_context_handoffs WHERE thread_id = ?1
                )
              ORDER BY rowid ASC",
            decode_context_transfer_payload,
        )?;
        let turn_items = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
              -- Look up one run's items by key, not by walking the thread's whole history.
              INDEXED BY orchestration_v2_projection_turn_items_run_ordinal_idx
              WHERE thread_id = ?1 AND run_id = ?2 ORDER BY ordinal ASC, turn_item_id ASC",
            [thread_id, run_id],
            decode_turn_item_payload,
        )?;
        let provider_sessions = of_thread(
            "SELECT sessions.payload_json FROM orchestration_v2_projection_provider_sessions AS sessions
              INNER JOIN orchestration_v2_projection_provider_session_bindings AS bindings
                ON bindings.provider_session_id = sessions.provider_session_id
              WHERE bindings.thread_id = ?1
              ORDER BY sessions.updated_at ASC, sessions.provider_session_id ASC",
            decode_provider_session_payload,
        )?;
        let unsent = unsent_source_id(run_id, &runs, &attempts, &provider_turns);
        let message_ids = id_list(
            [Some(run_id), unsent.as_deref()]
                .into_iter()
                .flatten()
                .filter_map(|id| runs.iter().find(|run| text(run, "id") == Some(id)))
                .filter_map(|run| text(run, "userMessageId")),
        );
        // Earlier slash command turns defer context too; is_slash_command_message narrows the match.
        let messages = rows(
            connection,
            thread_id,
            &format!(
                "SELECT payload_json FROM (
                SELECT payload_json, created_at, message_id FROM orchestration_v2_projection_messages
                WHERE thread_id = ?1 AND message_id IN (SELECT value FROM json_each(?2))
                UNION
                SELECT payload_json, created_at, message_id FROM orchestration_v2_projection_messages
                WHERE thread_id = ?1 AND {DEFERRED_COMMAND_MESSAGE_CONDITION}
              ) ORDER BY created_at ASC, message_id ASC"
            ),
            [thread_id, &message_ids],
            decode_message_payload,
        )?;
        let conversation: bool = connection
            .prepare_cached(
                "SELECT EXISTS(
                SELECT 1 FROM orchestration_v2_projection_messages
                WHERE thread_id = ?1 AND role = 'user'
                    AND (lower(trim(json_extract(payload_json, '$.text'), ?2)) <> '/compact'
                      OR json_array_length(payload_json, '$.attachments') > 0)
              )",
            )
            .and_then(|mut statement| {
                statement.query_row(params![thread_id, JAVASCRIPT_TRIM_WHITESPACE], |row| {
                    row.get(0)
                })
            })
            .map_err(control_read_error(thread_id))?;
        Ok(TurnStartContext {
            has_conversation: conversation
                || inherits_fork_conversation(&thread, &context_transfers, &context_handoffs),
            records: ThreadRecords {
                thread,
                runs,
                attempts,
                nodes,
                subagents,
                provider_sessions,
                provider_threads,
                provider_turns,
                messages,
                checkpoint_scopes,
                context_handoffs,
                context_transfers,
                turn_items,
                ..ThreadRecords::default()
            },
        })
    })
}

/// `getTurnStartHistory`: the thread's turn items, or those of `run_ids` only.
pub fn get_turn_start_history(
    connection: &Connection,
    thread_id: &str,
    run_ids: Option<&[String]>,
) -> Result<Vec<Value>, ControlReadError> {
    let of_runs = match run_ids {
        None => "",
        Some(_) => "AND run_id IN (SELECT value FROM json_each(?2))",
    };
    let sql = format!(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ?1
            AND type IN ('user_message','assistant_message','command_execution','error',
              'run_interrupt_result','file_change','proposed_plan')
            {of_runs}
          ORDER BY ordinal ASC, turn_item_id ASC"
    );
    match run_ids {
        None => rows(
            connection,
            thread_id,
            &sql,
            [thread_id],
            decode_turn_item_payload,
        ),
        Some(run_ids) => {
            let run_ids = id_list(run_ids.iter().map(String::as_str));
            let params = [thread_id, &run_ids];
            rows(
                connection,
                thread_id,
                &sql,
                params,
                decode_turn_item_payload,
            )
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "turn_start_tests.rs"]
mod tests;

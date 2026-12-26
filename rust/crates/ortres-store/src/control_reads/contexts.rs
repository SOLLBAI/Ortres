//! The control reads of `ProjectionStore.ts` that gather several of a thread's records for one
//! command. `get_provider_control_context` is in [`crate::thread_records::records`].

use std::collections::{BTreeMap, HashSet};

use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::single_records::{get_runtime_request, get_thread, one, rows};
use super::{
    ControlReadError, control_read_error, decode_rows, in_read_transaction, require_thread,
};
use crate::projection_provider_payloads::{
    decode_provider_session_payload, decode_provider_thread_payload, decode_provider_turn_payload,
};
use crate::projection_run_payloads::{decode_node_payload, decode_run_payload};
use crate::thread_records::records::{ThreadRecords, get_thread_records};
use crate::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use crate::turn_item_payload::decode_turn_item_payload;

type Read<T> = Result<T, ControlReadError>;

/// What `getRunningTurnContext` answers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunningTurnContext {
    pub run: Option<Value>,
    pub provider_thread: Option<Value>,
    pub provider_turn: Option<Value>,
}

/// `getRunningTurnContext`.
pub fn get_running_turn_context(
    connection: &rusqlite::Connection,
    thread_id: &str,
) -> Read<RunningTurnContext> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        let Some(run) = one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_runs
          WHERE thread_id = ?1 AND status = 'running' ORDER BY ordinal ASC LIMIT 1",
            [thread_id],
            decode_run_payload,
        )?
        else {
            return Ok(RunningTurnContext::default());
        };
        let id = |key: &str| run[key].as_str();
        let provider_thread = one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id = ?1",
            [id("providerThreadId")],
            decode_provider_thread_payload,
        )?;
        // Only the first match is decoded, as Node does.
        let turn: Option<String> = connection
            .prepare_cached(
                "SELECT payload_json FROM orchestration_v2_projection_provider_turns
          WHERE provider_thread_id = ?1
            AND run_attempt_id = ?2
            AND node_id = ?3
            AND status = 'running'",
            )
            .and_then(|mut statement| {
                let key = params![
                    id("providerThreadId"),
                    id("activeAttemptId"),
                    id("rootNodeId")
                ];
                statement.query_row(key, |row| row.get(0)).optional()
            })
            .map_err(control_read_error(thread_id))?;
        let provider_turn =
            decode_rows(thread_id, turn.as_slice(), decode_provider_turn_payload)?.pop();
        Ok(RunningTurnContext {
            run: Some(run),
            provider_thread,
            provider_turn,
        })
    })
}

/// `ProjectionThreadProviderContext`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadProviderContext {
    pub thread: Value,
    pub provider_sessions: Vec<Value>,
    pub provider_threads: Vec<Value>,
}

/// `getThreadProviderContext`.
pub fn get_thread_provider_context(
    connection: &rusqlite::Connection,
    thread_id: &str,
    target_instance_id: Option<&str>,
) -> Read<ThreadProviderContext> {
    in_read_transaction(connection, thread_id, |connection| {
        let thread = get_thread(connection, thread_id)?;
        let provider_sessions = rows(
            connection,
            thread_id,
            "SELECT session.payload_json FROM orchestration_v2_projection_provider_sessions AS session
          JOIN orchestration_v2_projection_provider_session_bindings AS binding
            ON binding.provider_session_id = session.provider_session_id
          WHERE binding.thread_id = ?1
          ORDER BY session.updated_at ASC, session.provider_session_id ASC",
            [thread_id],
            decode_provider_session_payload,
        )?;
        let provider_threads = match target_instance_id {
            None => Vec::new(),
            Some(instance_id) => rows(
                connection,
                thread_id,
                "SELECT payload_json FROM orchestration_v2_projection_provider_threads
          WHERE provider_thread_id = ?1
             OR provider_thread_id = (
               SELECT provider_thread_id FROM orchestration_v2_projection_provider_threads
               WHERE thread_id = ?2 AND owner_node_id IS NULL
                 AND provider_instance_id = ?3
               ORDER BY updated_at DESC, provider_thread_id ASC LIMIT 1
             )
          ORDER BY updated_at ASC, provider_thread_id ASC",
                params![
                    thread["activeProviderThreadId"].as_str(),
                    thread_id,
                    instance_id
                ],
                decode_provider_thread_payload,
            )?,
        };
        Ok(ThreadProviderContext {
            thread,
            provider_sessions,
            provider_threads,
        })
    })
}

/// `ProjectionRuntimeResponseContext`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuntimeResponseContext {
    pub request: Option<Value>,
    pub node: Option<Value>,
    pub item: Option<Value>,
    pub session: Option<Value>,
}

/// `getRuntimeResponseContext`.
pub fn get_runtime_response_context(
    connection: &rusqlite::Connection,
    thread_id: &str,
    request_id: &str,
) -> Read<RuntimeResponseContext> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        let Some(request) = get_runtime_request(connection, thread_id, request_id)? else {
            return Ok(RuntimeResponseContext::default());
        };
        let node_id = request["nodeId"].as_str();
        let node = one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_nodes
          WHERE thread_id = ?1 AND node_id = ?2",
            params![thread_id, node_id],
            decode_node_payload,
        )?;
        let item = one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ?1 AND node_id = ?2 AND type IN ('approval_request', 'user_input_request')
            AND json_extract(payload_json, '$.requestId') = ?3
          ORDER BY ordinal ASC LIMIT 1",
            params![thread_id, node_id, request_id],
            decode_turn_item_payload,
        )?;
        let capability = &request["responseCapability"];
        let session = if capability["type"] == "live" {
            one(
                connection,
                thread_id,
                "SELECT session.payload_json FROM orchestration_v2_projection_provider_sessions AS session
          JOIN orchestration_v2_projection_provider_session_bindings AS binding
            ON binding.provider_session_id = session.provider_session_id
          WHERE binding.thread_id = ?1 AND session.provider_session_id = ?2",
                params![thread_id, capability["providerSessionId"].as_str()],
                decode_provider_session_payload,
            )?
        } else {
            None
        };
        Ok(RuntimeResponseContext {
            request: Some(request),
            node,
            item,
            session,
        })
    })
}

fn named(value: &Value) -> Option<Vec<String>> {
    Some(value.as_str().map(str::to_owned).into_iter().collect())
}

/// `getRunProviderRecords`: one run and node with the run's provider thread, active attempt and
/// provider turn.
pub fn get_run_provider_records(
    connection: &rusqlite::Connection,
    thread_id: &str,
    run_id: &str,
    node_id: &str,
) -> Read<ThreadRecords> {
    use ProjectionRecordField::{Attempts, Nodes, ProviderThreads, ProviderTurns, Runs};

    in_read_transaction(connection, thread_id, |connection| {
        let controls = get_thread_records(
            connection,
            thread_id,
            &[Runs, Nodes],
            &ProjectionRecordFilter {
                run_ids: Some(vec![run_id.to_owned()]),
                node_ids: Some(vec![node_id.to_owned()]),
                ..Default::default()
            },
        )?;
        let run = controls.runs.first().unwrap_or(&Value::Null);
        let attempt_ids = named(&run["activeAttemptId"]);
        let records = get_thread_records(
            connection,
            thread_id,
            &[ProviderThreads, ProviderTurns, Attempts],
            &ProjectionRecordFilter {
                provider_thread_ids: named(&run["providerThreadId"]),
                provider_turn_attempt_ids: attempt_ids.clone(),
                attempt_ids,
                ..Default::default()
            },
        )?;
        let attempt_turn_id = records
            .attempts
            .first()
            .and_then(|attempt| attempt["providerTurnId"].as_str());
        // A steered run's attempt can point at a provider turn that another attempt started.
        let provider_turns = match attempt_turn_id {
            Some(id) if records.provider_turns.is_empty() => {
                get_thread_records(
                    connection,
                    thread_id,
                    &[ProviderTurns],
                    &ProjectionRecordFilter {
                        provider_turn_ids: Some(vec![id.to_owned()]),
                        ..Default::default()
                    },
                )?
                .provider_turns
            }
            _ => records.provider_turns,
        };
        Ok(ThreadRecords {
            runs: controls.runs,
            nodes: controls.nodes,
            provider_threads: records.provider_threads,
            attempts: records.attempts,
            provider_turns,
            thread: controls.thread,
            ..ThreadRecords::default()
        })
    })
}

/// `getRunCardRecords`: `get_run_provider_records` and the thread's cards of one type
/// (`secret_request` or `link_request`), read together.
pub fn get_run_card_records(
    connection: &rusqlite::Connection,
    thread_id: &str,
    run_id: &str,
    node_id: &str,
    card_type: &str,
) -> Read<ThreadRecords> {
    in_read_transaction(connection, thread_id, |connection| {
        let records = get_run_provider_records(connection, thread_id, run_id, node_id)?;
        let cards = get_thread_records(
            connection,
            thread_id,
            &[ProjectionRecordField::TurnItems],
            &ProjectionRecordFilter {
                turn_item_types: Some(vec![card_type.to_owned()]),
                ..Default::default()
            },
        )?;
        Ok(ThreadRecords {
            turn_items: cards.turn_items,
            ..records
        })
    })
}

/// What `getDelegatedChildControls` answers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DelegatedChildControlRecords {
    pub records: ThreadRecords,
    /// Set when older runs were left out; every run that ran after it is in `records.runs`.
    pub runs_floor: Option<Value>,
}

fn ordinal(run: &Value) -> i64 {
    run["ordinal"].as_i64().unwrap_or_default()
}

/// `getDelegatedChildControls`: the `window_size` runs that ended last, unfinished runs, the runs
/// of `task_ids` and their wakes, in one snapshot.
pub fn get_delegated_child_controls(
    connection: &rusqlite::Connection,
    thread_id: &str,
    task_ids: &[String],
    window_size: u32,
) -> Read<DelegatedChildControlRecords> {
    use ProjectionRecordField::{Messages, ProviderThreads, Runs, Subagents};

    in_read_transaction(connection, thread_id, |connection| {
        let records = get_thread_records(
            connection,
            thread_id,
            &[Messages, Subagents, ProviderThreads],
            &ProjectionRecordFilter {
                message_roles: Some(vec!["user".to_owned()]),
                delegated_task_messages_only: true,
                ..Default::default()
            },
        )?;
        // Spells migration 84's order and predicate so the window walks that index.
        let (payloads, completed): (Vec<String>, Vec<Option<String>>) = connection
            .prepare_cached(
                "SELECT payload_json, completed_at FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1
                AND status <> 'queued'
                AND NOT (status = 'cancelled' AND json_extract(payload_json, '$.startedAt') IS NULL)
              ORDER BY (completed_at IS NULL) DESC, completed_at DESC, ordinal DESC, run_id DESC
              LIMIT ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![thread_id, window_size], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?
                    .collect()
            })
            .map_err(control_read_error(thread_id))?;
        let window = decode_rows(thread_id, &payloads, decode_run_payload)?;
        let last = window
            .last()
            .filter(|_| window.len() == window_size as usize);
        let floor_completed_at = completed.last().and_then(|at| at.as_deref());
        // A window ending in unfinished runs bounds nothing, so read the whole thread.
        let floor = last.filter(|_| floor_completed_at.is_some()).cloned();
        let rest = if last.is_some() && floor.is_none() {
            rows(
                connection,
                thread_id,
                "SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1",
                [thread_id],
                decode_run_payload,
            )?
        } else {
            let task_ids = Value::from(task_ids.to_vec()).to_string();
            let after_floor = floor_completed_at.filter(|_| floor.is_some());
            rows(
                connection,
                thread_id,
                "SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1
                AND status IN ('preparing', 'queued', 'starting', 'running', 'waiting')
              UNION
              SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1 AND json_valid(payload_json)
                AND json_extract(payload_json, '$.delegatedTaskId') IS NOT NULL
                AND json_extract(payload_json, '$.delegatedTaskId')
                  IN (SELECT value FROM json_each(?2))
              UNION
              -- Unstarted cancelled runs are outside the window's index.
              SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE thread_id = ?1 AND status = 'cancelled'
                AND (?3 IS NULL OR completed_at IS NULL OR completed_at >= ?3)",
                params![thread_id, task_ids, after_floor],
                decode_run_payload,
            )?
        };
        let id = |run: &Value| run["id"].as_str().unwrap_or_default().to_owned();
        let mut runs: BTreeMap<String, Value> = window
            .into_iter()
            .chain(rest)
            .map(|run| (id(&run), run))
            .collect();
        let mut requested = HashSet::new();
        loop {
            let wake_run_ids: Vec<String> = records
                .messages
                .iter()
                .filter_map(|message| {
                    let run_id = message["runId"].as_str()?;
                    let parent = message["delegatedCompletion"]["parentRunId"].as_str()?;
                    let wanted = runs.contains_key(parent)
                        && !runs.contains_key(run_id)
                        && requested.insert(run_id.to_owned());
                    wanted.then(|| run_id.to_owned())
                })
                .collect();
            if wake_run_ids.is_empty() {
                break;
            }
            let wakes = get_thread_records(
                connection,
                thread_id,
                &[Runs],
                &ProjectionRecordFilter {
                    run_ids: Some(wake_run_ids),
                    ..Default::default()
                },
            )?;
            runs.extend(wakes.runs.into_iter().map(|run| (id(&run), run)));
        }
        let mut runs: Vec<Value> = runs.into_values().collect();
        runs.sort_by_key(ordinal);
        Ok(DelegatedChildControlRecords {
            records: ThreadRecords { runs, ..records },
            runs_floor: floor,
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use serde_json::json;

    use super::*;
    use crate::control_reads::ControlReadError;
    use crate::thread_records::records::{
        ProjectionProviderControlTarget, get_provider_control_context,
    };
    use crate::thread_records::test_fixture::*;

    /// Test title: "reads a delegated child's recent, unfinished and task runs without its
    /// history".
    #[test]
    fn reads_a_delegated_childs_recent_unfinished_and_task_runs_without_its_history() {
        let connection = database();
        let thread_id = recovery_candidate(&connection, "delegated-child-runs");
        let minutes = |minutes: u32| at((minutes + 60) * 60);
        let id = |ordinal: u32| format!("run:delegated-child-runs:{ordinal}");
        let unstarted = |completed: u32| json!({ "status": "cancelled", "startedAt": null, "completedAt": minutes(completed) });
        let patches = [
            (3, json!({ "status": "running", "completedAt": null })),
            // Unstarted cancelled runs are outside the window's index: one ends after the floor.
            (4, unstarted(20)),
            (5, unstarted(1)),
        ]
        .into_iter()
        .chain([2, 6, 7, 8, 9, 10, 11, 12].map(|ordinal| (ordinal, json!({}))));
        for (ordinal, patch) in patches {
            let base = run(&thread_id, &id(ordinal), ordinal, "completed");
            let base = with(
                base,
                json!({ "startedAt": minutes(ordinal), "completedAt": minutes(ordinal),
                    "delegatedTaskId": format!("node:delegated-child-runs:task:{ordinal}") }),
            );
            apply(&connection, "run.created", &thread_id, with(base, patch));
        }
        let task_ids = strings(&["node:delegated-child-runs:task:2"]);
        let bounded = get_delegated_child_controls(&connection, &thread_id, &task_ids, 3).unwrap();
        assert_eq!(bounded.runs_floor.unwrap()["id"], json!(id(11)));
        assert_eq!(ids(&bounded.records.runs), [2, 3, 4, 11, 12].map(id));
        let whole = get_delegated_child_controls(&connection, &thread_id, &task_ids, 100).unwrap();
        assert_eq!(whole.runs_floor, None);
        let every = get_thread_records(
            &connection,
            &thread_id,
            &[ProjectionRecordField::Runs],
            &Default::default(),
        )
        .unwrap();
        assert_eq!(ids(&whole.records.runs), ids(&every.runs));
    }

    #[test]
    fn reads_a_delegated_wake_of_a_run_in_the_window() {
        let connection = database();
        let thread_id = "thread:wake";
        apply(&connection, "thread.created", thread_id, thread(thread_id));
        for ordinal in 1..=3 {
            let row = with(
                run(thread_id, &format!("run:{ordinal}"), ordinal, "completed"),
                json!({ "completedAt": at([0, 1, 30, 20][ordinal as usize]) }),
            );
            apply(&connection, "run.created", thread_id, row);
        }
        let wake = with(
            message(thread_id, "message:wake", "user"),
            json!({ "runId": "run:1", "delegatedCompletion": {
                "parentRunId": "run:2", "generation": 1, "taskIds": [] } }),
        );
        apply(&connection, "message.updated", thread_id, wake);
        let read = get_delegated_child_controls(&connection, thread_id, &[], 1).unwrap();
        assert_eq!(ids(&read.records.runs), ["run:1", "run:2"]);
    }

    fn running(connection: &Connection) -> &'static str {
        let thread_id = "thread:running";
        apply(connection, "thread.created", thread_id, thread(thread_id));
        let row = with(
            run(thread_id, "run:1", 1, "running"),
            json!({ "providerThreadId": "provider-thread:1", "activeAttemptId": "attempt:1" }),
        );
        apply(
            connection,
            "node.updated",
            thread_id,
            node(thread_id, "root:run:1", &row, "root_turn", "running"),
        );
        apply(connection, "run.created", thread_id, row);
        apply(
            connection,
            "provider-thread.updated",
            thread_id,
            provider_thread("provider-thread:1", thread_id),
        );
        let turn = with(
            provider_turn("turn:1", "provider-thread:1", 1),
            json!({ "runAttemptId": "attempt:1", "nodeId": "root:run:1", "status": "running" }),
        );
        apply(connection, "provider-turn.updated", thread_id, turn);
        thread_id
    }

    #[test]
    fn reads_the_running_turn_and_the_threads_provider() {
        let connection = database();
        let thread_id = running(&connection);
        let context = get_running_turn_context(&connection, thread_id).unwrap();
        assert_eq!(context.run.unwrap()["id"], "run:1");
        assert_eq!(context.provider_thread.unwrap()["id"], "provider-thread:1");
        assert_eq!(context.provider_turn.unwrap()["id"], "turn:1");

        let without = get_thread_provider_context(&connection, thread_id, None).unwrap();
        assert!(without.provider_threads.is_empty());
        let with_target =
            get_thread_provider_context(&connection, thread_id, Some("codex")).unwrap();
        assert_eq!(ids(&with_target.provider_threads), ["provider-thread:1"]);
        assert_eq!(with_target.thread["id"], thread_id);

        let idle = "thread:idle";
        apply(&connection, "thread.created", idle, thread(idle));
        assert_eq!(
            get_running_turn_context(&connection, idle).unwrap(),
            RunningTurnContext::default()
        );
        assert!(matches!(
            get_running_turn_context(&connection, "gone"),
            Err(ControlReadError::ThreadNotFound(_))
        ));
    }

    #[test]
    fn reads_a_runs_records_and_cards() {
        let connection = database();
        let thread_id = running(&connection);
        let card = |id: &str, kind: &str| {
            turn_item(thread_id, id, 1, json!({ "type": kind, "input": "x" }))
        };
        apply(
            &connection,
            "turn-item.updated",
            thread_id,
            card("item:command", "command_execution"),
        );
        let records =
            get_run_provider_records(&connection, thread_id, "run:1", "root:run:1").unwrap();
        assert_eq!(ids(&records.runs), ["run:1"]);
        assert_eq!(ids(&records.nodes), ["root:run:1"]);
        assert_eq!(ids(&records.provider_threads), ["provider-thread:1"]);
        assert_eq!(ids(&records.provider_turns), ["turn:1"]);
        assert!(records.turn_items.is_empty());
        let cards = get_run_card_records(
            &connection,
            thread_id,
            "run:1",
            "root:run:1",
            "command_execution",
        )
        .unwrap();
        assert_eq!(ids(&cards.turn_items), ["item:command"]);
        let none =
            get_run_provider_records(&connection, thread_id, "run:gone", "node:gone").unwrap();
        assert!(none.runs.is_empty() && none.provider_threads.is_empty());
        assert!(none.provider_turns.is_empty());
    }

    #[test]
    fn reads_what_a_runtime_response_answers() {
        let connection = database();
        let thread_id = running(&connection);
        let missing = get_runtime_response_context(&connection, thread_id, "request:1").unwrap();
        assert_eq!(missing, RuntimeResponseContext::default());
        let request = runtime_request("request:1", "pending");
        apply(&connection, "runtime-request.updated", thread_id, request);
        let run = run(thread_id, "run:1", 1, "running");
        apply(
            &connection,
            "node.updated",
            thread_id,
            node(thread_id, "node:request", &run, "tool_call", "waiting"),
        );
        let item = turn_item(
            thread_id,
            "item:question",
            2,
            json!({ "nodeId": "node:request", "type": "user_input_request",
                "requestId": "request:1", "questions": [] }),
        );
        apply(&connection, "turn-item.updated", thread_id, item);
        let context = get_runtime_response_context(&connection, thread_id, "request:1").unwrap();
        assert_eq!(context.request.unwrap()["id"], "request:1");
        assert_eq!(context.node.unwrap()["id"], "node:request");
        assert_eq!(context.item.unwrap()["id"], "item:question");
        assert_eq!(context.session, None);
    }

    const THREAD: &str = "thread:control-reads";
    const PROVIDER_THREAD: &str = "provider-thread:control-reads";
    const PROVIDER_TURN: &str = "provider-turn:control-reads";
    const REQUEST: &str = "request:control-reads";

    /// `fixtureEvents` of `ProjectionControlReads.test.ts`.
    fn control_reads(connection: &Connection, attempt_turn: Option<&str>) -> Value {
        let thread = with(
            thread(THREAD),
            json!({ "worktreePath": "/workspace", "activeProviderThreadId": PROVIDER_THREAD }),
        );
        apply(connection, "thread.created", THREAD, thread);
        let provider = with(
            provider_thread(PROVIDER_THREAD, THREAD),
            json!({ "providerSessionId": "session:control-reads", "status": "active",
                "firstRunOrdinal": 1, "lastRunOrdinal": 1,
                "nativeThreadRef": { "driver": "codex", "nativeId": "native-control-thread",
                    "strength": "strong" } }),
        );
        apply(connection, "provider-thread.updated", THREAD, provider);
        let run = with(
            run(THREAD, "run:control-reads", 1, "running"),
            json!({ "providerThreadId": PROVIDER_THREAD,
                "userMessageId": "message:control-reads", "rootNodeId": "node:control-reads",
                "activeAttemptId": "attempt:control-reads" }),
        );
        apply(connection, "run.created", THREAD, run);
        let attempt = json!({ "id": "attempt:control-reads", "runId": "run:control-reads",
            "attemptOrdinal": 1, "rootNodeId": "node:control-reads",
            "providerInstanceId": "codex", "providerThreadId": PROVIDER_THREAD,
            "providerTurnId": attempt_turn, "reason": "initial", "status": "running",
            "startedAt": at(0), "completedAt": null });
        apply(connection, "run-attempt.created", THREAD, attempt);
        let turn = with(
            provider_turn(PROVIDER_TURN, PROVIDER_THREAD, 1),
            json!({ "nodeId": "node:control-reads", "runAttemptId": "attempt:control-reads",
                "nativeTurnRef": { "driver": "codex", "nativeId": "native-control-turn",
                    "strength": "strong" },
                "status": "running", "completedAt": null }),
        );
        apply(connection, "provider-turn.updated", THREAD, turn.clone());
        let message = with(
            message(THREAD, "message:control-reads", "user"),
            json!({ "runId": "run:control-reads", "nodeId": "node:control-reads",
                "text": "Use the smaller fix.", "createdBy": "user", "creationSource": "web" }),
        );
        apply(connection, "message.updated", THREAD, message);
        let request = with(
            runtime_request(REQUEST, "resolved"),
            json!({ "nodeId": "node:control-reads", "providerTurnId": PROVIDER_TURN,
                "kind": "command", "responseCapability": { "type": "live",
                    "providerSessionId": "session:control-reads" } }),
        );
        apply(connection, "runtime-request.updated", THREAD, request);
        turn
    }

    #[test]
    fn finds_the_active_root_turn_without_an_attempt_reverse_link() {
        let connection = database();
        let turn = control_reads(&connection, None);
        let running = get_running_turn_context(&connection, THREAD).unwrap();
        assert_eq!(running.provider_turn.unwrap()["id"], PROVIDER_TURN);
        let completed = with(turn, json!({ "status": "completed", "completedAt": at(0) }));
        apply(&connection, "provider-turn.updated", THREAD, completed);
        let running = get_running_turn_context(&connection, THREAD).unwrap();
        assert_eq!(running.provider_turn, None);
    }

    /// The reads of that case; its Stop, Steer and reply are the services'.
    #[test]
    fn controls_and_replies_read_only_their_exact_durable_targets() {
        let connection = database();
        control_reads(&connection, Some(PROVIDER_TURN));
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_messages
                (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at,
                 payload_json)
                VALUES ('message:unrelated-obsolete', ?1, 'run:control-reads',
                    'node:control-reads', 'assistant', 0, ?2, ?2, '{\"obsolete\":\"transcript\"}')",
                [THREAD, &at(0)],
            )
            .unwrap();
        let mut statement = connection
            .prepare(
                "EXPLAIN QUERY PLAN
                SELECT payload_json FROM orchestration_v2_projection_turn_items
                WHERE thread_id = ?1 AND node_id = ?2
                  AND type IN ('approval_request', 'user_input_request')
                  AND json_extract(payload_json, '$.requestId') = ?3
                ORDER BY ordinal ASC LIMIT 1",
            )
            .unwrap();
        let plan: Vec<String> = statement
            .query_map([THREAD, "node:control-reads", REQUEST], |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|detail| detail.contains("turn_items_node_ordinal_idx"))
        );

        let running = get_running_turn_context(&connection, THREAD).unwrap();
        assert_eq!(running.run.unwrap()["id"], "run:control-reads");
        assert_eq!(running.provider_thread.unwrap()["id"], PROVIDER_THREAD);
        assert_eq!(running.provider_turn.unwrap()["id"], PROVIDER_TURN);
        let provider = get_thread_provider_context(&connection, THREAD, Some("codex")).unwrap();
        assert_eq!(provider.thread["id"], THREAD);
        assert_eq!(ids(&provider.provider_threads), [PROVIDER_THREAD]);
        let response = get_runtime_response_context(&connection, THREAD, REQUEST).unwrap();
        assert_eq!(response.request.unwrap()["id"], REQUEST);
        let target = ProjectionProviderControlTarget {
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            provider_turn_id: PROVIDER_TURN.to_owned(),
            attempt_id: Some("attempt:control-reads".to_owned()),
            message_id: Some("message:control-reads".to_owned()),
        };
        let context = get_provider_control_context(&connection, THREAD, &target).unwrap();
        assert_eq!(context.provider_thread.unwrap()["id"], PROVIDER_THREAD);
        assert_eq!(context.provider_turn.unwrap()["id"], PROVIDER_TURN);
        assert_eq!(context.attempt.unwrap()["id"], "attempt:control-reads");
        assert_eq!(context.message.unwrap()["text"], "Use the smaller fix.");
        assert_eq!(context.run.unwrap()["id"], "run:control-reads");
        let request = get_runtime_request(&connection, THREAD, REQUEST).unwrap();
        assert_eq!(request.unwrap()["status"], "resolved");
        let missing = get_runtime_request(&connection, THREAD, "request:missing").unwrap();
        assert_eq!(missing, None);
        let absent = ProjectionProviderControlTarget {
            provider_thread_id: "provider-thread:missing".to_owned(),
            provider_turn_id: "provider-turn:missing".to_owned(),
            attempt_id: None,
            message_id: None,
        };
        let context = get_provider_control_context(&connection, THREAD, &absent).unwrap();
        assert_eq!(context.provider_thread, None);
        assert_eq!(context.provider_turn, None);
        let error = get_runtime_request(&connection, "thread:missing", REQUEST).unwrap_err();
        assert!(
            matches!(error, ControlReadError::ThreadNotFound(_)),
            "{error:?}"
        );
    }

    #[test]
    fn a_later_running_turn_that_cannot_be_decoded_does_not_fail_the_read() {
        let connection = database();
        let turn = control_reads(&connection, Some(PROVIDER_TURN));
        let second = with(turn, json!({ "id": "provider-turn:second", "ordinal": 2 }));
        apply(&connection, "provider-turn.updated", THREAD, second);
        connection
            .execute(
                "UPDATE orchestration_v2_projection_provider_turns SET payload_json = '{}'
                WHERE provider_turn_id = 'provider-turn:second'",
                [],
            )
            .unwrap();
        let running = get_running_turn_context(&connection, THREAD).unwrap();
        assert_eq!(running.provider_turn.unwrap()["id"], PROVIDER_TURN);
    }

    #[test]
    fn takes_the_delegated_child_floor_from_the_completed_at_column() {
        let connection = database();
        let thread_id = recovery_candidate(&connection, "column-floor");
        for ordinal in 2..=4 {
            let id = format!("run:column-floor:{ordinal}");
            let value = run(&thread_id, &id, ordinal, "completed");
            apply(&connection, "run.created", &thread_id, value);
        }
        connection
            .execute(
                "UPDATE orchestration_v2_projection_runs SET completed_at = NULL
                WHERE run_id = 'run:column-floor:4'",
                [],
            )
            .unwrap();
        // The window's one run has no completion column, so nothing bounds the read.
        let controls = get_delegated_child_controls(&connection, &thread_id, &[], 1).unwrap();
        assert_eq!(controls.runs_floor, None);
        assert_eq!(controls.records.runs.len(), 4);
    }
}

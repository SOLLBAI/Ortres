//! Port of `apps/server/src/orchestration-v2/ProjectionStore.ts`: the reads of one stored record.

use std::collections::HashMap;

use ortres_shared::js_json;
use rusqlite::{Connection, OptionalExtension, Params};
use serde_json::{Map, Value, json};

use super::{
    ControlReadError, ReadCause, control_read_error, decode_rows, decode_thread_row,
    in_read_transaction, require_thread,
};
use crate::projection_apply::ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION;
use crate::projection_provider_payloads::decode_runtime_request_payload;
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_node_payload, decode_plan_payload,
    decode_run_payload, execution_node,
};
use crate::thread_projection::{ThreadProjectionRead, read_thread_projection};
use crate::turn_item_payload::{Fail, decode_turn_item_payload};

type Read<T> = Result<T, ControlReadError>;

/// The decoded `payload_json` rows of a statement about one thread.
pub(super) fn rows<P: Into<ProjectionPayload>>(
    connection: &Connection,
    thread_id: &str,
    sql: &str,
    params: impl Params,
    decode: impl Fn(&str) -> P,
) -> Read<Vec<Value>> {
    let rows = connection
        .prepare_cached(sql)
        .and_then(|mut statement| {
            statement
                .query_map(params, |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        })
        .map_err(control_read_error(thread_id))?;
    decode_rows(thread_id, &rows, decode)
}

/// The one row a key names, or `None`.
pub(super) fn one<P: Into<ProjectionPayload>>(
    connection: &Connection,
    thread_id: &str,
    sql: &str,
    params: impl Params,
    decode: impl Fn(&str) -> P,
) -> Read<Option<Value>> {
    Ok(rows(connection, thread_id, sql, params, decode)?.pop())
}

/// `findThread`. Also returns deleted threads, which creation needs.
pub fn find_thread(connection: &Connection, thread_id: &str) -> Read<Option<Value>> {
    one(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_threads
        WHERE thread_id = ?1",
        [thread_id],
        decode_thread_row,
    )
}

/// `getThread`.
pub fn get_thread(connection: &Connection, thread_id: &str) -> Read<Value> {
    find_thread(connection, thread_id)?.ok_or_else(|| ControlReadError::thread_not_found(thread_id))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PendingNativeUserInputs {
    pub runtime_requests: Vec<Value>,
    pub nodes: Vec<Value>,
    pub turn_items: Vec<Value>,
}

/// `getPendingNativeUserInputs`: the questions of a provider turn that only its live session can
/// answer.
pub fn get_pending_native_user_inputs(
    connection: &Connection,
    thread_id: &str,
    provider_turn_id: &str,
) -> Read<PendingNativeUserInputs> {
    in_read_transaction(connection, thread_id, |connection| {
        let mut runtime_requests = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_runtime_requests
          WHERE thread_id = ?1 AND provider_turn_id = ?2
            AND kind = 'user_input' AND status = 'pending'",
            [thread_id, provider_turn_id],
            decode_runtime_request_payload,
        )?;
        runtime_requests.retain(|request| request["responseCapability"]["type"] != "message");
        if runtime_requests.is_empty() {
            return Ok(PendingNativeUserInputs::default());
        }
        let node_ids: Value = runtime_requests
            .iter()
            .map(|request| request["nodeId"].clone())
            .collect();
        let nodes = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_nodes
          WHERE thread_id = ?1 AND node_id IN (SELECT value FROM json_each(?2))",
            [thread_id, &node_ids.to_string()],
            decode_node_payload,
        )?;
        let mut turn_items = rows(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ?1 AND provider_turn_id = ?2
            AND type = 'user_input_request'",
            [thread_id, provider_turn_id],
            decode_turn_item_payload,
        )?;
        turn_items.retain(|item| {
            item["type"] == "user_input_request"
                && runtime_requests
                    .iter()
                    .any(|request| request["id"] == item["requestId"])
        });
        Ok(PendingNativeUserInputs {
            runtime_requests,
            nodes,
            turn_items,
        })
    })
}

/// `getPlan`.
pub fn get_plan(connection: &Connection, thread_id: &str, plan_id: &str) -> Read<Option<Value>> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_plans
          WHERE thread_id = ?1 AND plan_id = ?2",
            [thread_id, plan_id],
            decode_plan_payload,
        )
    })
}

/// `isNodeStored`: whether the stored row is exactly this node. The `nodeReads` cache of a provider
/// batch only saves reads, so it has no counterpart.
pub fn is_node_stored(connection: &Connection, node: &Value) -> Read<bool> {
    let thread_id = node["threadId"].as_str().unwrap_or_default();
    let encoded = execution_node(node).map_err(|fail| {
        let cause = match fail {
            Fail::Reject => ReadCause::Rejected,
            Fail::HandBack => ReadCause::HandBack,
        };
        ControlReadError::read(thread_id, cause)
    })?;
    let payload_json = js_json::stringify(&encoded)
        .map_err(|_| ControlReadError::read(thread_id, ReadCause::Rejected))?;
    let stored: Option<String> = connection
        .prepare_cached(
            "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE node_id = ?1",
        )
        .and_then(|mut statement| {
            statement
                .query_row([encoded["id"].as_str()], |row| row.get(0))
                .optional()
        })
        .map_err(control_read_error(thread_id))?;
    Ok(stored.is_some_and(|stored| stored == payload_json))
}

/// `getRuntimeRequest`.
pub fn get_runtime_request(
    connection: &Connection,
    thread_id: &str,
    request_id: &str,
) -> Read<Option<Value>> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_runtime_requests
          WHERE thread_id = ?1 AND runtime_request_id = ?2",
            [thread_id, request_id],
            decode_runtime_request_payload,
        )
    })
}

/// `getRunMessage`: the user message a run answers.
pub fn get_run_message(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Read<Option<Value>> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        one(
            connection,
            thread_id,
            "SELECT message.payload_json FROM orchestration_v2_projection_messages AS message
          JOIN orchestration_v2_projection_runs AS run
            ON message.message_id = json_extract(run.payload_json, '$.userMessageId')
          WHERE run.thread_id = ?1 AND run.run_id = ?2
            AND message.thread_id = ?1",
            [thread_id, run_id],
            decode_message_payload,
        )
    })
}

/// `getRun`.
pub fn get_run(connection: &Connection, thread_id: &str, run_id: &str) -> Read<Option<Value>> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        one(
            connection,
            thread_id,
            "SELECT payload_json FROM orchestration_v2_projection_runs
          WHERE run_id = ?2 AND thread_id = ?1",
            [thread_id, run_id],
            decode_run_payload,
        )
    })
}

/// `getHeldQueuedRuns`, in queue order.
pub fn get_held_queued_runs(connection: &Connection, thread_id: &str) -> Read<Vec<Value>> {
    rows(
        connection,
        thread_id,
        "SELECT payload_json FROM orchestration_v2_projection_runs
        WHERE thread_id = ?1 AND status = 'queued'
          AND json_extract(payload_json, '$.queueHeld') IS 1
        ORDER BY ordinal ASC",
        [thread_id],
        decode_run_payload,
    )
}

/// `getTurnItem`.
pub fn get_turn_item(
    connection: &Connection,
    thread_id: &str,
    item_id: &str,
) -> Read<Option<Value>> {
    one(
        connection,
        thread_id,
        "SELECT payload_json
        FROM orchestration_v2_projection_turn_items
        WHERE turn_item_id = ?2 AND thread_id = ?1",
        [thread_id, item_id],
        decode_turn_item_payload,
    )
}

/// `getMessagesById`, by message id. Ids the thread does not hold are left out.
pub fn get_messages_by_id(
    connection: &Connection,
    thread_id: &str,
    message_ids: &[String],
) -> Read<HashMap<String, Value>> {
    if message_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let messages = rows(
        connection,
        thread_id,
        "SELECT message.payload_json
          FROM json_each(?2) AS requested
          CROSS JOIN orchestration_v2_projection_messages AS message
            ON message.message_id = requested.value
          WHERE message.thread_id = ?1",
        [thread_id, &Value::from(message_ids.to_vec()).to_string()],
        decode_message_payload,
    )?;
    Ok(messages
        .into_iter()
        .filter_map(|message| Some((message["id"].as_str()?.to_owned(), message)))
        .collect())
}

/// `getThreadSnapshot`: `{ schemaVersion, snapshotSequence, projection }`. Deletion keeps the rows
/// for surviving forks; a client reads the thread as gone.
pub fn get_thread_snapshot(connection: &Connection, thread_id: &str) -> Read<Value> {
    in_read_transaction(connection, thread_id, |connection| {
        let projection = match read_thread_projection(connection, thread_id)
            .map_err(control_read_error(thread_id))?
        {
            ThreadProjectionRead::Projection(projection) => projection,
            ThreadProjectionRead::ThreadNotFound(id) => {
                return Err(ControlReadError::thread_not_found(&id));
            }
            ThreadProjectionRead::ReadError(id) => {
                return Err(ControlReadError::read(&id, ReadCause::Rejected));
            }
            ThreadProjectionRead::HandBack => {
                return Err(ControlReadError::read(thread_id, ReadCause::HandBack));
            }
        };
        if !projection["thread"]["deletedAt"].is_null() {
            return Err(ControlReadError::thread_not_found(thread_id));
        }
        let sequence: Option<i64> = connection
            .prepare_cached(
                "SELECT MAX(sequence) AS snapshot_sequence
            FROM orchestration_events
            WHERE application_event_version = 2
              AND aggregate_kind = 'thread'
              AND stream_id = ?1",
            )
            .and_then(|mut statement| statement.query_row([thread_id], |row| row.get(0)))
            .map_err(control_read_error(thread_id))?;
        let mut snapshot = Map::new();
        snapshot.insert(
            "schemaVersion".to_owned(),
            json!(ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION),
        );
        snapshot.insert("snapshotSequence".to_owned(), json!(sequence.unwrap_or(0)));
        snapshot.insert("projection".to_owned(), projection);
        Ok(Value::Object(snapshot))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::thread_records::test_fixture::*;

    fn is_not_found<T>(read: Read<T>) -> bool {
        matches!(read, Err(ControlReadError::ThreadNotFound(_)))
    }

    fn is_read_error<T>(read: Read<T>) -> bool {
        matches!(read, Err(ControlReadError::Read(_)))
    }

    fn threads(connection: &Connection) {
        for id in ["t", "other"] {
            apply(connection, "thread.created", id, thread(id));
        }
    }

    // ProjectionStore.test.ts:3859 "returns a typed read error for malformed stored plan JSON".
    #[test]
    fn malformed_plan_json_is_a_read_error() {
        let connection = database();
        threads(&connection);
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_plans
                 (plan_id, thread_id, node_id, kind, status, payload_json)
                 VALUES ('plan:corrupt', 't', 'node', 'proposed_plan', 'active', '{broken')",
                [],
            )
            .unwrap();
        assert!(is_read_error(get_plan(&connection, "t", "plan:corrupt")));
        assert_eq!(
            get_plan(&connection, "other", "plan:corrupt").unwrap(),
            None
        );
        assert!(is_not_found(get_plan(&connection, "gone", "plan:corrupt")));

        let plan = json!({
            "id": "plan", "threadId": "t", "runId": null, "nodeId": "node",
            "kind": "todo_list", "status": "active", "steps": [],
        });
        apply(&connection, "plan.updated", "t", plan);
        let found = get_plan(&connection, "t", "plan").unwrap().unwrap();
        assert_eq!(found["id"], "plan");
    }

    // ProjectionStore.test.ts:2858 `snapshotsReadDeletedThreadAsMissing`, the whole snapshot.
    #[test]
    fn a_deleted_thread_has_no_snapshot_but_is_found() {
        let connection = database();
        threads(&connection);
        connection
            .execute(
                "INSERT INTO orchestration_events
                 (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type,
                  occurred_at, actor_kind, payload_json, metadata_json, application_event_version)
                 VALUES (7, 'e', 'thread', 't', 0, 'thread.created', ?1, 'client', '{}', '{}', 2)",
                [NOW],
            )
            .unwrap();
        let snapshot = get_thread_snapshot(&connection, "t").unwrap();
        assert_eq!(snapshot["schemaVersion"], 2);
        assert_eq!(snapshot["snapshotSequence"], 7);
        assert_eq!(snapshot["projection"]["thread"]["id"], "t");
        let other = get_thread_snapshot(&connection, "other").unwrap();
        assert_eq!(other["snapshotSequence"], 0);

        let deleted = with(thread("t"), json!({ "deletedAt": NOW }));
        apply(&connection, "thread.deleted", "t", deleted);
        assert!(is_not_found(get_thread_snapshot(&connection, "t")));
        assert!(is_not_found(get_thread_snapshot(&connection, "gone")));
        assert_eq!(get_thread(&connection, "t").unwrap()["deletedAt"], NOW);
        assert!(find_thread(&connection, "t").unwrap().is_some());
        assert_eq!(find_thread(&connection, "gone").unwrap(), None);
        assert!(is_not_found(get_thread(&connection, "gone")));
    }

    // ProjectionStore.test.ts:4448, the `getMessagesById` part of the bounded history test.
    #[test]
    fn reads_the_messages_a_thread_holds() {
        let connection = database();
        threads(&connection);
        for id in ["m1", "m2", "m3"] {
            apply(
                &connection,
                "message.updated",
                "t",
                message("t", id, "user"),
            );
        }
        // Rows nobody asked for are not decoded.
        connection
            .execute(
                "UPDATE orchestration_v2_projection_messages SET payload_json = '{}' WHERE message_id = 'm3'",
                [],
            )
            .unwrap();
        let wanted = strings(&["m1", "m2", "m1", "absent"]);
        let found = get_messages_by_id(&connection, "t", &wanted).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found["m1"]["id"], "m1");
        assert_eq!(found["m2"]["id"], "m2");
        assert!(
            get_messages_by_id(&connection, "t", &[])
                .unwrap()
                .is_empty()
        );
        assert!(
            get_messages_by_id(&connection, "other", &wanted)
                .unwrap()
                .is_empty()
        );
        assert!(is_read_error(get_messages_by_id(
            &connection,
            "t",
            &strings(&["m3"])
        )));
    }

    // RunCompletionReads.test.ts:24, the `getRunMessage` part, with `getRun` and
    // `getHeldQueuedRuns`.
    #[test]
    fn reads_a_run_and_its_message() {
        let connection = database();
        threads(&connection);
        for (id, ordinal, held) in [("run:3", 3, true), ("run:1", 1, true), ("run:2", 2, false)] {
            let mut value = with(
                run("t", id, ordinal, "queued"),
                json!({ "startedAt": null, "completedAt": null }),
            );
            if held {
                value = with(value, json!({ "queueHeld": true }));
            }
            apply(&connection, "run.updated", "t", value);
        }
        apply(
            &connection,
            "message.updated",
            "t",
            message("t", "message:run:1", "user"),
        );
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_messages
                 (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
                 VALUES ('obsolete-history', 't', NULL, NULL, 'assistant', 0, ?1, ?1, '{\"obsolete\":true}')",
                [NOW],
            )
            .unwrap();
        assert!(get_thread_snapshot(&connection, "t").is_err());
        let found = get_run_message(&connection, "t", "run:1").unwrap().unwrap();
        assert_eq!(found["text"], "Complete body for message:run:1");
        assert_eq!(
            get_run_message(&connection, "other", "run:1").unwrap(),
            None
        );
        assert_eq!(get_run_message(&connection, "t", "missing").unwrap(), None);
        assert!(is_not_found(get_run_message(&connection, "gone", "run:1")));

        assert_eq!(
            get_run(&connection, "t", "run:2").unwrap().unwrap()["ordinal"],
            2
        );
        assert_eq!(get_run(&connection, "other", "run:2").unwrap(), None);
        assert_eq!(get_run(&connection, "t", "missing").unwrap(), None);
        assert!(is_not_found(get_run(&connection, "gone", "run:2")));

        let held = get_held_queued_runs(&connection, "t").unwrap();
        assert_eq!(ids(&held), ["run:1", "run:3"]);
        // Neither of these checks the thread.
        assert_eq!(
            get_held_queued_runs(&connection, "gone").unwrap(),
            Vec::<Value>::new()
        );
    }

    // ProjectionControlReads.test.ts:266, the `getRuntimeRequest` part.
    #[test]
    fn reads_a_runtime_request() {
        let connection = database();
        threads(&connection);
        let request = runtime_request("request", "resolved");
        apply(&connection, "runtime-request.updated", "t", request);
        let read = |thread_id: &str, id: &str| get_runtime_request(&connection, thread_id, id);
        assert_eq!(read("t", "request").unwrap().unwrap()["status"], "resolved");
        assert_eq!(read("t", "missing").unwrap(), None);
        assert_eq!(read("other", "request").unwrap(), None);
        assert!(is_not_found(read("gone", "request")));
    }

    // FoundationPersistence.test.ts:4497 "routes projection node lookups to the reader connection"
    // and :561 "reuses node comparisons…", what `isNodeStored` answers.
    #[test]
    fn compares_a_node_with_its_stored_row() {
        let connection = database();
        threads(&connection);
        let owner = run("t", "run", 1, "running");
        let running = node("t", "node", &owner, "subagent", "running");
        assert!(!is_node_stored(&connection, &running).unwrap());
        apply(&connection, "node.updated", "t", running.clone());
        assert!(is_node_stored(&connection, &running).unwrap());
        let completed = with(
            running.clone(),
            json!({ "status": "completed", "completedAt": NOW }),
        );
        assert!(!is_node_stored(&connection, &completed).unwrap());
        apply(&connection, "node.updated", "t", completed.clone());
        assert!(is_node_stored(&connection, &completed).unwrap());
        assert!(!is_node_stored(&connection, &running).unwrap());
        assert!(is_read_error(is_node_stored(
            &connection,
            &json!({ "threadId": "t" })
        )));
    }

    #[test]
    fn reads_a_turn_item() {
        let connection = database();
        threads(&connection);
        let item = turn_item(
            "t",
            "item",
            1,
            json!({ "type": "command_execution", "input": "ls" }),
        );
        apply(&connection, "turn-item.updated", "t", item);
        assert_eq!(
            get_turn_item(&connection, "t", "item").unwrap().unwrap()["input"],
            "ls"
        );
        assert_eq!(get_turn_item(&connection, "other", "item").unwrap(), None);
        assert_eq!(get_turn_item(&connection, "t", "missing").unwrap(), None);
    }

    #[test]
    fn reads_only_questions_a_live_session_answers() {
        let connection = database();
        threads(&connection);
        let owner = run("t", "run", 1, "running");
        for id in ["node:native", "node:message"] {
            let value = node("t", id, &owner, "user_input_request", "running");
            apply(&connection, "node.updated", "t", value);
        }
        for (id, node_id, capability) in [
            (
                "native",
                "node:native",
                json!({ "type": "live", "providerSessionId": "s" }),
            ),
            ("message", "node:message", json!({ "type": "message" })),
        ] {
            let request = with(
                runtime_request(id, "pending"),
                json!({
                    "nodeId": node_id,
                    "providerTurnId": "turn",
                    "responseCapability": capability,
                }),
            );
            apply(&connection, "runtime-request.updated", "t", request);
            let item = turn_item(
                "t",
                &format!("item:{id}"),
                1,
                json!({
                    "providerTurnId": "turn",
                    "status": "waiting",
                    "type": "user_input_request",
                    "requestId": id,
                    "questions": [],
                }),
            );
            apply(&connection, "turn-item.updated", "t", item);
        }
        let read = |thread_id: &str, turn: &str| {
            get_pending_native_user_inputs(&connection, thread_id, turn).unwrap()
        };
        let found = read("t", "turn");
        assert_eq!(ids(&found.runtime_requests), ["native"]);
        assert_eq!(ids(&found.nodes), ["node:native"]);
        assert_eq!(ids(&found.turn_items), ["item:native"]);
        assert_eq!(read("t", "missing"), PendingNativeUserInputs::default());
        assert_eq!(read("other", "turn"), PendingNativeUserInputs::default());
    }
}

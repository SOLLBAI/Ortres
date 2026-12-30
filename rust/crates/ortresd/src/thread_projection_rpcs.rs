//! `orchestration.getThreadProjection` (`apps/server/src/ws.ts`): the thread's 77-row snapshot
//! window from `ThreadManagementService.getThreadSnapshotWindow`, projected for the wire and
//! bounded by `buildBoundedThreadProjection`.
//!
//! Node imports a migrated v1 transcript first, which writes, so a thread with one pending goes to
//! Node. A missing or deleted thread fails with `OrchestrationV2GetThreadProjectionError` around
//! the orchestrator's `OrchestratorProjectionError` and the store's
//! `ProjectionStoreThreadNotFoundError`. A store read error carries Node's decode failure as its
//! cause, which this port cannot write, so it goes to Node too. Without a Node the thread service
//! answers what is left here.

use ortres_store::thread_projection_window::{
    SnapshotWindowOptions, THREAD_HISTORY_SNAPSHOT_ROW_LIMIT, ThreadSnapshotWindowRead,
    get_thread_snapshot_window,
};
use ortres_store::thread_projection_wire::bounded_thread_projection_for_wire;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::methods::is_untrimmed;

/// `OrchestrationV2GetThreadProjectionInput`: `{ threadId }`.
pub fn is_valid_input(payload: &Value) -> bool {
    payload
        .get("threadId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
}

/// The projection, `Err` with the encoded RPC error, or `None` for Node to answer.
pub fn answer(connection: &Connection, thread_id: &str) -> Option<Result<Value, Value>> {
    if pending_legacy_transcript(connection, thread_id)? {
        return None;
    }
    let options = SnapshotWindowOptions {
        row_limit: THREAD_HISTORY_SNAPSHOT_ROW_LIMIT,
        ..SnapshotWindowOptions::default()
    };
    match get_thread_snapshot_window(connection, thread_id, &options).ok()? {
        ThreadSnapshotWindowRead::Snapshot(snapshot) => {
            bounded_thread_projection_for_wire(&snapshot.projection).map(Ok)
        }
        ThreadSnapshotWindowRead::ThreadNotFound(missing) => {
            Some(Err(thread_not_found_error(thread_id, &missing)))
        }
        ThreadSnapshotWindowRead::ReadError(_) | ThreadSnapshotWindowRead::HandBack => None,
    }
}

/// `OrchestrationV2GetThreadProjectionError` for a thread whose projection (or whose fork
/// source's, `missing`) does not exist, with `Schema.Defect` causes as `{ name, message, cause }`.
fn thread_not_found_error(thread_id: &str, missing: &str) -> Value {
    json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id,
        "message": format!("Failed to load orchestration V2 thread {thread_id}"),
        "cause": {
            "name": "OrchestratorProjectionError",
            "message": format!("Failed to load orchestration projection for thread {thread_id}."),
            "cause": {
                "name": "ProjectionStoreThreadNotFoundError",
                "message": format!("No orchestration projection exists for thread {missing}."),
            },
        },
    })
}

pub(crate) fn pending_legacy_transcript(connection: &Connection, thread_id: &str) -> Option<bool> {
    let mut statement = connection
        .prepare(
            "SELECT 1 FROM orchestration_v2_legacy_imports
             WHERE thread_id = ?1 AND transcript_imported_at IS NULL",
        )
        .ok()?;
    statement.exists([thread_id]).ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts`: `rpc_<thread>.json` is
    // what Node's `orchestration.getThreadProjection` handler sends, or `{ error }` with the
    // encoded error it fails with.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/thread_projection/world.sql");
    const FORKS: &str = include_str!("../../../fixtures/golden/thread_projection/forks.sql");
    const WIRE: &str = include_str!("../../../fixtures/golden/thread_projection/wire.sql");
    const LEGACY_IMPORTS: &str = "CREATE TABLE orchestration_v2_legacy_imports (
        thread_id TEXT PRIMARY KEY,
        source_updated_at TEXT NOT NULL,
        shell_imported_at TEXT NOT NULL,
        transcript_imported_at TEXT,
        imported_message_count INTEGER NOT NULL DEFAULT 0,
        last_error TEXT
    );";

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(LEGACY_IMPORTS).unwrap();
        connection.execute_batch(world).unwrap();
        connection
    }

    fn golden(name: &str) -> String {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::to_string(&serde_json::from_str::<Value>(&text).unwrap()).unwrap()
    }

    fn reply(connection: &Connection, thread_id: &str) -> String {
        let value = match answer(connection, thread_id).expect("answers") {
            Ok(projection) => projection,
            Err(error) => json!({ "error": error }),
        };
        serde_json::to_string(&value).unwrap()
    }

    #[test]
    fn thread_projection_rpcs_return_the_golden_projection() {
        let world = open(WORLD);
        for thread_id in ["plain", "side", "rolled", "pending", "nodefork", "ptfork"] {
            assert_eq!(
                reply(&world, thread_id),
                golden(&format!("rpc_{thread_id}"))
            );
        }
        let forks = open(FORKS);
        for thread_id in [
            "f1", "f2", "fbefore", "fafter", "fturns", "fquiet", "c1", "self",
        ] {
            assert_eq!(
                reply(&forks, thread_id),
                golden(&format!("rpc_{thread_id}"))
            );
        }
        let wire = open(WIRE);
        for thread_id in ["wire", "team", "heavy"] {
            assert_eq!(reply(&wire, thread_id), golden(&format!("rpc_{thread_id}")));
        }
    }

    #[test]
    fn thread_projection_rpcs_fail_like_node_for_a_missing_thread() {
        let world = open(WORLD);
        assert_eq!(reply(&world, "missing"), golden("rpc_missing"));
        let forks = open(FORKS);
        // Deleted, and a fork whose source does not exist.
        assert_eq!(reply(&forks, "gone"), golden("rpc_gone"));
        assert_eq!(reply(&forks, "fmissing"), golden("rpc_fmissing"));
    }

    #[test]
    fn thread_projection_rpcs_hand_back_read_errors_and_legacy_imports() {
        let world = open(WORLD);
        // Node's error carries the decode failure.
        assert_eq!(answer(&world, "broken"), None);
        world
            .execute_batch(
                "INSERT INTO orchestration_v2_legacy_imports
                 (thread_id, source_updated_at, shell_imported_at)
                 VALUES ('plain', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');",
            )
            .unwrap();
        assert_eq!(answer(&world, "plain"), None);
        world
            .execute_batch(
                "UPDATE orchestration_v2_legacy_imports
                 SET transcript_imported_at = '2026-01-01T00:00:00.000Z';",
            )
            .unwrap();
        assert_eq!(reply(&world, "plain"), golden("rpc_plain"));
    }

    /// Node writes `1e+21` and `\ud83d`, where serde_json would write `1e21` and U+FFFD.
    #[test]
    fn thread_projection_rpcs_hand_back_values_serde_json_writes_otherwise() {
        for value in ["1e+21", r#""\ud83d""#] {
            let world = open(WORLD);
            let edit = |sql: &str| world.execute(sql, [value]).unwrap();
            edit(
                r#"UPDATE orchestration_v2_projection_runs
                   SET payload_json = json_set(payload_json, '$.output', json(
                     '{"value":' || ?1 || ',"submittedAt":"2026-01-01T00:00:00.000Z"}'))
                   WHERE thread_id = 'plain'"#,
            );
            assert_eq!(answer(&world, "plain"), None, "{value}");

            // Newer rows push the card of the pending request out of the window.
            world
                .execute_batch(
                    r#"INSERT INTO orchestration_v2_projection_turn_items
                         (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at,
                          payload_json)
                       WITH RECURSIVE newer(n) AS (
                         SELECT 1 UNION ALL SELECT n + 1 FROM newer WHERE n < 90
                       )
                       SELECT 'newer-' || n, thread_id, run_id, 10 + n, type, status, updated_at,
                         json_set(payload_json, '$.id', 'newer-' || n, '$.ordinal', 10 + n)
                       FROM newer JOIN orchestration_v2_projection_turn_items
                       WHERE turn_item_id = 'item-pending-1';
                       UPDATE orchestration_v2_projection_turn_items
                       SET type = 'user_input_request', payload_json = json_set(
                         json_remove(payload_json, '$.requestKind', '$.prompt'),
                         '$.type', 'user_input_request',
                         '$.questions', json('[]'),
                         '$.questionAnswer', json('{"requestId":"req-pending","answers":{"q":0},"attachmentsByQuestionId":{}}'))
                       WHERE turn_item_id = 'item-pending-2';"#,
                )
                .unwrap();
            let projection = answer(&world, "pending").unwrap().unwrap();
            let items = projection["turnItems"].as_array().unwrap();
            let has = |id: &str| items.iter().any(|item| item["id"] == id);
            assert!(has("item-pending-2") && !has("item-pending-3"));
            edit(
                r#"UPDATE orchestration_v2_projection_turn_items
                   SET payload_json = replace(payload_json, '"q":0', '"q":' || ?1)"#,
            );
            assert_eq!(answer(&world, "pending"), None, "{value}");
        }
    }

    #[test]
    fn thread_projection_rpcs_take_a_thread_id() {
        assert!(is_valid_input(&json!({"threadId": "thread-1"})));
        assert!(!is_valid_input(&json!({"threadId": ""})));
        assert!(!is_valid_input(&json!({"threadId": " thread-1"})));
        assert!(!is_valid_input(&json!({"threadId": 1})));
        assert!(!is_valid_input(&json!({})));
    }
}

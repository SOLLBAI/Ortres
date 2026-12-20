//! `orchestration.getNativeChildWork` (`apps/server/src/orchestration-v2/NativeChildWorkQuery.ts`).
//!
//! A thread that is not a provider-native subagent has no native child work and answers
//! `{ children: [] }`. Reading a provider-native subagent's Antigravity transcript is not ported
//! yet, and a thread this port cannot find or decode is Node's to answer, so both hand back.

use ortres_store::thread_payload::decode_thread_payload;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::methods::is_untrimmed;

/// `OrchestrationV2GetNativeChildWorkInput`: `{ threadId }`.
pub fn is_valid_input(payload: &Value) -> bool {
    payload
        .get("threadId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
}

/// `NO_CHILDREN`, or `None` for Node to answer.
pub fn answer(connection: &Connection, thread_id: &str) -> Option<Value> {
    let payload = thread_payload(connection, thread_id)?;
    let thread = decode_thread_payload(&payload)?;
    (!is_provider_native_subagent(&thread)).then(|| json!({ "children": [] }))
}

fn thread_payload(connection: &Connection, thread_id: &str) -> Option<String> {
    connection
        .query_row(
            "SELECT payload_json
             FROM orchestration_v2_projection_threads
             WHERE thread_id = ?1
             LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .ok()
}

/// `isProviderNativeSubagentThread` with the parent and node-fork checks `getNativeChildWork`
/// applies before reading the subagent's work.
fn is_provider_native_subagent(thread: &Value) -> bool {
    let lineage = &thread["lineage"];
    lineage["relationshipToParent"] == "subagent"
        && thread["creationSource"] == "provider"
        && !lineage["parentThreadId"].is_null()
        && thread["forkedFrom"]["type"] == "node"
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const MIN_THREAD: &str = r#"{"id":"t1","projectId":"p1","title":"First thread","providerInstanceId":"codex","modelSelection":{"instanceId":"codex","model":"gpt-5"},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"activeProviderThreadId":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"},"forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:05:00.000Z","archivedAt":null,"deletedAt":null,"createdBy":"user","creationSource":"web"}"#;

    fn open(payload: Option<&str>) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                    thread_id TEXT PRIMARY KEY,
                    payload_json TEXT NOT NULL
                );",
            )
            .unwrap();
        if let Some(payload) = payload {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads (thread_id, payload_json)
                     VALUES ('t1', ?1)",
                    [payload],
                )
                .unwrap();
        }
        connection
    }

    fn native_subagent() -> String {
        let thread: Value = serde_json::from_str(MIN_THREAD).unwrap();
        let mut thread = thread;
        thread["id"] = json!("t2");
        thread["creationSource"] = json!("provider");
        thread["lineage"]["parentThreadId"] = json!("t1");
        thread["lineage"]["relationshipToParent"] = json!("subagent");
        thread["forkedFrom"] = json!({ "type": "node", "nodeId": "n1" });
        thread.to_string()
    }

    #[test]
    fn answers_no_children_for_a_non_native_thread() {
        assert_eq!(
            answer(&open(Some(MIN_THREAD)), "t1"),
            Some(json!({ "children": [] }))
        );
    }

    #[test]
    fn hands_back_a_provider_native_subagent() {
        assert_eq!(answer(&open(Some(&native_subagent())), "t1"), None);
    }

    #[test]
    fn remains_local_when_a_native_field_is_missing() {
        for mutate in [
            (|t: &mut Value| t["creationSource"] = json!("web")) as fn(&mut Value),
            |t: &mut Value| t["lineage"]["relationshipToParent"] = json!("fork"),
            |t: &mut Value| t["lineage"]["parentThreadId"] = json!(null),
            |t: &mut Value| {
                t["forkedFrom"] = json!({ "type": "run", "threadId": "t1", "runId": "r1" })
            },
            |t: &mut Value| t["forkedFrom"] = json!(null),
        ] {
            let mut thread: Value = serde_json::from_str(&native_subagent()).unwrap();
            mutate(&mut thread);
            assert_eq!(
                answer(&open(Some(&thread.to_string())), "t1"),
                Some(json!({ "children": [] })),
                "thread: {thread}"
            );
        }
    }

    #[test]
    fn hands_back_missing_or_undecodable_threads() {
        assert_eq!(answer(&open(None), "t1"), None);
        assert_eq!(answer(&open(Some("not json")), "t1"), None);
        assert_eq!(answer(&open(Some("{}")), "t1"), None);
    }

    #[test]
    fn invalid_input_hands_back() {
        for payload in [
            json!(null),
            json!({}),
            json!({ "threadId": "" }),
            json!({ "threadId": " t1 " }),
            json!({ "threadId": 1 }),
        ] {
            assert!(!is_valid_input(&payload), "payload: {payload}");
        }
        assert!(is_valid_input(&json!({ "threadId": "t1" })));
    }
}

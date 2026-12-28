//! The parts of `TurnStartReads.test.ts` about the two reads, and the fork rule.

use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::*;
use crate::thread_records::test_fixture::*;

const THREAD: &str = "thread:completion-reads";
const RUN: &str = "run:completion-reads";
const OLD_RUN: &str = "run:old";
const MESSAGE: &str = "message:completion-reads";

fn context(connection: &Connection, thread_id: &str) -> TurnStartContext {
    get_turn_start_context(connection, thread_id, RUN).unwrap()
}

fn history(connection: &Connection, thread_id: &str, runs: Option<&[&str]>) -> Vec<Value> {
    let runs = runs.map(strings);
    get_turn_start_history(connection, thread_id, runs.as_deref()).unwrap()
}

fn queued(id: &str, ordinal: u32, patch: Value) -> Value {
    let run = with(
        run(THREAD, id, ordinal, "queued"),
        json!({
            "userMessageId": MESSAGE,
            "rootNodeId": "startup:root",
            "startedAt": null,
            "completedAt": null,
        }),
    );
    with(run, patch)
}

fn put_run(connection: &Connection, run: Value) {
    apply(connection, "run.updated", THREAD, run);
}

fn put_message(connection: &Connection, patch: Value) {
    let input = json!({
        "runId": RUN,
        "text": "Continue",
        "delegatedCompletion": { "parentRunId": "parent-run", "generation": 1, "taskIds": [] },
    });
    let message = with(with(message(THREAD, MESSAGE, "user"), input), patch);
    apply(connection, "message.updated", THREAD, message);
}

fn old_command() -> Value {
    turn_item(
        THREAD,
        "item:history",
        1,
        json!({
            "runId": OLD_RUN,
            "title": "old command",
            "type": "command_execution",
            "input": "echo history",
            "output": "historical result",
        }),
    )
}

/// A thread with an old run, a queued one, and stored rows of the old history that do not decode.
fn started() -> Connection {
    let connection = database();
    apply(&connection, "thread.created", THREAD, thread(THREAD));
    let run = queued(RUN, 2, json!({}));
    put_run(&connection, run.clone());
    let root = with(
        node(THREAD, "startup:root", &run, "root_turn", "pending"),
        json!({
            "checkpointScopeId": "startup:shared-scope",
            "startedAt": null,
            "completedAt": null,
        }),
    );
    apply(&connection, "node.updated", THREAD, root);
    apply(
        &connection,
        "checkpoint-scope.created",
        THREAD,
        json!({
            "id": "startup:shared-scope",
            "threadId": THREAD,
            "runId": OLD_RUN,
            "nodeId": "startup:earlier-root",
            "parentScopeId": null,
            "providerThreadId": null,
            "kind": "root_run",
            "ordinalWithinParent": 0,
            "advancesAppRunCount": true,
            "cwd": "/repo/worktree",
            "createdAt": NOW,
        }),
    );
    put_message(&connection, json!({}));
    put_run(
        &connection,
        queued(OLD_RUN, 1, json!({ "status": "completed" })),
    );
    apply(&connection, "turn-item.updated", THREAD, old_command());
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
          (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
          VALUES ('obsolete-history', ?1, NULL, NULL, 'assistant', 0, ?2, ?2, '{\"obsolete\":true}')",
            params![THREAD, NOW],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
          (turn_item_id, thread_id, run_id, node_id, provider_thread_id, provider_turn_id,
            type, status, ordinal, updated_at, payload_json)
          VALUES ('obsolete-tool', ?1, ?2, NULL, NULL, NULL,
            'tool_call', 'completed', 2, ?3, '{\"obsolete\":true}')",
            params![THREAD, OLD_RUN, NOW],
        )
        .unwrap();
    connection
}

#[test]
fn loads_startup_state_without_obsolete_transcript_payloads() {
    let connection = started();
    let TurnStartContext {
        records,
        has_conversation,
    } = context(&connection, THREAD);
    assert_eq!(records.thread["id"], THREAD);
    assert_eq!(ids(&records.runs), [OLD_RUN, RUN]);
    assert_eq!(ids(&records.nodes), ["startup:root"]);
    assert_eq!(ids(&records.checkpoint_scopes), ["startup:shared-scope"]);
    assert_eq!(field(&records.messages, "text"), ["Continue"]);
    assert_eq!(records.turn_items, Vec::<Value>::new());
    assert!(has_conversation);
}

#[test]
fn reads_the_history_of_all_runs_or_of_the_named_ones() {
    let connection = started();
    assert_eq!(ids(&history(&connection, THREAD, None)), ["item:history"]);
    let of = |runs: &[&str]| history(&connection, THREAD, Some(runs)).len();
    assert_eq!((of(&[OLD_RUN]), of(&[RUN]), of(&[])), (1, 0, 0));
}

#[test]
fn a_compact_command_alone_is_no_conversation() {
    let connection = started();
    for text in ["/compact", " \t/COMPACT\n", "\u{a0}/compact\u{3000}"] {
        put_message(&connection, json!({ "text": text }));
        assert!(!context(&connection, THREAD).has_conversation, "{text:?}");
    }
    let old = json!({ "id": "old-compact", "runId": OLD_RUN, "text": "\t/COMPACT\n" });
    put_message(&connection, old);
    let messages = context(&connection, THREAD).records.messages;
    assert!(ids(&messages).contains(&"old-compact"));
}

#[test]
fn reads_the_message_that_a_manual_continuation_never_sent() {
    let connection = started();
    let original = json!({ "id": "unsent-original", "runId": OLD_RUN, "text": "Original request" });
    put_message(&connection, original);
    let interrupted = json!({ "status": "interrupted", "userMessageId": "unsent-original" });
    put_run(&connection, queued(OLD_RUN, 1, interrupted));
    let continues = |id: &str| json!({ "manualContinuationOfRunId": id });
    put_run(&connection, queued(RUN, 3, continues("unsent-retry")));
    let retry = with(continues(OLD_RUN), json!({ "status": "interrupted" }));
    put_run(&connection, queued("unsent-retry", 2, retry));
    let messages = context(&connection, THREAD).records.messages;
    let original = messages.iter().find(|row| row["id"] == "unsent-original");
    assert_eq!(original.unwrap()["text"], "Original request");
}

#[test]
fn reads_nothing_of_another_thread() {
    let connection = started();
    apply(&connection, "thread.created", "other", thread("other"));
    let other = context(&connection, "other");
    assert_eq!(other.records.messages, Vec::<Value>::new());
    assert!(!other.has_conversation);
    assert_eq!(history(&connection, "other", Some(&[OLD_RUN])).len(), 0);
    let missing = get_turn_start_context(&connection, "missing", RUN).unwrap_err();
    assert!(matches!(missing, ControlReadError::ThreadNotFound(_)));
}

#[test]
fn a_fork_inherits_a_conversation_unless_its_handoff_delivers_none() {
    let thread = json!({ "id": "fork", "forkedFrom": { "type": "run" } });
    let transfer = |resolution: Value| json!({ "type": "fork", "targetThreadId": "fork", "resolution": resolution });
    let portable = [transfer(
        json!({ "strategy": "portable_context", "contextHandoffId": "handoff" }),
    )];
    let handoff =
        |messages: Value| [json!({ "id": "handoff", "history": { "messages": messages } })];
    let inherits = |transfers: &[Value], handoffs: &[Value]| {
        inherits_fork_conversation(&thread, transfers, handoffs)
    };
    assert!(inherits(&[], &[]));
    assert!(inherits(&[transfer(json!({ "strategy": "native" }))], &[]));
    assert!(!inherits(&portable, &[]));
    assert!(!inherits(&portable, &handoff(json!([]))));
    assert!(inherits(&portable, &handoff(json!([{ "text": "Hi" }]))));
    let plain = json!({ "id": "fork", "forkedFrom": null });
    assert!(!inherits_fork_conversation(&plain, &[], &[]));
}

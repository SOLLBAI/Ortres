//! `interruptTurn`, for turns that run.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::{
    Entry, Harness, Setup, answer, delayed, emit, exchange, held, item_statuses, notify, of_type,
    preamble, replay_turn, subagents, turn_completed, turn_items,
};

const THREAD: &str = "native-codex-interrupt-thread";
const TURN: &str = "native-codex-interrupt-turn";
const CHILD_THREAD: &str = "native-codex-interrupt-child-thread";
const CHILD_TURN: &str = "native-codex-interrupt-child-turn";
const LATE_CHILD_TURN: &str = "native-codex-interrupt-late-child-turn";
const CHILD_COMMAND: &str = "exec-codex-interrupt-child-command";
const PROMPT: &str = "Run a long foreground command and wait until interrupted.";

fn command(id: &str, process_id: &str, status: &str) -> Value {
    json!({
        "type": "commandExecution",
        "id": id,
        "command": format!("run {id}"),
        "processId": process_id,
        "status": status,
        "exitCode": (status == "completed").then_some(0),
    })
}

fn item_event(phase: &str, thread: &str, turn: &str, item: Value) -> Entry {
    notify(
        &format!("item/{phase}"),
        json!({ "threadId": thread, "turnId": turn, "item": item }),
    )
}

fn started(thread: &str, turn: &str) -> Entry {
    notify(
        "turn/started",
        json!({ "threadId": thread, "turn": replay_turn(turn, "inProgress") }),
    )
}

fn interrupt(id: u64, thread: &str, turn: &str) -> [Entry; 2] {
    exchange(
        id,
        "turn/interrupt",
        json!({ "threadId": thread, "turnId": turn }),
        json!({ "result": {} }),
    )
}

fn terminate(id: u64, thread: &str, process_id: &str, terminated: bool) -> [Entry; 2] {
    exchange(
        id,
        "thread/backgroundTerminals/terminate",
        json!({ "threadId": thread, "processId": process_id }),
        json!({ "result": { "terminated": terminated } }),
    )
}

fn unsubscribe(id: u64, thread: &str) -> [Entry; 2] {
    exchange(
        id,
        "thread/unsubscribe",
        json!({ "threadId": thread }),
        json!({ "result": { "status": "unsubscribed" } }),
    )
}

fn index_of(events: &[Value], found: impl Fn(&Value) -> bool) -> usize {
    events.iter().position(found).unwrap()
}

// CodexAdapterV2.test.ts:3216
#[tokio::test(start_paused = true)]
async fn waits_for_native_start_before_interrupting_a_queued_turn() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(6);
    let mut queued = replay_turn(TURN, "inProgress");
    queued["startedAt"] = Value::Null;
    entries.push(answer(3, "queued", json!({ "turn": queued })));
    entries.push(started(THREAD, TURN));
    entries.extend(interrupt(4, THREAD, TURN));
    entries.push(turn_completed(THREAD, TURN, "interrupted"));
    let harness = Setup::new("early-stop", entries)
        .gate(delayed(&[("turn/started", 1_000)]))
        .start()
        .await;
    harness.run_turn("early-stop-attempt", PROMPT).await;
    let session = harness.session.clone();
    let stop = harness.stop_of(TURN);
    let stopping = tokio::spawn(async move { session.interrupt_turn(stop).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        harness.seen.params_of("turn/interrupt"),
        Vec::<Value>::new()
    );
    stopping.await.unwrap().unwrap();
    assert_eq!(harness.seen.params_of("turn/interrupt").len(), 1);
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
    assert!(!harness.session.has_pending_background_work());
}

// CodexAdapterV2.test.ts:4912, the Stop rows.
#[tokio::test]
async fn settles_unfinished_items_when_codex_refuses_the_stop() {
    for (item_type, shown) in [
        ("contextCompaction", "compaction"),
        ("webSearch", "web_search"),
    ] {
        let item = |id: &str| {
            let mut item = json!({ "type": item_type, "id": id });
            if item_type == "webSearch" {
                item["query"] = json!("Ortres");
                item["action"] = Value::Null;
            }
            item
        };
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.push(item_event("started", THREAD, TURN, item("completed-item")));
        entries.push(item_event(
            "completed",
            THREAD,
            TURN,
            item("completed-item"),
        ));
        entries.push(item_event("started", THREAD, TURN, item("unfinished-item")));
        entries.extend(exchange(
            4,
            "turn/interrupt",
            json!({ "threadId": THREAD, "turnId": TURN }),
            json!({ "error": { "code": -32000, "message": "Interrupt failed" } }),
        ));
        let harness = Setup::new("refused-stop", entries).start().await;
        harness.run_turn("refused-stop-attempt", PROMPT).await;
        harness
            .until_events(|events| item_statuses(events, "unfinished-item").len() == 1)
            .await;
        let refused = harness.interrupt(TURN).await.unwrap_err().to_cause();
        assert_eq!(refused["_tag"], "ProviderAdapterInterruptError");
        harness.await_terminals(1).await;
        assert_eq!(harness.terminal_statuses(), ["interrupted"]);
        let events = harness.events();
        assert_eq!(
            item_statuses(&events, "unfinished-item"),
            ["running", "interrupted"]
        );
        assert_eq!(
            item_statuses(&events, "completed-item"),
            ["running", "completed"]
        );
        assert_eq!(turn_items(&events, shown).len(), 4);
    }
}

// CodexAdapterV2.test.ts:7028, the stop row.
#[tokio::test]
async fn cancels_generating_images_when_a_completed_turn_is_stopped() {
    let image = |id: &str| {
        let item = json!({
            "type": "imageGeneration",
            "id": id,
            "revisedPrompt": "A friendly green tree",
            "transparentBackground": true,
            "status": "inProgress",
            "result": "",
        });
        item_event("started", THREAD, TURN, item)
    };
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend([
        image("first"),
        image("second"),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("stopped-image", entries).start().await;
    harness.run_turn("stopped-image-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert!(harness.session.has_pending_background_work());
    let mut stop = harness.stop_of(TURN);
    stop.request_runtime_restart = Some(true);
    harness.session.interrupt_turn(stop).await.unwrap();
    let cleared =
        |event: &Value| event["type"] == "background_work.updated" && event["pending"] == false;
    harness
        .until_events(|events| events.iter().any(cleared))
        .await;
    assert!(!harness.session.has_pending_background_work());
    let events = harness.events();
    for id in ["first", "second"] {
        assert_eq!(item_statuses(&events, id), ["running", "cancelled"]);
    }
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    let ended = index_of(&events, |event| event["type"] == "turn.terminal");
    assert!(ended < index_of(&events, cleared));
}

// CodexAdapterV2.test.ts:8515
#[tokio::test]
async fn contains_commands_that_start_before_and_after_the_interrupt_response() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    let one = |status: &str| command("one", "57680", status);
    entries.push(item_event("started", THREAD, TURN, one("inProgress")));
    entries.extend(interrupt(4, THREAD, TURN));
    let two = command("two", "57681", "inProgress");
    entries.push(item_event("started", THREAD, TURN, two));
    entries.push(turn_completed(THREAD, TURN, "interrupted"));
    entries.extend(terminate(5, THREAD, "57680", false));
    entries.extend(exchange(
        6,
        "thread/backgroundTerminals/list",
        json!({ "threadId": THREAD }),
        json!({ "result": { "data": [], "nextCursor": null } }),
    ));
    entries.extend(terminate(7, THREAD, "57681", true));
    entries.push(item_event("completed", THREAD, TURN, one("completed")));
    entries.extend(unsubscribe(8, THREAD));
    let harness = Setup::new("codex-interrupt-mid-command", entries)
        .start()
        .await;
    harness.run_turn("mid-command-attempt", PROMPT).await;
    harness
        .until_events(|events| item_statuses(events, "one").len() == 1)
        .await;
    harness.interrupt(TURN).await.unwrap();
    harness.await_terminals(1).await;
    assert!(!harness.session.has_pending_background_work());
    // Once this is answered, the late result was handled too.
    harness.unload().await;
    let events = harness.events();
    let ended = index_of(&events, |event| event["type"] == "turn.terminal");
    assert_eq!(
        item_statuses(&events[..ended], "one"),
        ["running", "interrupted"]
    );
    assert_eq!(
        item_statuses(&events[..ended], "two"),
        ["running", "interrupted"]
    );
    assert_eq!(turn_items(&events[ended..], "command_execution").len(), 0);
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
    assert_eq!(harness.wakes(), Vec::<String>::new());
    assert!(!harness.session.has_pending_background_work());
}

/// A turn whose child runs a command when the Stop comes, up to what Codex answers it.
fn child_command() -> Vec<Entry> {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    let spawned = json!({
        "type": "subAgentActivity",
        "id": "call-codex-interrupt-subagent",
        "kind": "started",
        "agentThreadId": CHILD_THREAD,
        "agentPath": "/root/stop_hold",
    });
    entries.push(item_event("completed", THREAD, TURN, spawned));
    entries.push(started(CHILD_THREAD, CHILD_TURN));
    let running = command(CHILD_COMMAND, "57682", "inProgress");
    entries.push(item_event("started", CHILD_THREAD, CHILD_TURN, running));
    entries.extend(interrupt(4, THREAD, TURN));
    entries.extend(interrupt(5, CHILD_THREAD, CHILD_TURN));
    entries.extend(terminate(6, CHILD_THREAD, "57682", true));
    entries
}

/// The root's end, and that of its child, which completed before the Stop reached it.
fn both_end() -> [Entry; 2] {
    [
        turn_completed(THREAD, TURN, "interrupted"),
        turn_completed(CHILD_THREAD, CHILD_TURN, "completed"),
    ]
}

async fn stop_with_child(harness: &Harness) {
    harness.run_turn("child-command-attempt", PROMPT).await;
    harness
        .until_events(|events| item_statuses(events, CHILD_COMMAND).len() == 1)
        .await;
    harness.interrupt(TURN).await.unwrap();
    harness.await_terminals(1).await;
}

fn provider_turn_statuses(events: &[Value], native_turn_id: &str) -> Vec<Value> {
    of_type(events, "provider_turn.updated")
        .iter()
        .map(|event| event["providerTurn"].clone())
        .filter(|turn| turn["nativeTurnRef"]["nativeId"] == native_turn_id)
        .map(|turn| turn["status"].clone())
        .collect()
}

/// `assertChildProviderTerminalBeforeRoot`.
fn assert_child_ends_before_root(harness: &Harness) {
    let events = harness.events();
    let ended = index_of(&events, |event| event["type"] == "turn.terminal");
    let root = harness.thread_id.as_str();
    let child_turn = index_of(&events, |event| {
        event["type"] == "provider_turn.updated"
            && event["threadId"] != root
            && event["providerTurn"]["status"] == "interrupted"
    });
    let child_thread = index_of(&events[child_turn..], |event| {
        event["type"] == "provider_thread.updated"
            && event["providerThread"]["appThreadId"] != root
            && event["providerThread"]["status"] == "idle"
    });
    assert!(child_turn + child_thread < ended);
}

// CodexAdapterV2.test.ts:8812
#[tokio::test]
async fn contains_a_childs_commands_and_keeps_stop_authoritative() {
    let mut entries = child_command();
    entries.extend(both_end());
    let harness = Setup::new("codex-interrupt-subagent-command", entries)
        .start()
        .await;
    stop_with_child(&harness).await;
    assert_eq!(harness.terminal_statuses(), ["interrupted"]);
    let events = harness.events();
    assert_eq!(
        item_statuses(&events, CHILD_COMMAND),
        ["running", "interrupted"]
    );
    let updates = subagents(&events);
    assert_eq!(updates.last().unwrap()["status"], "interrupted");
    // A running child reports its current command as progress.
    assert!(
        updates
            .iter()
            .any(|update| update["status"] == "running" && update["progress"].is_string())
    );
    assert_child_ends_before_root(&harness);
    assert!(!harness.session.has_pending_background_work());
}

// CodexAdapterV2.test.ts:8928
#[tokio::test]
async fn interrupts_children_that_start_during_the_stop() {
    let mut entries = child_command();
    entries.push(started(CHILD_THREAD, LATE_CHILD_TURN));
    entries.extend(both_end());
    entries.extend(interrupt(7, CHILD_THREAD, LATE_CHILD_TURN));
    let harness = Setup::new("codex-interrupt-late-subagent-turn", entries)
        .start()
        .await;
    stop_with_child(&harness).await;
    assert_eq!(
        provider_turn_statuses(&harness.events(), LATE_CHILD_TURN),
        ["running", "interrupted"]
    );
    assert_child_ends_before_root(&harness);
    assert!(!harness.session.has_pending_background_work());
}

// CodexAdapterV2.test.ts:9059
#[tokio::test]
async fn keeps_reading_while_it_interrupts_a_child_that_starts_after_the_stop() {
    let mut entries = child_command();
    entries.extend(both_end());
    entries.push(emit(
        "after stop",
        json!({
            "method": "turn/started",
            "params": {
                "threadId": CHILD_THREAD,
                "turn": replay_turn(LATE_CHILD_TURN, "inProgress"),
            },
        }),
    ));
    entries.extend(interrupt(7, CHILD_THREAD, LATE_CHILD_TURN));
    entries.push(notify(
        "thread/goal/updated",
        json!({
            "threadId": THREAD,
            "turnId": null,
            "goal": {
                "threadId": THREAD,
                "objective": PROMPT,
                "status": "paused",
                "tokenBudget": null,
                "tokensUsed": 0,
                "timeUsedSeconds": 0,
                "createdAt": 1_782_622_440,
                "updatedAt": 1_782_622_450,
            },
        }),
    ));
    let (start, gate) = held("after stop");
    let harness = Setup::new("codex-interrupt-subagent-after-stop", entries)
        .gate(gate)
        .start()
        .await;
    stop_with_child(&harness).await;
    start.send_replace(true);
    harness
        .until_events(|events| {
            of_type(events, "provider_thread.updated")
                .iter()
                .any(|event| event["providerThread"]["goal"]["status"] == "paused")
        })
        .await;
    assert_eq!(harness.seen.params_of("turn/interrupt").len(), 3);
    assert_eq!(
        provider_turn_statuses(&harness.events(), LATE_CHILD_TURN),
        Vec::<Value>::new()
    );
}

// CodexAdapterV2.test.ts:12356
#[tokio::test(start_paused = true)]
async fn keeps_a_turn_open_after_an_unconfirmed_stop() {
    for ending in [
        "later",
        "unloaded",
        "past the deadline",
        "second Stop fails",
    ] {
        let past_deadline = ending == "past the deadline";
        let usage = json!({
            "totalTokens": 15,
            "inputTokens": 10,
            "cachedInputTokens": 2,
            "outputTokens": 5,
            "reasoningOutputTokens": 1,
        });
        let mut entries = preamble(THREAD, TURN, PROMPT);
        let [asked, acknowledged] = interrupt(4, THREAD, TURN);
        entries.extend([
            asked,
            notify(
                "thread/tokenUsage/updated",
                json!({
                    "threadId": THREAD,
                    "turnId": TURN,
                    "tokenUsage": { "total": usage, "last": usage, "modelContextWindow": 200_000 },
                }),
            ),
            acknowledged,
        ]);
        if ending == "second Stop fails" {
            entries.extend(exchange(
                5,
                "turn/interrupt",
                json!({ "threadId": THREAD, "turnId": TURN }),
                json!({ "error": { "code": -32603, "message": "internal error" } }),
            ));
        }
        if ending == "unloaded" {
            entries.extend(unsubscribe(5, THREAD));
        } else {
            entries.push(turn_completed(THREAD, TURN, "completed"));
        }
        // A slow acknowledgement leaves the adapter's own wait running past the caller's deadline.
        let gate = if past_deadline {
            delayed(&[("turn/interrupt", 6_000), ("turn/completed", 20_000)])
        } else {
            delayed(&[("turn/completed", 20_000)])
        };
        let harness = Setup::new("unconfirmed-stop", entries)
            .gate(gate)
            .start()
            .await;
        harness.run_turn("unconfirmed-stop-attempt", PROMPT).await;
        let stopped = tokio::time::timeout(Duration::from_secs(15), harness.interrupt(TURN)).await;
        if past_deadline {
            assert!(stopped.is_err());
        } else {
            let error = stopped.unwrap().unwrap_err().to_cause();
            assert_eq!(error["_tag"], "ProviderAdapterInterruptTimeoutError");
        }
        assert_eq!(harness.terminals(), Vec::<Value>::new());
        if ending == "second Stop fails" {
            assert!(harness.interrupt(TURN).await.is_err());
            assert_eq!(harness.terminals(), Vec::<Value>::new());
        }
        if ending == "unloaded" {
            harness.unload().await;
        }
        harness.await_terminals(1).await;
        assert_eq!(harness.terminal_statuses(), ["interrupted"], "{ending}");
    }
}

//! Commands that outlive their turn.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::{
    Entry, Harness, Setup, emit, exchange, held, item_statuses, lock, notify, of_type, preamble,
    turn_completed, turn_items,
};
use crate::preview::port_scanner::discovery::CommandStop;

pub const THREAD: &str = "native-codex-bg-thread";
const TURN: &str = "native-codex-bg-turn";
const COMMAND: &str = "call-codex-bg-command";
const OTHER: &str = "call-codex-bg-other";
pub const PROMPT: &str = "Start the sleep in the background and reply STARTED.";

/// `backgroundCommandItem`.
pub fn command(status: &str) -> Value {
    let completed = status == "completed";
    json!({
        "type": "commandExecution",
        "id": COMMAND,
        "command": "sleep 20 && echo CODEX_BG_WAKE_DONE",
        "cwd": "/workspace",
        "processId": "4242",
        "status": status,
        "aggregatedOutput": completed.then_some("CODEX_BG_WAKE_DONE\n"),
        "exitCode": completed.then_some(0),
    })
}

fn other_command(status: &str) -> Value {
    let mut item = command(status);
    item["id"] = json!(OTHER);
    item["processId"] = json!("4243");
    if status == "completed" {
        item["aggregatedOutput"] = json!("CODEX_BG_OTHER_DONE\n");
    }
    item
}

fn item(label: &str, phase: &str, item: Value) -> Entry {
    let params = json!({ "threadId": THREAD, "turnId": TURN, "item": item });
    emit(
        label,
        json!({ "method": format!("item/{phase}"), "params": params }),
    )
}

pub fn late(result: Value) -> Entry {
    item("late", "completed", result)
}

/// A turn that starts `commands` and completes while they run.
pub fn turn_with(commands: impl IntoIterator<Item = Value>) -> Vec<Entry> {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend(
        commands
            .into_iter()
            .map(|command| item("command", "started", command)),
    );
    let answer = json!({
        "type": "agentMessage", "id": "root-answer-bg", "text": "STARTED", "phase": "final_answer",
    });
    entries.push(item("answer", "completed", answer));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries
}

/// A completed turn asks Codex which of its commands still have a live terminal.
pub fn list(id: u64, live: &[&str]) -> [Entry; 2] {
    let data: Vec<Value> = live.iter().map(|id| json!({ "processId": id })).collect();
    exchange(
        id,
        "thread/backgroundTerminals/list",
        json!({ "threadId": THREAD }),
        json!({ "result": { "data": data, "nextCursor": null } }),
    )
}

fn command_items(events: &[Value], key: &str) -> Vec<(Value, Value)> {
    turn_items(events, "command_execution")
        .into_iter()
        .map(|item| (item["status"].clone(), item[key].clone()))
        .collect()
}

fn last_lines(harness: &Harness) -> Vec<String> {
    let wakes = harness.wakes();
    wakes
        .iter()
        .map(|detail| detail.trim().lines().last().unwrap().to_owned())
        .collect()
}

// CodexAdapterV2.test.ts:7326
#[tokio::test]
async fn marks_a_command_that_wakes_the_agent_once_it_finishes() {
    let mut entries = turn_with([command("inProgress")]);
    entries.extend(list(4, &["4242"]));
    entries.push(late(command("completed")));
    let harness = Setup::new("codex-bg-exec-wake", entries).start().await;
    harness.run_turn("completion-wake-attempt", PROMPT).await;
    harness.await_continuations(1).await;
    // Restart recovery reads this to keep the wake the restart cut.
    assert_eq!(
        command_items(&harness.events(), "completionWake"),
        [
            (json!("running"), json!("always")),
            (json!("completed"), json!("always")),
        ]
    );
}

// CodexAdapterV2.test.ts:7372
#[tokio::test]
async fn wakes_for_every_command_but_the_one_the_user_stopped() {
    for (abandoned, woken) in [
        (false, &["CODEX_BG_OTHER_DONE"][..]),
        (true, &["CODEX_BG_OTHER_DONE", "CODEX_BG_WAKE_DONE"][..]),
    ] {
        let mut entries = turn_with([command("inProgress"), other_command("inProgress")]);
        entries.extend(list(4, &["4242", "4243"]));
        entries.push(item("other", "completed", other_command("completed")));
        entries.push(late(command("completed")));
        let (release, gate) = held("other");
        let harness = Setup::new("codex-bg-user-stop", entries)
            .gate(gate)
            .start()
            .await;
        harness.run_turn("user-stop-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let stops = {
            let watchers = lock(&harness.command_stops);
            assert_eq!(watchers[0].variable, "CODEX_TOOL_CALL_ID");
            let on_event = &watchers[0].on_event;
            let mut stops = vec![
                on_event(CommandStop::Stopping, "not-a-command".to_owned()),
                on_event(CommandStop::Stopping, COMMAND.to_owned()),
            ];
            if abandoned {
                stops.push(on_event(CommandStop::Abandoned, COMMAND.to_owned()));
            }
            stops
        };
        futures::future::join_all(stops).await;
        release.send_replace(true);
        harness
            .until_events(|events| item_statuses(events, COMMAND).len() == 2)
            .await;
        harness.await_continuations(woken.len()).await;
        assert!(!harness.session.has_pending_background_work());
        assert_eq!(last_lines(&harness), woken);
    }
}

// CodexAdapterV2.test.ts:7455
#[tokio::test]
async fn settles_a_command_codex_never_completed_once_its_terminal_is_gone() {
    let mut entries = turn_with([command("inProgress")]);
    entries.extend(list(4, &[]));
    // The terminal can leave the list before Codex reports the command's result.
    entries.push(late(command("completed")));
    let (complete, gate) = held("late");
    let harness = Setup::new("codex-bg-missing-completion", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("missing-completion-attempt", PROMPT).await;
    harness
        .until_events(|events| item_statuses(events, COMMAND).len() == 2)
        .await;
    assert!(!harness.session.has_pending_background_work());
    complete.send_replace(true);
    harness.await_continuations(1).await;
    let events = harness.events();
    assert_eq!(
        item_statuses(&events, COMMAND),
        ["running", "cancelled", "completed"]
    );
    // Its run stopped listening, so the late result says that it belongs to the session.
    let updates = of_type(&events, "turn_item.updated");
    let last = updates
        .iter()
        .rfind(|event| event["turnItem"]["nativeItemRef"]["nativeId"] == COMMAND)
        .unwrap();
    assert_eq!(last["sessionScoped"], true);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    assert_eq!(harness.wakes().len(), 1);
}

// CodexAdapterV2.test.ts:7536
#[tokio::test]
async fn routes_a_late_command_result() {
    // A sibling command finishes first.
    let mut entries = turn_with([command("inProgress"), other_command("inProgress")]);
    entries.extend(list(4, &["4243"]));
    entries.push(item("other", "completed", other_command("completed")));
    entries.push(late(command("completed")));
    let (complete, gate) = held("other");
    let harness = Setup::new("codex-bg-late-sibling", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("late-sibling-attempt", PROMPT).await;
    harness
        .until_events(|events| item_statuses(events, COMMAND).len() == 2)
        .await;
    complete.send_replace(true);
    harness.await_continuations(2).await;
    assert_eq!(
        item_statuses(&harness.events(), COMMAND),
        ["running", "cancelled", "completed"]
    );

    // Its process id is unknown and a terminal is unclaimed.
    let mut unknown = command("inProgress");
    unknown["processId"] = Value::Null;
    let mut entries = turn_with([unknown]);
    entries.extend(list(4, &["9999"]));
    entries.push(late(command("completed")));
    let harness = Setup::new("codex-bg-late-no-pid", entries).start().await;
    harness.run_turn("late-no-pid-attempt", PROMPT).await;
    harness.await_continuations(1).await;
    assert_eq!(
        item_statuses(&harness.events(), COMMAND),
        ["running", "completed"]
    );
}

// CodexAdapterV2.test.ts:7643
#[tokio::test]
async fn wakes_with_whole_characters_when_the_cuts_split_an_emoji() {
    let mut result = command("completed");
    result["command"] = json!(format!("{}🚀", "c".repeat(199)));
    result["aggregatedOutput"] = json!(format!("🚀{}\n", "x".repeat(999)));
    let mut entries = turn_with([command("inProgress")]);
    entries.extend(list(4, &["4242"]));
    entries.push(late(result));
    let harness = Setup::new("codex-bg-wake-surrogate", entries).start().await;
    harness.run_turn("wake-surrogate-attempt", PROMPT).await;
    harness.await_continuations(1).await;
    assert!(!harness.wakes()[0].contains('\u{fffd}'));
}

// CodexAdapterV2.test.ts:7693
#[tokio::test]
async fn keeps_commands_interrupted_after_their_thread_closed() {
    for with_monitor in [false, true] {
        let monitor = |status: &str| {
            json!({
                "type": "dynamicToolCall",
                "id": "persistent-monitor",
                "namespace": "grok",
                "tool": "monitor",
                "status": status,
                "arguments": { "persistent": true, "command": "tail -f" },
            })
        };
        // The answer comes after the notifications, so they were handled once `unload` returns.
        let unsubscribe = |id: u64, notifications: Vec<Entry>| {
            let [asked, answered] = exchange(
                id,
                "thread/unsubscribe",
                json!({ "threadId": THREAD }),
                json!({ "result": { "status": "notSubscribed" } }),
            );
            let mut entries = vec![asked];
            entries.extend(notifications);
            entries.push(answered);
            entries
        };
        let closed = |thread: &str| notify("thread/closed", json!({ "threadId": thread }));
        let mut entries = turn_with([command("inProgress")]);
        if with_monitor {
            let started = item("monitor", "started", monitor("inProgress"));
            entries.insert(entries.len() - 1, started);
        }
        entries.extend(list(4, &["4242"]));
        entries.extend(unsubscribe(5, vec![]));
        entries.extend(unsubscribe(6, vec![closed("unrelated-thread")]));
        entries.extend(unsubscribe(7, vec![closed(THREAD)]));
        let mut last = vec![closed(THREAD), late(command("completed"))];
        if with_monitor {
            last.push(item("monitor", "completed", monitor("completed")));
        }
        entries.extend(unsubscribe(8, last));
        let harness = Setup::new("codex-background-thread-closed", entries)
            .start()
            .await;
        harness.run_turn("thread-closed-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        harness
            .until_sent("thread/backgroundTerminals/list", 1)
            .await;
        harness.unload().await;
        assert!(harness.session.has_pending_background_work());
        harness.unload().await;
        assert!(harness.session.has_pending_background_work());
        harness.unload().await;
        assert_eq!(harness.session.has_pending_background_work(), with_monitor);
        harness.unload().await;
        let events = harness.events();
        assert_eq!(item_statuses(&events, COMMAND), ["running", "interrupted"]);
        let nodes: Vec<_> = of_type(&events, "node.updated")
            .iter()
            .map(|event| event["node"].clone())
            .filter(|node| node["nativeItemRef"]["nativeId"] == COMMAND)
            .map(|node| node["status"].clone())
            .collect();
        assert_eq!(nodes, ["running", "interrupted"]);
        assert_eq!(harness.terminal_statuses(), ["completed"]);
        assert_eq!(harness.wakes(), Vec::<String>::new());
        assert!(!harness.session.has_pending_background_work());
        assert!(
            !harness
                .session
                .has_pending_background_work_for_thread(&harness.provider_thread)
        );
    }
}

// CodexAdapterV2.test.ts:7919
#[tokio::test]
async fn stops_a_command_after_its_turn_completed() {
    for case in ["terminated", "gone", "still_running", "thread_unloaded"] {
        let terminate = |id: u64, answer: Value| {
            exchange(
                id,
                "thread/backgroundTerminals/terminate",
                json!({ "threadId": THREAD, "processId": "4242" }),
                answer,
            )
        };
        let terminated = |terminated: bool| json!({ "result": { "terminated": terminated } });
        let mut entries = turn_with([command("inProgress")]);
        entries.extend(list(4, &["4242"]));
        match case {
            "terminated" => entries.extend(terminate(5, terminated(true))),
            "gone" => {
                entries.extend(terminate(5, terminated(false)));
                entries.extend(list(6, &[]));
            }
            "still_running" => {
                for id in [5, 7] {
                    entries.extend(terminate(id, terminated(false)));
                    entries.extend(list(id + 1, &["4242"]));
                }
                entries.extend(terminate(9, terminated(true)));
            }
            _ => {
                let message = format!("thread not found: {THREAD}");
                entries.extend(terminate(
                    5,
                    json!({ "error": { "code": -32600, "message": message } }),
                ));
            }
        }
        entries.push(late(command("completed")));
        let (complete, gate) = held("late");
        let harness = Setup::new("codex-bg-stop", entries)
            .gate(gate)
            .start()
            .await;
        harness.run_turn("bg-stop-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        harness
            .until_sent("thread/backgroundTerminals/list", 1)
            .await;
        assert!(harness.session.has_pending_background_work());
        let mut unrelated = harness.provider_thread.clone();
        unrelated["id"] = json!("unrelated-provider-thread");
        assert!(
            !harness
                .session
                .has_pending_background_work_for_thread(&unrelated)
        );
        let mut stop = harness.stop_of(TURN);
        stop.request_runtime_restart = Some(true);
        if case == "still_running" {
            let failed = harness.session.interrupt_turn(stop.clone()).await;
            assert!(failed.is_err());
            assert!(harness.session.has_pending_background_work());
            stop.provider_turn_id = "later-completed-turn".to_owned();
        }
        harness.session.interrupt_turn(stop).await.unwrap();
        assert_eq!(
            item_statuses(&harness.events(), COMMAND),
            ["running", "interrupted"],
            "{case}"
        );
        assert!(!harness.session.has_pending_background_work());
        complete.send_replace(true);
        assert_eq!(harness.terminal_statuses(), ["completed"]);
        assert_eq!(harness.wakes(), Vec::<String>::new());
    }
}

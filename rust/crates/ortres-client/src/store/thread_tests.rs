//! The cases of `orchestrationV2Projection.test.ts` and `threadHistoryMerge.test.ts`.

use super::row::Row;
use super::thread_events::{Applied, apply};
use super::thread_history::{HistoryPage, Work, encode_cursor, merge_page};
use super::thread_projection::{ThreadProjection, VisibleRow};
use super::thread_state::{EventResult, HistoryReach, ThreadState};
use super::thread_window::{LIVE_WINDOW_ROWS, Window, trim};
use serde_json::{Value, json};
use std::sync::Arc;

const THREAD: &str = "thread-reducer";
const RUN: &str = "run-reducer";
const NOW: &str = "2026-06-20T00:00:00.000Z";

fn with(mut value: Value, fields: Value) -> Value {
    let Value::Object(fields) = fields else {
        panic!("fields must be an object");
    };
    value.as_object_mut().unwrap().extend(fields);
    value
}

fn run(fields: Value) -> Value {
    with(
        json!({"id": RUN, "threadId": THREAD, "ordinal": 1, "userMessageId": "message-reducer",
            "rootNodeId": null, "status": "completed", "startedAt": NOW, "completedAt": NOW}),
        fields,
    )
}

fn command(id: &str, output: &str, ordinal: i64) -> Value {
    json!({"id": id, "threadId": THREAD, "runId": RUN, "nodeId": null, "ordinal": ordinal,
        "status": "completed", "type": "command_execution", "output": output})
}

fn row_of(item: &Value, visibility: &str, source_thread: &str) -> Value {
    json!({"position": 0, "visibility": visibility, "sourceThreadId": source_thread,
        "sourceItemId": item["id"], "item": item})
}

fn projection(fields: Value) -> ThreadProjection {
    let mut value =
        json!({"thread": {"id": THREAD, "activeProviderThreadId": null}, "updatedAt": "before"});
    for key in [
        "runs",
        "attempts",
        "nodes",
        "subagents",
        "providerSessions",
        "providerThreads",
        "providerTurns",
        "runtimeRequests",
        "messages",
        "plans",
        "turnItems",
        "checkpointScopes",
        "checkpoints",
        "contextHandoffs",
        "contextTransfers",
        "visibleTurnItems",
    ] {
        value[key] = json!([]);
    }
    ThreadProjection::from_snapshot(&mut json!({"projection": with(value, fields)})).unwrap()
}

/// Every item is a local row of the timeline.
fn window_of(runs: Value, items: &[Value]) -> ThreadProjection {
    let rows: Vec<Value> = items
        .iter()
        .map(|item| row_of(item, "local", THREAD))
        .collect();
    projection(json!({"runs": runs, "turnItems": items, "visibleTurnItems": rows}))
}

fn event(kind: &str, payload: Value) -> Value {
    json!({"id": "event", "type": kind, "threadId": THREAD, "occurredAt": NOW, "payload": payload})
}

fn item_event(payload: Value) -> Value {
    event("turn-item.updated", payload)
}

/// The next projection; the same one when nothing changed.
fn step_in(projection: &ThreadProjection, mut event: Value, window: Window) -> ThreadProjection {
    match apply(projection, &mut event, window) {
        Applied::Changed(next) => next,
        Applied::Unchanged => projection.clone(),
        Applied::NeedsSnapshot => panic!("needs a snapshot"),
    }
}

fn step(projection: &ThreadProjection, event: Value) -> ThreadProjection {
    step_in(projection, event, Window::default())
}

fn shown(projection: &ThreadProjection) -> Vec<&str> {
    projection
        .visible_turn_items
        .iter()
        .map(|row| &*row.source_item_id)
        .collect()
}

fn ids(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(Row::id).collect()
}

fn partial(latest: i64) -> Window {
    Window {
        partial: true,
        latest_local_turn_ordinal: Some(latest),
    }
}

#[test]
fn applies_a_compact_pr_sync_without_replacing_other_links() {
    let link = |number: i64| json!({"host": "github.com", "repository": "a/b", "number": number, "source": "manual"});
    let held = projection(
        json!({"thread": {"id": THREAD, "title": "T", "pullRequests": [link(1), link(2)]}}),
    );
    let updated = with(link(2), json!({"source": "agent"}));
    let next = step(
        &held,
        event("thread.pull-request-link-updated", updated.clone()),
    );
    assert_eq!(
        next.thread.value(),
        &json!({"id": THREAD, "title": "T", "pullRequests": [link(1), updated]})
    );
    let mut unknown = event("thread.pull-request-link-updated", link(3));
    assert!(matches!(
        apply(&held, &mut unknown, Window::default()),
        Applied::NeedsSnapshot
    ));
}

#[test]
fn keeps_live_token_usage_when_the_terminal_turn_omits_it() {
    let held = projection(
        json!({"providerTurns": [{"id": "pt", "status": "running", "tokenUsage": {"usedTokens": 5}}]}),
    );
    let next = step(
        &held,
        event(
            "provider-turn.updated",
            json!({"id": "pt", "status": "completed"}),
        ),
    );
    assert_eq!(next.provider_turns[0].str("status"), Some("completed"));
    assert_eq!(
        next.provider_turns[0].get("tokenUsage"),
        Some(&json!({"usedTokens": 5}))
    );
}

#[test]
fn applies_thread_lifecycle_payloads() {
    let next = step(
        &projection(json!({})),
        event("thread.archived", json!({"id": THREAD, "archivedAt": NOW})),
    );
    assert_eq!(next.thread.str("archivedAt"), Some(NOW));
    assert_eq!(&*next.updated_at, NOW);
    let read = step(
        &projection(json!({})),
        event(
            "thread.visit-recorded",
            json!({"lastVisitedAt": NOW, "opens": 3}),
        ),
    );
    assert_eq!(read.thread.get("opens"), Some(&json!(3)));
    assert_eq!(&*read.updated_at, "before");
}

#[test]
fn run_updates_keep_the_list_when_membership_does_not_change() {
    let held = window_of(json!([run(json!({}))]), &[command("item-stable", "x", 1)]);
    let next = step(
        &held,
        event("run.updated", run(json!({"status": "completed"}))),
    );
    assert!(Arc::ptr_eq(
        &next.visible_turn_items,
        &held.visible_turn_items
    ));
}

#[test]
fn a_run_update_keeps_the_output_it_leaves_out() {
    let held = projection(json!({"runs": [run(json!({"output": "done"}))]}));
    let next = step(&held, event("run.updated", run(json!({}))));
    assert_eq!(next.runs[0].str("output"), Some("done"));
}

#[test]
fn replaces_only_the_updated_item_and_keeps_its_deferred_work() {
    let deferred = json!({"cursor": "remaining-work", "itemCount": 100, "lastOrdinal": 101});
    let first = with(
        command("item-first", "first", 1),
        json!({"deferredWork": deferred}),
    );
    let held = window_of(
        json!([run(json!({}))]),
        &[first, command("item-second", "second", 1)],
    );
    let next = step(&held, item_event(command("item-first", "streamed", 1)));
    assert_eq!(
        next.visible_turn_items[0].item.value(),
        &with(
            command("item-first", "streamed", 1),
            json!({"deferredWork": deferred})
        )
    );
    assert!(next.visible_turn_items[1].is(&held.visible_turn_items[1]));
    assert_eq!(held.visible_turn_items[0].item.str("output"), Some("first"));
}

#[test]
fn inserts_live_items_by_ordinal() {
    let held = window_of(
        json!([run(json!({}))]),
        &[command("item-queued-future", "queued", 300)],
    );
    let next = step(&held, item_event(command("item-active", "done", 201)));
    assert_eq!(shown(&next), ["item-active", "item-queued-future"]);
}

#[test]
fn moves_an_updated_item_to_its_new_ordinal() {
    let inherited = with(
        command("item-inherited", "parent", 0),
        json!({"threadId": "parent"}),
    );
    let items = [
        command("item-a", "a", 1),
        command("item-b", "b", 2),
        command("item-c", "c", 2),
    ];
    let mut rows = vec![row_of(&inherited, "inherited", "parent")];
    rows.extend(items.iter().map(|item| row_of(item, "local", THREAD)));
    let held =
        projection(json!({"runs": [run(json!({}))], "turnItems": items, "visibleTurnItems": rows}));
    let next = step(&held, item_event(command("item-a", "moved", 2)));
    // Equal ordinals order by id.
    assert_eq!(
        shown(&next),
        ["item-inherited", "item-a", "item-b", "item-c"]
    );
    assert_eq!(ids(&next.turn_items), ["item-a", "item-b", "item-c"]);
    let last = step(&next, item_event(command("item-a", "later", 3)));
    assert_eq!(
        shown(&last),
        ["item-inherited", "item-b", "item-c", "item-a"]
    );
    assert_eq!(last.turn_items[0].str("output"), Some("later"));
}

fn run_item(id: &str, run: &str, ordinal: i64) -> Value {
    with(command(id, id, ordinal), json!({"runId": run}))
}

#[test]
fn shows_a_queued_run_that_starts_after_a_newer_steer() {
    let queued = |status: &str| run(json!({"id": "run-queued", "ordinal": 2, "status": status}));
    let steer = run(json!({"id": "run-steer", "ordinal": 3}));
    let mut held = window_of(
        json!([run(json!({})), queued("queued"), steer]),
        &[
            run_item("steer-user", "run-steer", 3_000_001),
            run_item("steer-reply", "run-steer", 3_000_002),
        ],
    );
    for next in [
        item_event(run_item("queued-user", "run-queued", 2_000_001)),
        event("run.updated", queued("running")),
        item_event(run_item("queued-reply", "run-queued", 2_000_002)),
        event("run.updated", queued("completed")),
    ] {
        held = step_in(&held, next, partial(3_000_002));
    }
    assert_eq!(
        shown(&held),
        ["queued-user", "queued-reply", "steer-user", "steer-reply"]
    );
    assert!(ids(&held.turn_items).contains(&"queued-reply"));
}

#[test]
fn keeps_a_running_runs_item_when_the_window_starts_after_its_earlier_ones() {
    let running = run(json!({"id": "run-queued", "ordinal": 2, "status": "running"}));
    let held = window_of(
        json!([
            run(json!({})),
            running,
            run(json!({"id": "run-steer", "ordinal": 3}))
        ]),
        &[run_item("steer-user", "run-steer", 3_000_001)],
    );
    let next = step_in(
        &held,
        item_event(run_item("reply", "run-queued", 2_000_003)),
        partial(3_000_002),
    );
    assert_eq!(shown(&next), ["reply", "steer-user"]);
}

#[test]
fn an_item_below_the_watermark_shows_only_when_its_run_is_loaded() {
    let held = window_of(
        json!([
            run(json!({})),
            run(json!({"id": "run-steer", "ordinal": 3}))
        ]),
        &[
            run_item("first", "run-steer", 3_000_001),
            run_item("later", "run-steer", 3_000_003),
        ],
    );
    let kept = step_in(
        &held,
        item_event(run_item("late", "run-steer", 3_000_002)),
        partial(3_000_003),
    );
    assert_eq!(shown(&kept), ["first", "late", "later"]);
    let mut dropped = item_event(run_item("late", RUN, 3_000_002));
    assert!(matches!(
        apply(&held, &mut dropped, partial(3_000_003)),
        Applied::Unchanged
    ));
}

#[test]
fn hides_a_steer_that_fell_back_to_the_queue_until_its_run_starts() {
    let queued_run = |status: &str| {
        event(
            "run.updated",
            run(json!({"id": "requeued", "ordinal": 2, "status": status, "startedAt": null})),
        )
    };
    let steer = with(
        command("steer", "", 101),
        json!({"type": "user_message", "messageId": "m", "inputIntent": "steer"}),
    );
    let queued_item = |status: &str| {
        item_event(with(
            steer.clone(),
            json!({"runId": "requeued", "inputIntent": "queued_turn", "status": status}),
        ))
    };
    let all = |held: &ThreadProjection, events: Vec<Value>, window: Window| {
        events
            .into_iter()
            .fold(held.clone(), |held, event| step_in(&held, event, window))
    };
    let none = Window::default();
    let accepted = all(
        &projection(json!({})),
        vec![
            event("run.updated", run(json!({"status": "running"}))),
            item_event(steer.clone()),
            item_event(command("reply", "reply", 102)),
        ],
        none,
    );
    assert_eq!(shown(&accepted), ["steer", "reply"]);
    let requeued = all(
        &accepted,
        vec![queued_run("queued"), queued_item("pending")],
        none,
    );
    assert_eq!(shown(&requeued), ["reply"]);
    // Servers publish the start's user item and run update in either order.
    let item_first = vec![queued_item("completed"), queued_run("starting")];
    let run_first = vec![queued_run("starting"), queued_item("completed")];
    assert_eq!(shown(&all(&requeued, item_first, none)), ["steer", "reply"]);
    assert_eq!(shown(&all(&requeued, run_first, none)), ["steer", "reply"]);
    assert_eq!(
        shown(&all(&requeued, vec![queued_run("cancelled")], none)),
        ["reply"]
    );

    // A bounded snapshot taken while queued omits the hidden item.
    let mut bounded = requeued;
    super::row::remove(&mut bounded.turn_items, "steer");
    let retained = all(&bounded, vec![queued_item("failed")], partial(102));
    assert_eq!(shown(&retained), ["reply"]);
    assert_eq!(
        shown(&all(&retained, vec![queued_run("failed")], partial(102))),
        ["steer", "reply"]
    );
    // Leaving the queue never invents an item the client did not receive.
    assert_eq!(
        shown(&all(&bounded, vec![queued_run("failed")], partial(102))),
        ["reply"]
    );
}

#[test]
fn a_rollback_removes_local_rows_and_keeps_inherited_ones() {
    let (inherited, local) = (command("inherited", "", 1), command("local", "", 1));
    let held = projection(json!({"runs": [run(json!({}))], "turnItems": [local],
        "visibleTurnItems": [row_of(&inherited, "inherited", "source"), row_of(&local, "local", THREAD)]}));
    let next = step(
        &held,
        event("run.updated", run(json!({"status": "rolled_back"}))),
    );
    assert_eq!(shown(&next), ["inherited"]);
    assert!(next.visible_turn_items[0].is(&held.visible_turn_items[0]));
}

fn full_window() -> ThreadProjection {
    let count = LIVE_WINDOW_ROWS as i64;
    let items: Vec<Value> = (0..count)
        .map(|i| command(&format!("live-{i}"), "", i + 1))
        .collect();
    let mut held = window_of(
        json!([
            run(json!({})),
            run(json!({"id": "run-newer", "ordinal": 2}))
        ]),
        &items,
    );
    held.messages = Arc::new(
        (0..count)
            .map(|i| Row::from(json!({"id": format!("message-{i}"), "runId": RUN, "text": "x"})))
            .collect(),
    );
    held
}

#[test]
fn drops_what_falls_off_the_live_window() {
    let held = full_window();
    let newest = command("newest", "", 1_001);
    for window in [partial(1_000), Window::default()] {
        let mut next = step_in(&held, item_event(newest.clone()), window);
        assert!(trim(&mut next, window.partial, &[]));
        assert_eq!(next.visible_turn_items.len(), LIVE_WINDOW_ROWS);
        assert_eq!(shown(&next)[0], "live-1");
        assert_eq!(shown(&next).last(), Some(&"newest"));
        assert!(!ids(&next.turn_items).contains(&"live-0"));
        assert!(ids(&next.turn_items).contains(&"newest"));
        assert!(!ids(&next.messages).contains(&"message-0"));
    }
}

fn said(turn: i64, who: &str, fields: Value) -> Value {
    let kind = if who == "u" {
        "user_message"
    } else {
        "assistant_message"
    };
    let ordinal = turn * 10 + i64::from(who != "u");
    with(
        json!({"id": format!("{who}{turn}"), "threadId": THREAD, "runId": format!("r{turn}"),
            "nodeId": null, "ordinal": ordinal, "status": "completed", "type": kind,
            "inputIntent": "turn_start", "text": "x"}),
        fields,
    )
}

fn turns(range: std::ops::Range<i64>) -> Vec<Value> {
    range
        .flat_map(|turn| [said(turn, "u", json!({})), said(turn, "a", json!({}))])
        .collect()
}

/// A snapshot as the server sends it; `has_more` is `None` for a server without paging.
fn snapshot(items: &[Value], runs: Value, has_more: Option<bool>) -> Value {
    let mut projection = json!({"thread": {"id": THREAD}, "updatedAt": "before", "runs": runs,
        "turnItems": items,
        "visibleTurnItems": items
            .iter()
            .map(|item| row_of(item, "local", THREAD))
            .collect::<Vec<_>>()});
    for key in [
        "attempts",
        "nodes",
        "subagents",
        "providerSessions",
        "providerThreads",
        "providerTurns",
        "runtimeRequests",
        "messages",
        "plans",
        "checkpointScopes",
        "checkpoints",
        "contextHandoffs",
        "contextTransfers",
    ] {
        projection[key] = json!([]);
    }
    let mut snapshot = json!({"snapshotSequence": 7, "projection": projection});
    if let Some(has_more) = has_more {
        snapshot["hasMoreHistory"] = has_more.into();
        snapshot["historyCursor"] = if has_more {
            json!("older")
        } else {
            Value::Null
        };
    }
    snapshot
}

fn runs(turns: std::ops::Range<i64>, unfinished: Option<i64>) -> Value {
    turns
        .map(|turn| {
            let status = if unfinished == Some(turn) {
                "running"
            } else {
                "completed"
            };
            run(json!({"id": format!("r{turn}"), "ordinal": turn, "status": status}))
        })
        .collect()
}

fn installed(snapshot: Value) -> ThreadState {
    let mut state = ThreadState::default();
    state.install(snapshot, false).unwrap();
    state
}

fn hear(state: &mut ThreadState, sequence: i64, item: Value) {
    let mut event = item_event(item);
    assert!(matches!(
        state.apply_event(sequence, &mut event, false),
        EventResult::Applied
    ));
}

fn held_rows(state: &ThreadState) -> Vec<&str> {
    shown(state.projection.as_ref().unwrap())
}

/// Twelve turns, complete as it was opened.
fn twelve_turns(unfinished: Option<i64>, has_more: Option<bool>) -> ThreadState {
    installed(snapshot(&turns(1..13), runs(1..14, unfinished), has_more))
}

#[test]
fn a_chat_opened_complete_keeps_its_latest_ten_turns() {
    let mut state = twelve_turns(None, Some(false));
    let steer = said(
        13,
        "u",
        json!({"id": "steer", "inputIntent": "steer", "ordinal": 122}),
    );
    hear(&mut state, 8, steer);
    // A steer joins the running turn, so it does not count.
    assert_eq!(held_rows(&state)[0], "u3");
    hear(&mut state, 9, said(13, "u", json!({})));
    assert_eq!(held_rows(&state)[0], "u4");
    assert_eq!(state.projection.as_ref().unwrap().turn_items.len(), 20);
    assert!(state.history.has_more);
    let oldest = &state.projection.as_ref().unwrap().visible_turn_items[0];
    assert_eq!(state.history.cursor, Some(encode_cursor(9, oldest)));
}

#[test]
fn a_server_without_paging_drops_nothing() {
    let mut state = twelve_turns(None, None);
    hear(&mut state, 8, said(13, "u", json!({})));
    assert_eq!(held_rows(&state).len(), 25);
    assert!(!state.history.has_more && state.history.cursor.is_none());
    assert!(!state.trim_history(8));
}

#[test]
fn a_reader_holds_every_row() {
    let mut state = twelve_turns(None, Some(false));
    state.history.held = vec![HistoryReach::All];
    hear(&mut state, 8, said(13, "u", json!({})));
    assert_eq!(held_rows(&state).len(), 25);
    state.history.held.clear();
    assert!(state.trim_history(8));
    assert_eq!(held_rows(&state)[0], "u4");
    assert!(!state.trim_history(8), "nothing is left to drop");
}

#[test]
fn a_reader_of_one_item_keeps_from_its_turn_on() {
    let mut state = installed(snapshot(&turns(1..31), runs(1..31, None), Some(false)));
    let from = |item: &str| HistoryReach::From(item.into());
    state.history.held = vec![from("a25")];
    assert!(state.trim_history(7));
    assert_eq!(held_rows(&state)[0], "u21");

    let mut state = installed(snapshot(&turns(1..31), runs(1..31, None), Some(false)));
    state.history.held = vec![from("a25"), from("a12")];
    assert!(state.trim_history(7));
    assert_eq!(held_rows(&state)[0], "u12");
    state.history.held = vec![from("a25")];
    assert!(state.trim_history(7));
    assert_eq!(held_rows(&state)[0], "u21");
}

#[test]
fn a_running_turn_stays_whole() {
    let mut state = twelve_turns(Some(2), Some(false));
    hear(&mut state, 8, said(13, "u", json!({})));
    assert_eq!(held_rows(&state)[0], "u2");
}

#[test]
fn a_waiting_question_keeps_its_row() {
    let mut items = turns(1..13);
    items.insert(
        4,
        said(
            2,
            "a",
            json!({"id": "ask", "type": "user_input_request", "requestId": "q"}),
        ),
    );
    let mut value = snapshot(&items, runs(1..13, None), Some(false));
    value["projection"]["runtimeRequests"] = json!([{"id": "q", "status": "pending"}]);
    let mut state = installed(value);
    assert!(state.trim_history(7));
    assert_eq!(held_rows(&state)[0], "ask");
}

#[test]
fn drops_the_plans_and_handoffs_no_snapshot_would_send() {
    let mut items = turns(1..13);
    items[23]["type"] = "proposed_plan".into();
    items[23]["planId"] = "shown".into();
    let mut value = snapshot(&items, runs(1..13, None), Some(false));
    let plan = |id: &str, run: &str, status: &str| json!({"id": id, "runId": run, "status": status, "kind": "proposed_plan"});
    value["projection"]["plans"] = json!([
        plan("old", "r1", "completed"),
        plan("open", "r1", "active"),
        plan("shown", "r12", "completed"),
    ]);
    value["projection"]["contextHandoffs"] = json!([
        {"id": "old", "status": "consumed"},
        {"id": "due", "status": "ready"},
    ]);
    let mut state = installed(value);
    assert!(state.trim_history(7));
    let projection = state.projection.as_ref().unwrap();
    assert_eq!(ids(&projection.plans), ["open", "shown"]);
    assert_eq!(ids(&projection.context_handoffs), ["due"]);
}

#[test]
fn older_pages_come_back_after_the_reader_let_go() {
    let mut state = installed(snapshot(&turns(3..13), runs(1..13, None), Some(true)));
    let older = |from: i64, to: i64| {
        let items: Vec<Value> = turns(from..to)
            .iter()
            .map(|item| row_of(item, "local", THREAD))
            .collect();
        HistoryPage::decode(json!({"items": items, "nextCursor": null, "hasMoreHistory": false}))
            .unwrap()
    };
    state.history.held = vec![HistoryReach::All];
    state.merge_page(&older(1, 3), None, true, false);
    let all: Vec<String> = held_rows(&state).into_iter().map(str::to_owned).collect();
    assert_eq!(all.len(), 24);
    state.history.held.clear();
    assert!(state.trim_history(7));
    assert_eq!(held_rows(&state)[0], "u3");
    assert!(state.history.has_more);
    // The server answers that cursor with the rows before the oldest one held.
    state.history.held = vec![HistoryReach::All];
    state.merge_page(&older(1, 3), None, true, false);
    assert_eq!(held_rows(&state), all);
    assert!(!state.history.has_more);
}

#[test]
fn rechecks_visibility_when_an_item_changes_runs() {
    let first = command("first", "", 1);
    let held = window_of(
        json!([
            run(json!({})),
            run(json!({"id": "rolled-back", "status": "rolled_back"}))
        ]),
        &[first.clone(), command("second", "", 2)],
    );
    let hidden = step(
        &held,
        item_event(with(first.clone(), json!({"runId": "rolled-back"}))),
    );
    assert_eq!(shown(&hidden), ["second"]);
    assert_eq!(
        shown(&step(&hidden, item_event(first))),
        ["first", "second"]
    );
}

#[test]
fn restores_deduped_bodies_from_held_records() {
    let reply = with(
        command("reply", "", 400),
        json!({"type": "assistant_message", "messageId": "m", "text": "the full reply"}),
    );
    let agent = json!({"id": "agent", "prompt": "the brief", "result": null, "status": "running"});
    let held = projection(json!({"runs": [run(json!({}))], "subagents": [agent],
        "messages": [{"id": "m", "runId": RUN, "text": "the full reply"}]}));
    let blank = with(reply.clone(), json!({"text": "", "textOmitted": true}));
    for window in [Window::default(), partial(300)] {
        let next = step_in(&held, item_event(blank.clone()), window);
        assert_eq!(next.turn_items[0].value(), &reply);
        assert_eq!(next.visible_turn_items[0].item.value(), &reply);
    }
    let update = with(
        agent.clone(),
        json!({"prompt": "", "promptOmitted": true, "progress": "step 2"}),
    );
    let next = step(&held, event("subagent.updated", update));
    assert_eq!(
        next.subagents[0].value(),
        &with(agent, json!({"progress": "step 2"}))
    );
}

#[test]
fn a_bounded_snapshot_restores_ids_items_and_bodies() {
    let mut snapshot = json!({
        "ids": [THREAD, "m", "reply", RUN], "turnItemsOmitLocalVisible": true,
        "projection": {"thread": {"id": 0}, "updatedAt": NOW, "messages": [{"id": 1, "text": "hello"}],
            "visibleTurnItems": [{"position": 0, "visibility": "local", "sourceThreadId": 0, "sourceItemId": 2,
                "item": {"id": 2, "threadId": 0, "runId": 3, "ordinal": 1, "type": "assistant_message", "messageId": 1, "text": "", "textOmitted": true}}]},
    });
    let empty = projection(json!({}));
    assert!(ThreadProjection::from_snapshot(&mut snapshot.clone()).is_none());
    for key in [
        "runs",
        "attempts",
        "nodes",
        "subagents",
        "providerSessions",
        "providerThreads",
        "providerTurns",
        "runtimeRequests",
        "plans",
        "turnItems",
        "checkpointScopes",
        "checkpoints",
        "contextHandoffs",
        "contextTransfers",
    ] {
        snapshot["projection"][key] = json!([]);
    }
    let read = ThreadProjection::from_snapshot(&mut snapshot).unwrap();
    assert_eq!(read.turn_items[0].str("text"), Some("hello"));
    assert!(read.turn_items[0].is(&read.visible_turn_items[0].item));
    assert_eq!(read.turn_items[0].str("runId"), Some(RUN));
    assert!(empty.turn_items.is_empty());
}

#[test]
fn follows_the_active_provider_thread() {
    let update = |fields: Value| {
        event(
            "provider-thread.updated",
            with(
                json!({"id": "next", "appThreadId": THREAD, "status": "active",
            "firstRunOrdinal": 1, "nativeThreadRef": null, "providerSessionId": null}),
                fields,
            ),
        )
    };
    let empty = projection(json!({}));
    let active =
        |next: &ThreadProjection| next.thread.str("activeProviderThreadId").map(str::to_owned);
    let first = step(&empty, update(json!({"id": "previous"})));
    assert_eq!(active(&first).as_deref(), Some("previous"));
    assert_eq!(
        active(&step(&first, update(json!({})))).as_deref(),
        Some("next")
    );
    let queued = step(
        &empty,
        update(json!({"status": "not_loaded", "firstRunOrdinal": null})),
    );
    assert_eq!(active(&queued), None);
    let foreign = step(&empty, update(json!({"appThreadId": "other"})));
    assert_eq!(active(&foreign), None);
    assert_eq!(ids(&foreign.provider_threads), ["next"]);
}

#[test]
fn ignores_unknown_events_and_other_threads() {
    let held = projection(json!({}));
    assert!(matches!(
        apply(
            &held,
            &mut event("future.event", json!({})),
            Window::default()
        ),
        Applied::Unchanged
    ));
    let mut other = with(
        item_event(command("x", "", 1)),
        json!({"threadId": "other"}),
    );
    assert!(matches!(
        apply(&held, &mut other, Window::default()),
        Applied::Unchanged
    ));
}

// threadHistoryMerge.test.ts

fn item(index: i64) -> Value {
    with(
        command(&format!("item-{index}"), "out", index + 1),
        json!({"runId": null, "title": format!("Command {index}")}),
    )
}

fn row(index: i64) -> Value {
    row_of(&item(index), "local", THREAD)
}

fn timeline(indexes: &[i64]) -> ThreadProjection {
    window_of(
        json!([]),
        &indexes.iter().map(|index| item(*index)).collect::<Vec<_>>(),
    )
}

fn merged(held: &ThreadProjection, rows: Vec<Value>, work: Option<Work>) -> ThreadProjection {
    let page = json!({"items": rows, "nextCursor": null, "hasMoreHistory": false});
    let mut next = held.clone();
    merge_page(&mut next, &HistoryPage::decode(page).unwrap(), work);
    next
}

#[test]
fn a_page_fills_in_around_partial_messages_and_keeps_live_edits() {
    let partial = merged(&timeline(&[4]), vec![row(1), row(3)], None);
    let newer = with(item(1), json!({"title": "newer live title"}));
    let live = step(&partial, item_event(newer.clone()));
    let complete = merged(&live, vec![row(0), row(1), row(2), row(3)], None);
    assert_eq!(
        shown(&complete),
        ["item-0", "item-1", "item-2", "item-3", "item-4"]
    );
    assert_eq!(
        complete.visible_turn_items[1].item.str("title"),
        Some("newer live title")
    );
    assert_eq!(complete.turn_items.len(), 5);

    let anchor = with(
        newer,
        json!({"deferredWork": {"cursor": "work", "itemCount": 4, "lastOrdinal": 5}}),
    );
    let mut deferred = live;
    super::row::upsert(&mut deferred.turn_items, Row::from(anchor.clone()));
    Arc::make_mut(&mut deferred.visible_turn_items)[0] = VisibleRow::local(Row::from(anchor));
    let work = |next_cursor| {
        Some(Work {
            anchor_id: "item-1",
            next_cursor,
        })
    };
    let loaded = merged(&deferred, vec![row(1), row(2), row(3)], work(None));
    assert_eq!(shown(&loaded), ["item-1", "item-2", "item-3", "item-4"]);
    assert_eq!(
        loaded.visible_turn_items[0].item.str("title"),
        Some("newer live title")
    );
    assert_eq!(loaded.visible_turn_items[0].item.get("deferredWork"), None);
    assert!(
        loaded
            .turn_items
            .iter()
            .all(|item| item.get("deferredWork").is_none())
    );
    let half = merged(&deferred, vec![row(2)], work(Some("more")));
    assert_eq!(
        half.visible_turn_items[0].item.get("deferredWork"),
        Some(&json!({"cursor": "more", "itemCount": 4, "lastOrdinal": 5}))
    );

    let mut hidden = partial;
    Arc::make_mut(&mut hidden.visible_turn_items).remove(0);
    let complete = merged(&hidden, vec![row(0), row(1), row(2), row(3)], None);
    assert_eq!(shown(&complete), ["item-0", "item-2", "item-3", "item-4"]);
}

#[test]
fn a_page_prepends_and_dedupes_by_source() {
    let next = merged(&timeline(&[2, 3]), vec![row(0), row(1), row(2)], None);
    assert_eq!(shown(&next), ["item-0", "item-1", "item-2", "item-3"]);
    assert_eq!(
        ids(&next.turn_items),
        ["item-2", "item-3", "item-0", "item-1"]
    );
    // Rows that arrived after the page was fetched stay last.
    assert_eq!(
        shown(&merged(&timeline(&[5, 6]), vec![row(3), row(4)], None)),
        ["item-3", "item-4", "item-5", "item-6"]
    );
    let live = step(
        &next,
        item_event(with(item(3), json!({"output": "streamed"}))),
    );
    assert_eq!(shown(&live), ["item-0", "item-1", "item-2", "item-3"]);
    assert_eq!(
        live.visible_turn_items[3].item.str("output"),
        Some("streamed")
    );
}

#[test]
fn a_page_adds_older_subagents_and_keeps_newer_ones() {
    let held = projection(json!({"subagents": [{"id": "live", "model": "new"}]}));
    let page = json!({"items": [], "nextCursor": null, "hasMoreHistory": false,
        "subagents": [{"id": "old", "model": "x"}, {"id": "live", "model": "stale"}]});
    let mut next = held.clone();
    merge_page(&mut next, &HistoryPage::decode(page).unwrap(), None);
    assert_eq!(ids(&next.subagents), ["old", "live"]);
    assert_eq!(next.subagents[1].str("model"), Some("new"));
    assert!(Arc::ptr_eq(
        &merged(&held, vec![], None).subagents,
        &held.subagents
    ));
}

#[test]
fn inherited_rows_do_not_mix_with_local_ones_of_the_same_id() {
    let inherited = |index: i64| row_of(&item(index), "inherited", "fork-source");
    let mut preview = inherited(1);
    preview["item"]["title"] = json!("newer inherited title");
    let held = projection(json!({"turnItems": [item(1)], "visibleTurnItems": [preview, row(1)]}));
    let next = merged(&held, vec![inherited(0), inherited(1)], None);
    let sources: Vec<(&str, &str)> = next
        .visible_turn_items
        .iter()
        .map(|row| (&*row.source_thread_id, &*row.source_item_id))
        .collect();
    assert_eq!(
        sources,
        [
            ("fork-source", "item-0"),
            ("fork-source", "item-1"),
            (THREAD, "item-1")
        ]
    );
    assert_eq!(
        next.visible_turn_items[1].item.str("title"),
        Some("newer inherited title")
    );
    assert_eq!(ids(&next.turn_items), ["item-1"]);
    let again = merged(&next, vec![inherited(0), inherited(1)], None);
    assert!(Arc::ptr_eq(
        &again.visible_turn_items,
        &next.visible_turn_items
    ));
}

#[test]
fn an_older_answer_stays_before_a_full_page_of_the_later_part() {
    let conversation = merged(&timeline(&[6, 7]), vec![row(0), row(1), row(5)], None);
    let full = merged(&conversation, vec![row(2), row(3), row(4), row(5)], None);
    let expected: Vec<String> = (0..8).map(|index| format!("item-{index}")).collect();
    assert_eq!(shown(&full), expected);
}

#[test]
fn a_page_does_not_bring_back_a_hidden_item() {
    let held = projection(json!({"turnItems": [with(item(1), json!({"output": "newer"}))]}));
    let next = merged(&held, vec![row(1)], None);
    assert!(next.visible_turn_items.is_empty());
    assert!(Arc::ptr_eq(&next.turn_items, &held.turn_items));
}

#[test]
fn a_retained_question_card_returns_with_its_page_unless_rolled_back() {
    let card = with(
        item(1),
        json!({"id": "question", "type": "user_input_request", "runId": "q", "status": "running", "requestId": "r"}),
    );
    for (status, expected) in [
        ("completed", vec!["item-0", "item-1", "question", "item-5"]),
        ("rolled_back", vec!["item-0", "item-5"]),
    ] {
        let held = projection(json!({"runs": [run(json!({"id": "q", "status": status}))],
            "turnItems": [card, item(5)], "visibleTurnItems": [row(5)]}));
        let ran = row_of(&with(item(1), json!({"runId": "q"})), "local", THREAD);
        let next = merged(
            &held,
            vec![row(0), ran, row_of(&card, "local", THREAD)],
            None,
        );
        assert_eq!(shown(&next), expected);
        assert!(ids(&next.turn_items).contains(&"question"));
    }
}

#[test]
fn an_interrupt_result_stays_visible_when_its_request_was_retained() {
    let part = |id: &str, kind: &str, index: i64| {
        with(
            item(index),
            json!({"id": id, "type": kind, "runId": "i", "nodeId": "n"}),
        )
    };
    let request = part("request", "run_interrupt_request", 0);
    let result = part("result", "run_interrupt_result", 1);
    let attempt =
        |status: &str| json!({"id": "attempt", "runId": "i", "rootNodeId": "n", "status": status});
    let cold = |status: &str| {
        projection(
            json!({"runs": [run(json!({"id": "i", "status": status}))], "attempts": [attempt("running")],
            "turnItems": [request, item(5)], "visibleTurnItems": [row(5)]}),
        )
    };
    let request_row = || vec![row_of(&request, "local", THREAD)];
    assert_eq!(
        shown(&merged(&cold("running"), request_row(), None)),
        ["request", "item-5"]
    );
    assert_eq!(
        shown(&merged(&cold("rolled_back"), request_row(), None)),
        ["item-5"]
    );
    let next = merged(
        &cold("running"),
        vec![row_of(&result, "local", THREAD)],
        None,
    );
    assert_eq!(shown(&next), ["result", "item-5"]);
    let superseded = step(&next, event("run-attempt.updated", attempt("superseded")));
    assert_eq!(shown(&superseded), ["result", "item-5"]);
}

#[test]
fn encodes_the_cursor_as_the_server_does() {
    let oldest = VisibleRow::local(Row::from(json!({"id": "i", "threadId": "t"})));
    // base64url of {"v":1,"seq":7,"st":"t","si":"i","p":0}
    assert_eq!(
        encode_cursor(7, &oldest),
        "eyJ2IjoxLCJzZXEiOjcsInN0IjoidCIsInNpIjoiaSIsInAiOjB9"
    );
}

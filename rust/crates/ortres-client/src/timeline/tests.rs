use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::store::{RowVisibility, Rows, VisibleRow};

fn at(second: u32) -> String {
    format!("2026-01-01T00:{:02}:{:02}.000Z", second / 60, second % 60)
}

/// An item of run `r`; `more` adds to it or replaces.
fn item(id: &str, kind: &str, second: u32, more: Value) -> VisibleRow {
    let mut item = json!({
        "id": id, "type": kind, "runId": "r", "nodeId": null, "status": "completed",
        "startedAt": at(second), "updatedAt": at(second), "completedAt": at(second),
    });
    for (key, value) in more.as_object().unwrap() {
        item[key] = value.clone();
    }
    VisibleRow {
        visibility: RowVisibility::Local,
        source_thread_id: "t".into(),
        source_item_id: id.into(),
        item: Row::from(item),
    }
}

fn user(id: &str, second: u32) -> VisibleRow {
    item(
        id,
        "user_message",
        second,
        json!({"inputIntent": "turn_start"}),
    )
}

fn steer(id: &str, second: u32) -> VisibleRow {
    item(id, "user_message", second, json!({"inputIntent": "steer"}))
}

fn answer(id: &str, second: u32) -> VisibleRow {
    item(id, "assistant_message", second, json!({"streaming": false}))
}

fn command(id: &str, second: u32) -> VisibleRow {
    item(id, "command_execution", second, json!({}))
}

fn failed(id: &str, second: u32) -> VisibleRow {
    item(id, "command_execution", second, json!({"status": "failed"}))
}

struct Thread {
    items: Vec<VisibleRow>,
    parts: Value,
    visibility: ToolCallVisibility,
    expanded: HashSet<String>,
}

fn thread(items: Vec<VisibleRow>) -> Thread {
    Thread {
        items,
        parts: json!({}),
        visibility: ToolCallVisibility::ShowAll,
        expanded: HashSet::new(),
    }
}

impl Thread {
    fn with(mut self, parts: Value) -> Self {
        self.parts = parts;
        self
    }

    fn seen(mut self, visibility: ToolCallVisibility) -> Self {
        self.visibility = visibility;
        self
    }

    fn open(mut self, key: &str) -> Self {
        self.expanded.insert(key.to_owned());
        self
    }

    fn projection(&self) -> ThreadProjection {
        let rows = |key: &str| -> Rows {
            let rows = self.parts.get(key).and_then(Value::as_array).cloned();
            Arc::new(
                rows.unwrap_or_default()
                    .into_iter()
                    .map(Row::from)
                    .collect(),
            )
        };
        let thread = self.parts.get("thread").cloned();
        ThreadProjection {
            thread: Row::from(thread.unwrap_or_else(|| json!({"id": "t"}))),
            runs: rows("runs"),
            attempts: rows("attempts"),
            nodes: rows("nodes"),
            subagents: Rows::default(),
            provider_sessions: Rows::default(),
            provider_threads: Rows::default(),
            provider_turns: rows("turns"),
            runtime_requests: rows("requests"),
            messages: Rows::default(),
            plans: Rows::default(),
            turn_items: Rows::default(),
            checkpoint_scopes: Rows::default(),
            checkpoints: Rows::default(),
            context_handoffs: Rows::default(),
            context_transfers: Rows::default(),
            visible_turn_items: Arc::new(self.items.clone()),
            updated_at: "".into(),
        }
    }

    fn states(&self) -> Vec<EntryState> {
        let entries: Vec<_> = self.items.iter().map(Entry::read).collect();
        entry_states(
            &entries,
            &self.projection(),
            self.visibility,
            &self.expanded,
        )
    }

    /// What shows, in order; a header as its label.
    fn shown(&self) -> Vec<String> {
        let mut shown = Vec::new();
        for (row, state) in self.items.iter().zip(self.states()) {
            for fold in [&state.turn_fold, &state.attempt_fold]
                .into_iter()
                .flatten()
            {
                shown.push(format!("{:?} {}", fold.label, fold.key));
            }
            if !state.hidden {
                shown.push(row.source_item_id.to_string());
            }
        }
        shown
    }
}

fn run(status: &str) -> Value {
    let ended = !matches!(status, "running" | "waiting");
    json!({"id": "r", "status": status, "ordinal": 1, "startedAt": at(0),
        "completedAt": ended.then(|| at(30))})
}

#[test]
fn folds_a_settled_turn_behind_how_long_it_worked() {
    let items = vec![
        user("u", 0),
        answer("thought", 5),
        command("work", 8),
        item("fork", "fork", 10, json!({})),
        answer("final", 22),
    ];
    assert_eq!(
        thread(items.clone()).shown(),
        ["u", "Worked(Some(22000)) r", "fork", "final"]
    );
    let open = thread(items.clone()).open("r");
    assert_eq!(
        open.shown(),
        [
            "u",
            "Worked(Some(22000)) r",
            "thought",
            "work",
            "fork",
            "final"
        ]
    );
    // The run knows its own times.
    assert_eq!(
        thread(items)
            .with(json!({"runs": [run("completed")]}))
            .shown()[1],
        "Worked(Some(30000)) r"
    );
}

#[test]
fn an_answer_alone_does_not_fold() {
    assert_eq!(
        thread(vec![user("u", 0), answer("a", 5)]).shown(),
        ["u", "a"]
    );
}

#[test]
fn a_running_failed_or_stopped_turn_stays_open() {
    let items = || vec![user("u", 0), command("work", 8), answer("a", 9)];
    let open = ["u", "work", "a"];
    for status in ["running", "waiting", "failed"] {
        assert_eq!(
            thread(items()).with(json!({"runs": [run(status)]})).shown(),
            open,
            "{status}"
        );
    }
    let mut stopped = items();
    stopped.push(item("ask", "run_interrupt_request", 10, json!({})));
    stopped.push(item("stop", "run_interrupt_result", 11, json!({})));
    assert_eq!(thread(stopped).shown(), ["u", "work", "a", "stop"]);
    let mut broken = items();
    broken.push(item(
        "e",
        "error",
        10,
        json!({"status": "failed", "parentItemId": null}),
    ));
    assert_eq!(thread(broken).shown(), ["u", "work", "a", "e"]);
    let mut streaming = items();
    streaming.push(item(
        "s",
        "assistant_message",
        10,
        json!({"streaming": true}),
    ));
    assert_eq!(thread(streaming).shown().len(), 4);
    // Without the stop's own rows, the latest run says it.
    assert_eq!(
        thread(items())
            .with(json!({"runs": [run("interrupted")]}))
            .shown(),
        ["u", "Stopped(Some(30000)) r", "a"]
    );
}

#[test]
fn an_earlier_turn_stays_folded_while_the_next_one_runs() {
    let mut items = vec![user("u", 0), command("work", 8), answer("a", 9)];
    for mut row in [user("u2", 40), command("work2", 41)] {
        let mut value = row.item.value().clone();
        value["runId"] = json!("r2");
        row.item = Row::from(value);
        items.push(row);
    }
    let mut next = run("running");
    next["id"] = json!("r2");
    next["ordinal"] = json!(2);
    let states = thread(items).with(json!({"runs": [run("completed"), next]}));
    assert_eq!(
        states.shown(),
        ["u", "Worked(Some(9000)) r", "a", "u2", "work2"]
    );
    let timed: Vec<_> = states.states().iter().map(|state| state.has_time).collect();
    assert_eq!(timed, [true, false, true, true, false]);
}

#[test]
fn work_after_a_message_sent_meanwhile_folds_below_it() {
    let items = vec![
        user("u", 0),
        command("one", 5),
        steer("s", 10),
        steer("s2", 12),
        command("two", 20),
        answer("a", 32),
    ];
    assert_eq!(
        thread(items.clone()).shown(),
        [
            "u",
            "Worked(Some(32000)) r",
            "s",
            "s2",
            "Continued(Some(20000)) r:steer:s2",
            "a"
        ]
    );
    assert_eq!(
        thread(items).open("r:steer:s2").shown(),
        [
            "u",
            "Worked(Some(32000)) r",
            "s",
            "s2",
            "Continued(Some(20000)) r:steer:s2",
            "two",
            "a"
        ]
    );
}

#[test]
fn turns_without_a_run_fold_by_their_prompt() {
    let bare = |mut row: VisibleRow| {
        let mut value = row.item.value().clone();
        value["runId"] = Value::Null;
        row.item = Row::from(value);
        row
    };
    let items: Vec<_> = [
        user("u", 0),
        command("w", 1),
        answer("a", 2),
        user("u2", 10),
        command("w2", 12),
        answer("a2", 15),
    ]
    .into_iter()
    .map(bare)
    .collect();
    assert_eq!(
        thread(items.clone()).shown(),
        [
            "u",
            "Worked(Some(2000)) runless:u",
            "a",
            "u2",
            "Worked(Some(5000)) runless:u2",
            "a2"
        ]
    );
    // A subagent of the provider works without a run.
    let native = json!({
        "thread": {"id": "t", "creationSource": "provider",
            "lineage": {"relationshipToParent": "subagent"}},
        "nodes": [{"id": "n", "kind": "root_turn", "status": "running", "startedAt": at(10)}],
    });
    assert_eq!(
        thread(items).with(native).shown(),
        ["u", "Worked(Some(2000)) runless:u", "a", "u2", "w2", "a2"]
    );
}

#[test]
fn keeps_what_the_reader_still_needs_out_of_a_fold() {
    let items = vec![
        user("u", 0),
        item("compacted", "compaction", 1, json!({})),
        command("work", 2),
        item(
            "question",
            "user_input_request",
            3,
            json!({"questionAnswer": {"requestId": "q"}}),
        ),
        item(
            "told",
            "user_message",
            4,
            json!({"messageId": "async-answer:q"}),
        ),
        item("notice", "system_notice", 5, json!({})),
        item("again", "compaction", 6, json!({})),
        item("live", "subagent", 7, json!({"status": "running"})),
        item("with it", "subagent", 7, json!({})),
        item(
            "early",
            "assistant_message",
            8,
            json!({"phase": "final_answer"}),
        ),
        item(
            "page",
            "dynamic_tool",
            9,
            json!({
            "toolName": "mcp__t3-code__html_render", "output": {"htmlRender": {"id": "x"}}}),
        ),
        item(
            "said",
            "dynamic_tool",
            9,
            json!({
            "toolName": "mcp__t3-code__send_to_user", "output": {"sentMessage": "Hi"}}),
        ),
        item(
            "approve",
            "approval_request",
            9,
            json!({"requestId": "p", "status": "waiting"}),
        ),
        answer("a", 10),
        failed("broken", 11),
        command("late", 12),
    ];
    let shown = thread(items.clone()).with(json!({
        "runs": [run("completed")], "requests": [{"id": "p", "status": "pending"}]}));
    // An answer already told by its question starts no response, so the turn has one fold.
    assert_eq!(
        shown.shown(),
        [
            "u",
            "Worked(Some(30000)) r",
            "question",
            "notice",
            "again",
            "live",
            "with it",
            "early",
            "page",
            "said",
            "approve",
            "a",
            "broken",
        ]
    );
    let said = Entry::read(&items[11]);
    assert_eq!(said.sent_message().map(|text| &**text), Some("Hi"));
}

#[test]
fn a_replaced_attempt_folds_on_its_own() {
    let of = |mut row: VisibleRow, node: &str| {
        let mut value = row.item.value().clone();
        value["nodeId"] = json!(node);
        row.item = Row::from(value);
        row
    };
    let items = vec![
        user("u", 0),
        of(command("old", 1), "child"),
        of(
            item(
                "said",
                "assistant_message",
                2,
                json!({"phase": "commentary"}),
            ),
            "root",
        ),
        steer("s", 3),
        of(command("new", 4), "root2"),
    ];
    let parts = json!({
        "runs": [run("running")],
        "attempts": [
            {"id": "a1", "runId": "r", "rootNodeId": "root", "status": "superseded",
                "completedAt": at(3)},
            {"id": "a2", "runId": "r", "rootNodeId": "root2", "status": "running"},
        ],
        "nodes": [{"id": "child", "rootNodeId": "root", "parentNodeId": "root"}],
    });
    let closed = thread(items.clone()).with(parts.clone());
    assert_eq!(closed.shown(), ["u", "Superseded attempt:a1", "s", "new"]);
    let open = thread(items.clone()).with(parts.clone()).open("attempt:a1");
    assert_eq!(
        open.shown(),
        ["u", "Superseded attempt:a1", "old", "said", "s", "new"]
    );
    // A reply finished before the message arrived was an answer: nothing folds.
    let mut answered = items;
    answered[2] = of(answer("said", 2), "root");
    let answered = thread(answered).with(parts);
    assert_eq!(answered.shown(), ["u", "old", "said", "s", "new"]);
}

#[test]
fn hides_tool_calls_as_the_setting_says() {
    use ToolCallVisibility::{HideAll, HideSuccessful, Zen};
    let turn = || {
        vec![
            user("u", 0),
            answer("step", 5),
            command("passed", 8),
            failed("failed", 9),
            answer("final", 20),
        ]
    };
    let seen = |items, visibility| thread(items).seen(visibility).open("r").shown();
    let fold = "Worked(Some(20000)) r";
    assert_eq!(
        seen(turn(), HideSuccessful),
        ["u", fold, "step", "failed", "final"]
    );
    assert_eq!(seen(turn(), HideAll), ["u", fold, "step", "final"]);
    assert_eq!(
        seen(vec![user("u", 0), failed("f", 9), answer("a", 20)], HideAll),
        ["u", "a"]
    );
    assert_eq!(seen(turn(), Zen), ["u", "final"]);
    assert_eq!(
        seen(
            vec![
                user("u", 0),
                steer("s", 4),
                answer("a", 7),
                answer("final", 20)
            ],
            Zen
        ),
        ["u", "s", "a", "final"]
    );
    assert_eq!(
        seen(
            vec![
                user("u", 0),
                steer("s", 4),
                answer("step", 5),
                command("p", 8),
                answer("final", 20)
            ],
            Zen
        ),
        ["u", "s", "final"]
    );
    let running = json!({"runs": [run("running")]});
    assert_eq!(
        thread(vec![user("u", 0), answer("step", 5)])
            .with(running)
            .seen(Zen)
            .shown(),
        ["u"]
    );
    let mut ended = run("running");
    ended["activeAttemptId"] = json!("x");
    let ended = json!({"runs": [ended],
        "turns": [{"id": "pt", "runAttemptId": "x", "ordinal": 1, "status": "completed"}]});
    assert_eq!(thread(turn()).with(ended).seen(Zen).shown(), ["u", "final"]);
}

#[test]
fn output_that_describes_a_failure_counts_as_one() {
    let ran = |more: Value| {
        let items = vec![item("c", "command_execution", 1, more)];
        thread(items)
            .seen(ToolCallVisibility::HideSuccessful)
            .shown()
            .len()
    };
    assert_eq!(ran(json!({"output": "bash: x: command not found"})), 1);
    assert_eq!(
        ran(json!({"output": "bash: x: command not found", "exitCode": 0})),
        0
    );
    assert_eq!(ran(json!({"exitCode": 2})), 1);
    assert_eq!(ran(json!({"outputIndicatesFailure": true})), 1);
    assert_eq!(ran(json!({"output": "fine"})), 0);
    assert_eq!(ran(json!({"status": "running"})), 1);
}

#[test]
fn names_the_left_out_work_a_fold_holds() {
    let items = vec![
        user("u", 0),
        item(
            "more",
            "command_execution",
            1,
            json!({"deferredWork": {"itemCount": 3}}),
        ),
        answer("a", 9),
    ];
    let states = thread(items).states();
    let fold = states[1].turn_fold.as_ref().unwrap();
    assert_eq!(fold.deferred, ["more".into()]);
}

fn live(thread: Thread, has_activity: bool) -> Option<LiveRow> {
    let projection = thread.projection();
    let entries: Vec<Entry> = thread.items.iter().map(Entry::read).collect();
    live_row(&entries, &projection, has_activity)
}

fn running(items: Vec<VisibleRow>) -> Thread {
    thread(items).with(json!({"runs": [{"id": "r", "ordinal": 1, "status": "running"}]}))
}

fn subagent(id: &str, second: u32, status: &str) -> VisibleRow {
    item(id, "subagent", second, json!({"status": status}))
}

#[test]
fn a_turn_thinks_before_its_first_step_and_between_steps() {
    assert_eq!(
        live(running(vec![user("u", 1)]), false),
        Some(LiveRow::Thinking)
    );
    assert_eq!(live(running(vec![]), false), Some(LiveRow::Thinking));
    assert_eq!(
        live(running(vec![user("u", 1), answer("a", 2)]), false),
        Some(LiveRow::Thinking)
    );
}

#[test]
fn no_live_row_while_something_else_shows_what_happens() {
    assert_eq!(live(running(vec![command("c", 1)]), true), None);
    let streaming = item("a", "assistant_message", 2, json!({"streaming": true}));
    assert_eq!(live(running(vec![user("u", 1), streaming]), false), None);
    let done = thread(vec![user("u", 1)]).with(
        json!({"runs": [{"id": "r", "ordinal": 1, "status": "completed",
            "completedAt": at(3)}]}),
    );
    assert_eq!(live(done, false), None);
    let asking = thread(vec![user("u", 1)]).with(json!({
        "runs": [{"id": "r", "ordinal": 1, "status": "waiting"}],
        "requests": [{"id": "q", "status": "pending", "kind": "command"}],
    }));
    assert_eq!(live(asking, false), None);
    let compaction = item("k", "compaction", 2, json!({"status": "running"}));
    assert_eq!(live(running(vec![user("u", 1), compaction]), false), None);
    let bare = item(
        "u",
        "user_message",
        1,
        json!({"inputIntent": "turn_start", "text": " /compact"}),
    );
    assert_eq!(live(running(vec![bare]), false), None);
}

#[test]
fn counts_the_running_subagents_the_run_parked_on() {
    let items = vec![
        user("u", 1),
        subagent("s0", 2, "running"),
        command("c", 3),
        subagent("s1", 4, "running"),
        subagent("s2", 5, "completed"),
        subagent("s3", 6, "waiting"),
        answer("a", 7),
    ];
    assert_eq!(
        live(running(items), false),
        Some(LiveRow::WaitingOnSubagents(2))
    );
    let worked_on = vec![subagent("s1", 1, "running"), command("c", 2)];
    assert_eq!(live(running(worked_on), false), Some(LiveRow::Thinking));
}

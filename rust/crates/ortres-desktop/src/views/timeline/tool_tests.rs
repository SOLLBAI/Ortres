//! Steps of work, their groups and subagents, with real clicks.

use std::sync::Arc;

use eframe::egui::pos2;
use ortres_client::store::{Row, ThreadState, VisibleRow};
use serde_json::{Value, json};

use super::body::lock;
use super::tests::{Window, has, state_of, visible, window};
use super::tool_detail::{Fetched, Notes, output};
use crate::i18n::I18n;

fn step(id: &str, more: Value) -> VisibleRow {
    let mut item = json!({"status": "completed", "updatedAt": "1"});
    for (key, value) in more.as_object().unwrap() {
        item[key] = value.clone();
    }
    visible(id, item)
}

fn command(id: &str, status: &str) -> VisibleRow {
    let input = format!("cargo {id}");
    let item = json!({"type": "command_execution", "input": input, "status": status});
    step(id, item)
}

fn in_run(id: &str, mut more: Value) -> VisibleRow {
    more["runId"] = "r".into();
    step(id, more)
}

/// A thread whose run works.
fn working(rows: Vec<VisibleRow>) -> ThreadState {
    let mut state = state_of(rows);
    let run = json!({"id": "r", "status": "running", "ordinal": 1});
    state.projection.as_mut().unwrap().runs = Arc::new(vec![Row::from(run)]);
    state
}

fn click(
    window: &mut Window,
    state: &ThreadState,
    text: &str,
) -> Vec<(String, eframe::egui::Rect)> {
    window.settle(state);
    window.click(state, text);
    let asked = std::mem::take(&mut window.asked);
    let shown = window.settle(state);
    window.asked = asked;
    shown
}

#[test]
fn steps_fold_into_one_line_and_open_one_by_one() {
    let mut window = window();
    let state = state_of(vec![
        command("a", "completed"),
        step(
            "b",
            json!({"type": "command_execution", "input": "ls", "output": "found.txt", "exitCode": 3}),
        ),
        step(
            "c",
            json!({"type": "file_change", "fileName": "C:\\repo\\x.rs"}),
        ),
        step("d", json!({"type": "assistant_message", "text": "done"})),
    ]);
    let shown = window.settle(&state);
    assert!(has(&shown, "Ran 2 commands and changed 1 file"));
    assert!(!has(&shown, "cargo a"));
    let shown = click(&mut window, &state, "Ran 2 commands");
    assert!(has(&shown, "cargo a") && has(&shown, "repo/x.rs"));
    assert!(!has(&shown, "found.txt"));
    let shown = click(&mut window, &state, "ls");
    assert!(has(&shown, "found.txt") && has(&shown, "exit 3"));
    let shown = click(&mut window, &state, "Ran 2 commands");
    assert!(!has(&shown, "found.txt") && has(&shown, "done"));
}

#[test]
fn an_opened_step_loads_what_the_server_left_out() {
    let mut window = window();
    let omitted = json!({"type": "command_execution", "input": "ls", "outputOmitted": true});
    let state = state_of(vec![step("a", omitted)]);
    window.settle(&state);
    assert!(window.asked.details.is_empty());
    let shown = click(&mut window, &state, "ls");
    assert!(has(&shown, "Loading output…"));
    window.frame(&state, Vec::new());
    let fetch = window.asked.details[0].clone();
    assert_eq!((&*fetch.item, &*fetch.revision), ("a", "1"));

    let details = window.body.details();
    let item = Row::from(json!({"type": "command_execution", "output": "found.txt\n"}));
    let blocks = output(&item, &Notes::of_loaded(&I18n::default()));
    lock(&details).insert(fetch.clone(), Fetched::Loaded(blocks.into()));
    let shown = window.settle(&state);
    assert!(has(&shown, "found.txt") && !has(&shown, "Loading"));
    assert!(window.asked.details.is_empty());

    lock(&details).insert(fetch, Fetched::Failed("It broke".into()));
    assert!(has(&window.settle(&state), "It broke"));
    click(&mut window, &state, "ls");
    assert!(
        lock(&details).is_empty(),
        "closing it lets go of the output"
    );
}

#[test]
fn long_output_draws_only_the_lines_in_view() {
    let mut window = window();
    let long: String = (0..50_000).map(|line| format!("line{line}\n")).collect();
    let item = json!({"type": "command_execution", "input": "ls", "output": long});
    let state = state_of(vec![step("a", item)]);
    let shown = click(&mut window, &state, "ls");
    let lines = shown.iter().filter(|(text, _)| text.starts_with("line"));
    let lines = lines.count();
    assert!((5..60).contains(&lines), "{lines}");
}

#[test]
fn a_running_turn_shows_what_it_does_now() {
    let mut window = window();
    let mut rows: Vec<_> = (0..7)
        .map(|index| {
            let input = format!("cargo s{index}");
            let item = json!({"type": "command_execution", "input": input});
            in_run(&format!("s{index}"), item)
        })
        .collect();
    let now = json!({"type": "command_execution", "input": "cargo now", "status": "running"});
    rows.push(in_run("now", now));
    let state = working(rows.clone());
    let shown = window.settle(&state);
    assert!(has(&shown, "3 earlier steps") && has(&shown, "Running cargo"));
    assert!(!has(&shown, "cargo s0") && !has(&shown, "cargo s6"));
    let shown = click(&mut window, &state, "Running cargo");
    assert!(has(&shown, "cargo s6") && !has(&shown, "cargo s2"));
    let shown = click(&mut window, &state, "3 earlier steps");
    assert!(has(&shown, "cargo s2"));

    // The answer ends it, and a command that never finished leaves the count.
    let answer = in_run("z", json!({"type": "assistant_message", "text": "done"}));
    rows.push(answer);
    let shown = click(&mut window, &state_of(rows), "Worked");
    assert!(has(&shown, "Ran 7 commands") && !has(&shown, "earlier steps"));
}

#[test]
fn a_question_and_an_approval_that_waits_stay_out_of_groups() {
    let mut window = window();
    let approval = json!({"type": "approval_request", "requestId": "q", "prompt": "rm x"});
    let mut state = state_of(vec![
        command("a", "completed"),
        step("b", approval),
        command("c", "completed"),
    ]);
    assert!(!has(&window.settle(&state), "rm x"));
    let request = json!({"id": "q", "status": "pending"});
    state.projection.as_mut().unwrap().runtime_requests = Arc::new(vec![Row::from(request)]);
    let shown = window.settle(&state);
    assert!(has(&shown, "cargo a") && has(&shown, "rm x") && has(&shown, "cargo c"));
}

#[test]
fn subagents_of_one_turn_fold_and_open_their_threads() {
    let mut window = window();
    let agent = |id: &str| {
        step(
            id,
            json!({"type": "subagent", "subagentId": id, "title": format!("Agent {id}"),
                "status": "running", "childThreadId": format!("thread-{id}"), "result": null}),
        )
    };
    let mut state = state_of(vec![agent("a"), agent("b")]);
    let live = json!({"id": "a", "status": "completed", "result": "All `good`"});
    state.projection.as_mut().unwrap().subagents = Arc::new(vec![Row::from(live)]);
    let shown = window.settle(&state);
    assert!(has(&shown, "2 subagents") && has(&shown, "1 working · 1 done"));
    let shown = click(&mut window, &state, "2 subagents");
    assert!(has(&shown, "All good") && has(&shown, "Running"));
    click(&mut window, &state, "Agent b");
    assert_eq!(window.asked.thread.as_deref(), Some("thread-b"));

    let one = state_of(vec![agent("a")]);
    let shown = window.settle(&one);
    assert!(has(&shown, "Agent a") && !has(&shown, "subagents"));
}

#[test]
fn a_created_thread_opens() {
    let mut window = window();
    let made = json!({"type": "thread_created", "title": "Fix it", "targetThreadId": "new"});
    let state = state_of(vec![step("a", made)]);
    let shown = window.settle(&state);
    assert!(has(&shown, "Created thread") && has(&shown, "Fix it"));
    click(&mut window, &state, "Open chat");
    assert_eq!(window.asked.thread.as_deref(), Some("new"));
}

#[test]
fn an_open_step_does_not_keep_the_window_busy() {
    let mut window = window();
    let state = state_of(vec![command("a", "completed")]);
    click(&mut window, &state, "cargo a");
    for _ in 0..30 {
        window.frame(&state, Vec::new());
    }
    assert!(window.is_idle());
}

#[test]
fn a_running_turn_shows_its_last_thought_above_what_it_does() {
    let mut window = window();
    let thought = |id: &str, text: &str| in_run(id, json!({"type": "reasoning", "text": text}));
    let run = |id: &str, more: Value| {
        let mut item = json!({"type": "command_execution", "input": format!("cargo {id}")});
        for (key, value) in more.as_object().unwrap() {
            item[key] = value.clone();
        }
        in_run(id, item)
    };
    let mut rows = vec![
        thought("t", "**Check the build**\n\nIt may fail."),
        run("a", json!({"status": "running"})),
    ];
    let shown = window.settle(&working(rows.clone()));
    assert!(has(&shown, "Check the build") && has(&shown, "Running cargo"));
    assert!(!has(&shown, "It may fail"));
    let shown = click(&mut window, &working(rows.clone()), "Check the build");
    assert!(has(&shown, "cargo a"), "the thought opens the steps too");
    click(&mut window, &working(rows.clone()), "Running cargo");

    rows.push(thought("u", "Now what? Look."));
    rows[1] = run("a", json!({}));
    let shown = window.settle(&working(rows.clone()));
    assert!(has(&shown, "Now what?") && has(&shown, "Thinking"));
    assert!(!has(&shown, "Check the build"));

    // A failure that the agent has yet to answer shows as thinking.
    rows.push(run("b", json!({"exitCode": 1})));
    let shown = window.settle(&working(rows.clone()));
    assert!(has(&shown, "Thinking") && !has(&shown, "Now what?") && !has(&shown, "cargo"));
    let shown = click(&mut window, &state_of(rows), "Worked");
    assert!(has(&shown, "Ran 2 commands") && !has(&shown, "Thinking"));
}

#[test]
fn a_turn_that_waits_for_an_approval_shows_what_it_did_last() {
    let mut window = window();
    let item = json!({"type": "command_execution", "input": "cargo a"});
    let mut state = working(vec![in_run("a", item)]);
    assert!(has(&window.settle(&state), "Running cargo"));
    let request = json!({"id": "q", "status": "pending", "kind": "command"});
    state.projection.as_mut().unwrap().runtime_requests = Arc::new(vec![Row::from(request)]);
    assert!(has(&window.settle(&state), "Ran cargo"));
}

#[test]
fn commands_that_run_on_both_sides_of_a_message_both_show() {
    let mut window = window();
    let run = |id: &str, input: &str| {
        let item = json!({"type": "command_execution", "input": input, "status": "running"});
        in_run(id, item)
    };
    let said = in_run("m", json!({"type": "assistant_message", "text": "Another"}));
    let state = working(vec![run("a", "cargo test"), said, run("b", "git status")]);
    let shown = window.settle(&state);
    assert!(has(&shown, "Running cargo") && has(&shown, "Running git"));
}

#[test]
fn thoughts_alone_open_as_their_text() {
    let mut window = window();
    let thought = |id: &str, text: &str| step(id, json!({"type": "reasoning", "text": text}));
    let state = state_of(vec![thought("a", "One **idea**"), thought("b", "Another")]);
    assert!(!has(&window.settle(&state), "idea"));
    let shown = click(&mut window, &state, "Thought (×2)");
    let times = |text: &str| {
        shown
            .iter()
            .filter(|(shown, _)| shown.contains(text))
            .count()
    };
    assert_eq!((times("idea"), times("Another")), (1, 1), "{shown:?}");
}

#[test]
fn a_thread_that_was_read_shows_its_title() {
    let mut window = window();
    let read = json!({"type": "dynamic_tool", "toolName": "mcp__t3-code__t3_thread_read",
        "input": {"threadId": "other"}});
    let state = state_of(vec![step("a", read)]);
    assert!(!has(&window.settle(&state), "Fix it"));
    let thread = |title: &str, archived: Value| {
        let row = json!({"id": "other", "title": title, "archivedAt": archived, "deletedAt": null});
        Some(Arc::new(vec![Row::from(row)]))
    };
    window.threads = thread("Fix it", Value::Null);
    assert!(has(&window.settle(&state), "Read thread “Fix it”"));
    window.threads = thread("Fixed", Value::Null);
    assert!(has(&window.settle(&state), "Read thread “Fixed”"));
    window.threads = thread("Fixed", "2026-01-01T00:00:00Z".into());
    assert!(!has(&window.settle(&state), "Fixed"));
}

#[test]
fn a_working_turn_ends_with_what_it_does_while_no_step_shows_it() {
    let mut window = window();
    let prompt = in_run(
        "u",
        json!({"type": "user_message", "inputIntent": "turn_start", "text": "go"}),
    );
    let shown = window.settle(&working(vec![prompt.clone()]));
    assert!(has(&shown, "Thinking"));

    let now = json!({"type": "command_execution", "input": "cargo a", "status": "running"});
    let shown = window.settle(&working(vec![prompt.clone(), in_run("a", now)]));
    assert!(has(&shown, "Running cargo") && !has(&shown, "Thinking"));

    let agent = |id: &str| {
        in_run(
            id,
            json!({"type": "subagent", "subagentId": id, "title": format!("Agent {id}"),
                "status": "running", "childThreadId": format!("thread-{id}"), "result": null}),
        )
    };
    let rows = vec![prompt.clone(), agent("a")];
    let shown = window.settle(&working(rows.clone()));
    assert!(has(&shown, "Waiting on a subagent") && !has(&shown, "Thinking"));
    let shown = window.settle(&working(vec![prompt, agent("a"), agent("b")]));
    assert!(has(&shown, "Waiting on 2 subagents"));

    // The turn ends, and the row goes.
    let shown = window.settle(&state_of(rows));
    assert!(!has(&shown, "Waiting on a subagent"));
}

#[test]
fn the_title_of_a_read_thread_leads_to_it() {
    let mut window = window();
    let read = json!({"type": "dynamic_tool", "toolName": "mcp__t3-code__t3_thread_read",
        "input": {"threadId": "other"}});
    let state = state_of(vec![step("a", read)]);
    let row = json!({"id": "other", "title": "Fix it", "archivedAt": null, "deletedAt": null});
    window.threads = Some(Arc::new(vec![Row::from(row)]));
    let shown = window.settle(&state);
    assert!(
        has(&shown, "Read thread") && has(&shown, "Fix it"),
        "{shown:?}"
    );
    // The sentence is one text, with the title at its end.
    let line = shown.iter().find(|(text, _)| text.contains("Fix it"));
    let line = line.expect("the row").1;
    window.click_at(&state, pos2(line.right() - 12.0, line.center().y));
    assert_eq!(window.asked.thread.as_deref(), Some("other"));
    window.asked.thread = None;
    window.click_at(&state, pos2(line.left() + 12.0, line.center().y));
    assert_eq!(
        window.asked.thread, None,
        "the rest of the line opens the step"
    );
}

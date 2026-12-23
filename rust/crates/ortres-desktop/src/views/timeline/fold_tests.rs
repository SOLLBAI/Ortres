//! Folded turns, hidden tool calls, message times and file links, with real clicks.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{Event, Key};
use ortres_client::store::{Row, ThreadState, VisibleRow};
use ortres_client::timeline::ToolCallVisibility;
use serde_json::{Value, json};

use super::tests::{Window, has, message, place, state_of, visible, window};

fn item(id: &str, run: &str, second: u32, more: Value) -> VisibleRow {
    let at = format!(
        "2026-01-01T09:{:02}:{:02}.000Z",
        second / 60 % 60,
        second % 60
    );
    let mut item = json!({"runId": run, "status": "completed", "startedAt": at, "updatedAt": at});
    for (key, value) in more.as_object().unwrap() {
        item[key] = value.clone();
    }
    visible(id, item)
}

/// A prompt, `steps` commands and an answer.
fn turn(index: u32, steps: u32) -> Vec<VisibleRow> {
    let run = format!("r{index}");
    let start = index * 40;
    let mut rows = vec![item(
        &format!("u{index}"),
        &run,
        start,
        json!({
        "type": "user_message", "inputIntent": "turn_start", "text": format!("ask{index}")}),
    )];
    rows.extend((0..steps).map(|step| {
        item(
            &format!("c{index}-{step}"),
            &run,
            start + 1,
            json!({
            "type": "command_execution", "input": format!("step{index}-{step};")}),
        )
    }));
    rows.push(item(
        &format!("a{index}"),
        &run,
        start + 22,
        json!({
        "type": "assistant_message", "text": format!("answer{index} {}", "word ".repeat(60))}),
    ));
    rows
}

fn turns(count: u32, steps: u32) -> ThreadState {
    state_of((0..count).flat_map(|index| turn(index, steps)).collect())
}

fn with_run(mut state: ThreadState, id: &str, status: &str) -> ThreadState {
    let ended = (status != "running").then_some("2026-01-01T09:00:22.000Z");
    let run = json!({"id": id, "status": status, "ordinal": 1, "completedAt": ended});
    state.projection.as_mut().unwrap().runs = Arc::new(vec![Row::from(run)]);
    state
}

fn hover(
    window: &mut Window,
    state: &ThreadState,
    text: &str,
) -> Vec<(String, eframe::egui::Rect)> {
    let shown = window.frame(state, Vec::new());
    let at = place(&shown, text).center();
    window.frame(state, vec![Event::PointerMoved(at)]);
    window.frame(state, Vec::new())
}

#[test]
fn a_settled_turn_opens_and_closes_where_the_reader_clicked() {
    let mut window = window();
    let state = turns(6, 5);
    let shown = window.settle(&state);
    assert!(has(&shown, "ask5") && has(&shown, "answer5") && !has(&shown, "step5-0;"));
    // The header of the third turn from the end, with turns above and below it.
    let headers = |shown: &[(String, eframe::egui::Rect)]| -> Vec<f32> {
        let of_header = |(text, _): &&(String, _)| text == "Worked for 22s";
        shown
            .iter()
            .filter(of_header)
            .map(|(_, rect)| rect.top())
            .collect()
    };
    let before = headers(&shown);
    assert!(before.len() >= 3, "{shown:?}");
    window.click(&state, "Worked for 22s");
    window.settle(&state);
    window.click(&state, "Ran 5 commands");
    let open = window.settle(&state);
    assert!((0..5).all(|step| {
        open.iter()
            .any(|(text, _)| text.contains(&format!("-{step};")))
    }));
    assert!(headers(&open).contains(&before[0]), "the header moved");
    window.click(&state, "Worked for 22s");
    let closed = window.settle(&state);
    assert!(!closed.iter().any(|(text, _)| text.contains("step")));
    assert_eq!(headers(&closed)[0], before[0]);
}

#[test]
fn an_open_turn_stays_open_when_the_reader_comes_back() {
    let mut first = window();
    let state = turns(1, 2);
    first.settle(&state);
    first.click(&state, "Worked for 22s");
    first.settle(&state);
    first.click(&state, "Ran 2 commands");
    let left = first.settle(&state);
    assert!(has(&left, "step0-1;"));
    let mut second = window();
    second.body = super::Body::at(first.body.place());
    assert!(has(&second.settle(&state), "step0-1;"));
}

#[test]
fn opening_a_turn_loads_the_work_the_server_left_out() {
    let mut window = window();
    let mut rows = turn(0, 1);
    rows.insert(
        2,
        item(
            "more",
            "r0",
            2,
            json!({"type": "command_execution", "input": "x",
        "deferredWork": {"itemCount": 7}}),
        ),
    );
    let state = state_of(rows);
    window.settle(&state);
    window.click(&state, "Worked for 22s");
    assert_eq!(window.asked.work, ["more".into()]);
}

#[test]
fn a_turn_the_reader_stops_stays_open_until_the_next() {
    let mut window = window();
    let running = with_run(turns(1, 2), "r0", "running");
    assert!(has(&window.settle(&running), "Ran 2 commands"));
    let stopped = with_run(turns(1, 2), "r0", "interrupted");
    let shown = window.settle(&stopped);
    assert!(has(&shown, "You stopped after 22s") && has(&shown, "Ran 2 commands"));
    let next = with_run(turns(2, 2), "r1", "running");
    let shown = window.settle(&next);
    assert!(
        shown
            .iter()
            .filter(|(text, _)| text == "Ran 2 commands")
            .count()
            == 1,
        "{shown:?}"
    );
}

#[test]
fn hides_tool_calls_when_the_setting_changes() {
    let mut window = window();
    let mut rows = turn(0, 2);
    rows.insert(
        3,
        item(
            "bad",
            "r0",
            3,
            json!({"type": "command_execution", "input": "broken;",
        "exitCode": 1}),
        ),
    );
    let state = with_run(state_of(rows), "r0", "running");
    assert!(has(&window.settle(&state), "Ran 3 commands"));
    window.visibility = ToolCallVisibility::HideSuccessful;
    let shown = window.settle(&state);
    assert!(has(&shown, "broken;") && !has(&shown, "Ran 3 commands"));
    window.visibility = ToolCallVisibility::HideAll;
    let shown = window.settle(&state);
    assert!(!has(&shown, "broken;") && has(&shown, "answer0"));
    window.visibility = ToolCallVisibility::ShowAll;
    assert!(has(&window.settle(&state), "Ran 3 commands"));
}

#[test]
fn shows_when_a_message_was_sent_while_the_pointer_is_on_it() {
    let mut window = window();
    let state = turns(2, 1);
    let shown = window.settle(&state);
    assert!(!shown.iter().any(|(text, _)| text.contains("yesterday")));
    let height =
        |window: &Window| -> f32 { window.body.rows.items.iter().map(|row| row.height).sum() };
    let before = height(&window);
    assert!(has(
        &hover(&mut window, &state, "ask1"),
        "yesterday at 09:00"
    ));
    let shown = hover(&mut window, &state, "answer1");
    let times: Vec<_> = shown
        .iter()
        .filter(|(text, _)| text.contains("yesterday"))
        .collect();
    assert_eq!(times.len(), 1);
    assert_eq!(times[0].0, "yesterday at 09:01");
    assert_eq!(height(&window), before, "showing the time moves nothing");
}

#[test]
fn an_answer_shows_its_time_once_its_turn_is_over() {
    let mut window = window();
    let state = with_run(turns(1, 1), "r0", "running");
    window.settle(&state);
    let time = |window: &Window| window.body.rows.items.last().unwrap().time;
    assert_eq!(time(&window), None);
    window.settle(&with_run(turns(1, 1), "r0", "completed"));
    assert!(time(&window).is_some());
}

#[test]
fn what_the_agent_sent_with_a_tool_shows_as_its_words() {
    let mut window = window();
    let state = state_of(vec![item(
        "sent",
        "r0",
        1,
        json!({"type": "dynamic_tool",
        "toolName": "mcp__t3-code__send_to_user",
        "output": {"sentMessage": "Look at **this**"}}),
    )]);
    window.visibility = ToolCallVisibility::HideAll;
    let shown = window.settle(&state);
    assert!(has(&shown, "Look at") && !has(&shown, "send_to_user"));
}

#[test]
fn a_link_to_a_file_names_it_on_the_servers_computer() {
    let mut window = window();
    for (link, path, line) in [
        ("[code](src/main.rs:42)", "C:\\repo\\src\\main.rs", Some(42)),
        ("[code](</D:/other/a b.rs#L7>)", "D:/other/a b.rs", Some(7)),
    ] {
        let state = message(link);
        window.settle(&state);
        window.click(&state, "code");
        let file = window.asked.file.take().expect(link);
        assert_eq!((&*file.path, file.line), (path, line));
        assert!(!has(&window.settle(&state), "Unable to open"));
    }
    let foreign = message("[code](file://attacker.test/s/x.ts)");
    window.settle(&foreign);
    window.click(&foreign, "code");
    assert_eq!(window.asked.file, None);
    assert!(has(
        &window.settle(&foreign),
        "Unable to open link: file://attacker.test"
    ));
}

#[test]
fn five_thousand_rows_in_turns_lay_out_only_what_is_on_screen() {
    let mut window = window();
    let mut rows: Vec<_> = (0..500).flat_map(|index| turn(index, 8)).collect();
    let state = state_of(rows.clone());
    window.frame(&state, Vec::new());
    assert!(
        window.body.list.laid_out <= 70,
        "{}",
        window.body.list.laid_out
    );
    let items = &window.body.rows.items;
    assert_eq!(
        items.len(),
        1_500,
        "a prompt, a header and an answer for each turn"
    );
    window.settle(&state);

    // New text at the end leaves every other row as it was.
    let last = rows.len() - 1;
    rows[last] = item(
        "a499",
        "r499",
        90,
        json!({"type": "assistant_message", "text": "more"}),
    );
    let next = state_of(rows);
    let projection = next.projection.as_ref().unwrap();
    let measured = |window: &Window| {
        window
            .body
            .rows
            .items
            .iter()
            .filter(|row| row.measured)
            .count()
    };
    let before = measured(&window);
    let started = Instant::now();
    let changed = window.body.rows.sync(
        projection,
        ToolCallVisibility::ShowAll,
        Some("C:\\repo"),
        &crate::i18n::I18n::default(),
    );
    println!(
        "5,000 rows in 500 turns: {:?} for one change",
        started.elapsed()
    );
    assert!(changed && measured(&window) >= before - 2);

    window.press(&state, Key::Home);
    assert!(has(&window.frame(&state, Vec::new()), "ask0"));
    window.click(&state, "Worked for 22s");
    window.settle(&state);
    let mut most = 0;
    for _ in 0..50 {
        window.wheel(&state, -300.0);
        most = most.max(window.body.list.laid_out);
    }
    assert!(most <= 70, "{most} rows laid out to scroll");
}

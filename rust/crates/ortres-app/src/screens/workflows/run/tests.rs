use core::prelude::v1::test;

use super::model::{self, FeedRow, Item, Shown, Tone};
use super::*;

fn recorded_feed(picked: Option<&str>) -> model::Feed {
    let recorded = recorded();
    let visible: Vec<&model::Run> = recorded.snapshot.runs.iter().collect();
    let groups = model::group_runs(
        &recorded.snapshot.workflows,
        &visible,
        &recorded.snapshot.questions,
    );
    let node = model::all_nodes(&groups)
        .into_iter()
        .find(|node| node.run.run_id == recorded.selected)
        .cloned()
        .unwrap_or_default();
    let shells = recorded.threads;
    model::feed(
        &node,
        &recorded.detail.steps,
        picked,
        recorded.now,
        &|id: &str| shells.get(id).cloned(),
    )
}

#[test]
fn quick_steps_are_one_row_and_steps_at_once_stand_together() {
    let recorded = recorded();
    let run = &recorded.snapshot.runs[0];
    let rows = model::build_feed(run, &recorded.detail.steps, &[], recorded.now);
    assert!(matches!(&rows[0], FeedRow::Quick { steps, .. } if steps.len() == 2));
    assert!(matches!(&rows[1], FeedRow::Beat(beat) if beat.name == "checks"));
    assert!(matches!(&rows[2], FeedRow::Together(beats) if beats.len() == 2));
}

#[test]
fn a_question_is_answered_under_its_step_beside_what_led_to_it() {
    let feed = recorded_feed(None);
    let asked = feed
        .items
        .iter()
        .position(|item| matches!(item, Item::Question { .. }));
    let above = asked.and_then(|at| feed.items.get(at - 1));
    assert!(matches!(above, Some(Item::Line(line))
        if line.name == "publish" && line.tone == Tone::Input));
    // Beside it is the last agent that finished, not the question again.
    assert_eq!(feed.current.as_deref(), Some("step:build-linux"));
    assert!(matches!(feed.shown, Shown::Beat { .. }));
    assert_eq!(feed.focus, None);
}

#[test]
fn a_picked_step_is_shown_until_it_is_no_longer_there() {
    let picked = recorded_feed(Some("step:checks"));
    assert_eq!(picked.focus.as_deref(), Some("step:checks"));
    assert!(matches!(picked.shown, Shown::Beat { ref beat, .. } if beat.name == "checks"));
    assert_eq!(recorded_feed(Some("step:gone")).focus, None);
}

#[test]
fn model_names_read_as_the_web_app_writes_them() {
    let name = model::format_model_slug_name;
    assert_eq!(name("claude-sonnet-4-6"), "Claude Sonnet 4.6");
    assert_eq!(name("openai/gpt-5-codex"), "openai/GPT-5-Codex");
    assert_eq!(name("gemini-3-pro"), "Gemini 3 Pro");
    assert_eq!(name("my-model"), "my-model");
}

#[test]
fn one_line_drops_markdown_and_stops_at_the_first_sentence() {
    let text = "## Done\n- Built [the package](https://x.test) with `cargo`. It starts.";
    assert_eq!(model::one_line(text), "Built the package with cargo.");
    assert_eq!(model::step_time(400), "0.4s");
    assert_eq!(model::step_time(90_000), "1m 30s");
}

fn thread(id: &str) -> PaneTab {
    PaneTab::Thread {
        thread: id.to_owned(),
        env: None,
    }
}

#[test]
fn a_tab_opens_once_toggles_off_and_leaves_its_neighbour_shown() {
    let one = toggle_pane_tab(&PaneState::default(), thread("a"));
    let two = toggle_pane_tab(&one, thread("b"));
    assert_eq!(two.pane.len(), 2);
    let back = open_pane_tab(&two, thread("a"));
    assert_eq!(active_pane_tab(&back), Some(&thread("a")));
    assert_eq!(back.pane.len(), 2);
    let closed = toggle_pane_tab(&back, thread("a"));
    assert_eq!(active_pane_tab(&closed), Some(&thread("b")));
    assert_eq!(close_pane_tab(&closed, 0), PaneState::default());
}

#[test]
fn the_oldest_tab_makes_room() {
    let full = (0..13).fold(PaneState::default(), |state, at| {
        open_pane_tab(&state, thread(&at.to_string()))
    });
    assert_eq!(full.pane.len(), 12);
    assert_eq!(full.pane.first(), Some(&thread("1")));
    assert_eq!(active_pane_index(&full), Some(11));
}

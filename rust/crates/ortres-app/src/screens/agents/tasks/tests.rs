use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;
use serde_json::{Value, json};

use super::board::{Card, board, split_issue};
use super::proposals::changes;
use super::*;
use crate::screens::agents::workspace::board_edits;
use crate::screens::agents::workspace::document::{by_id, list, text};
use crate::screens::agents::workspace::queue::{Wait, waits};
use crate::screens::agents::{recorded, recorded_workspace};

const TEAM: &str = "team-shop";

fn doc() -> Value {
    recorded_workspace().doc().clone()
}

fn read(doc: &Value) -> Board {
    board(doc, TEAM, None, &|_| None, true)
}

fn titles(board: &Board, stage: Stage) -> Vec<&str> {
    board.columns[stage as usize]
        .iter()
        .map(|card| card.title.as_str())
        .collect()
}

fn card(doc: &Value, id: &str) -> Card {
    read(doc)
        .columns
        .into_iter()
        .flatten()
        .find(|card| card.task_id == id)
        .unwrap()
}

fn task<'a>(doc: &'a Value, id: &str) -> &'a Value {
    by_id(list(doc, "tasks"), id).unwrap()
}

fn add(id: &str, title: &str, urgent: bool) -> Change {
    Change::Add {
        id: id.into(),
        at: "2026-12-30T10:00:00.000Z".into(),
        task: title.into(),
        member: None,
        urgent,
    }
}

#[test]
fn an_issue_number_goes_before_the_title() {
    let split = |title: &str| split_issue(title);
    assert_eq!(split("Fix it"), (None, "Fix it".into()));
    assert_eq!(split("#12: Fix it"), (Some("#12".into()), "Fix it".into()));
    assert_eq!(split("Fix (#7) it"), (Some("#7".into()), "Fix it".into()));
    assert_eq!(split("Fix a#7"), (None, "Fix a#7".into()));
    assert_eq!(split("#5"), (Some("#5".into()), "#5".into()));
}

#[test]
fn cards_stand_where_their_work_does() {
    let doc = doc();
    let board = read(&doc);
    assert_eq!(
        titles(&board, Stage::Todo),
        ["Draw the payment form", "Let people pay with a saved card"]
    );
    assert_eq!(
        titles(&board, Stage::Working),
        ["Add the order total endpoint"]
    );
    assert_eq!(board.columns[Stage::NeedsYou as usize].len(), 2);
    assert_eq!((board.done, board.count), (3, 8));
    let saved = card(&doc, "t8");
    assert_eq!(saved.place, Some(2));
    assert_eq!(saved.issue.as_deref(), Some("#412"));
    assert_eq!(saved.lines[0].0, "Waiting: #2 must finish first");
    let stopped = card(&doc, "t9");
    assert_eq!(stopped.status_word, Some("blocked"));
    assert!(stopped.can_complete && stopped.can_return);
    assert_eq!(stopped.can_remove, Some(8));
}

#[test]
fn a_run_the_user_stopped_needs_the_user() {
    let mut doc = doc();
    doc["groupRequests"] = json!([{
        "id": "r1", "agentId": "leo", "groupId": TEAM, "status": "running",
        "handoffTaskId": "t1", "interrupted": { "status": "interrupted" },
    }]);
    assert_eq!(card(&doc, "t1").status_word, Some("stopped"));
    assert!(titles(&read(&doc), Stage::NeedsYou).contains(&"Add the order total endpoint"));
    // One the manager cancelled asks nothing of the user.
    for item in doc["tasks"].as_array_mut().unwrap() {
        if text(item, "id") == "t1" {
            item["cancelled"] = json!(true);
        }
    }
    assert!(titles(&read(&doc), Stage::Working).contains(&"Add the order total endpoint"));
    assert_eq!(card(&doc, "t1").status_word, Some("stopping"));
}

#[test]
fn the_queue_keeps_its_order_and_takes_each_work_once() {
    let mut doc = doc();
    queue::change(&mut doc, TEAM, &add("n1", "Write the help page", false));
    queue::change(&mut doc, TEAM, &add("n2", "Fix the total", true));
    queue::change(&mut doc, TEAM, &add("n3", "Write the help page", false));
    assert_eq!(
        titles(&read(&doc), Stage::Todo),
        [
            "Fix the total",
            "Draw the payment form",
            "Let people pay with a saved card",
            "Write the help page"
        ]
    );
    assert_eq!(task(&doc, "n1")["card"], 10);
    let reorder = Change::Reorder {
        task: "n1".into(),
        position: 2,
    };
    queue::change(&mut doc, TEAM, &reorder);
    assert_eq!(card(&doc, "n1").place, Some(2));
}

#[test]
fn a_card_sent_to_a_member_waits_for_that_member() {
    let mut doc = doc();
    let send = Change::Send {
        task: "t2".into(),
        member: "leo".into(),
    };
    queue::change(&mut doc, TEAM, &send);
    let queue = &task(&doc, "t2")["queue"];
    assert_eq!(queue["pool"], json!(["leo"]));
    assert_eq!(queue["sentByUser"], true);
    assert!(queue.get("manual").is_none());
    assert_eq!(
        waits(&doc, TEAM).get("t2"),
        Some(&Wait::Busy(vec!["Leo".into()]))
    );
    let nobody = Change::Assign {
        task: "t2".into(),
        member: None,
    };
    queue::change(&mut doc, TEAM, &nobody);
    assert_eq!(card(&doc, "t2").holder, strings::MANAGER_ASSIGNS);
    assert!(!waits(&doc, TEAM).contains_key("t2"));
}

#[test]
fn removing_leaves_the_work_a_member_is_on() {
    let mut doc = doc();
    let before = doc.clone();
    queue::change(&mut doc, TEAM, &Change::RemoveCard(1));
    assert_eq!(doc, before);
    queue::change(&mut doc, TEAM, &Change::RemoveCard(3));
    assert_eq!(read(&doc).count, 7);
    queue::change(&mut doc, TEAM, &Change::Remove { task: "t2".into() });
    assert_eq!(titles(&read(&doc), Stage::Todo).len(), 1);
}

#[test]
fn a_card_taken_back_waits_in_to_do_again() {
    let mut doc = doc();
    let at = "2026-12-30T10:00:00.000Z";
    assert!(
        board_edits::stops_of_returning(&doc, "t9")
            .threads
            .is_empty()
    );
    board_edits::take_back(&mut doc, "t9", at, "note");
    let board = read(&doc);
    assert_eq!(
        titles(&board, Stage::Todo).last(),
        Some(&"Pick the icons for the card brands")
    );
    assert_eq!(board.count, 8);
    let messages = list(&doc["messages"], TEAM);
    assert_eq!(
        text(messages.last().unwrap(), "text"),
        "You took card #8 back from @Ada; it waits in To do."
    );
}

#[test]
fn a_running_card_goes_back_once_its_run_stops() {
    let mut doc = doc();
    doc["groupRequests"] = json!([{
        "id": "r1", "agentId": "leo", "groupId": TEAM, "status": "running",
        "handoffTaskId": "t1", "threadId": "thread-leo",
    }]);
    let stops = board_edits::stops_of_returning(&doc, "t1");
    assert_eq!(stops.threads, ["thread-leo"]);
    board_edits::take_back(&mut doc, "t1", "2026-12-30T10:00:00.000Z", "note");
    assert_eq!(doc["groupRequests"][0]["stopRequested"], true);
    assert_eq!(card(&doc, "t1").lines[0].0, strings::GOES_TO_TODO);
    assert!(!card(&doc, "t1").can_return);
}

#[test]
fn a_done_task_frees_its_member() {
    let mut doc = doc();
    doc["groupRequests"] = json!([{
        "id": "r1", "agentId": "leo", "groupId": TEAM, "status": "running",
        "handoffTaskId": "t1", "threadId": "thread-leo",
    }]);
    let stops = board_edits::stops_of_completing(&doc, "t1");
    assert_eq!(
        (stops.requests, stops.threads),
        (vec!["r1".to_owned()], vec!["thread-leo".to_owned()])
    );
    board_edits::complete(&mut doc, "t1", "2026-12-30T10:00:00.000Z");
    assert_eq!(doc["groupRequests"][0]["status"], "done");
    assert_eq!(task(&doc, "t1")["status"], "completed");
    let leo = by_id(list(&doc, "agents"), "leo").unwrap();
    assert_eq!(leo["status"], "idle");
}

#[test]
fn a_proposal_shows_only_what_it_changes() {
    let mut doc = doc();
    let proposal = list(&doc, "proposals")[0].clone();
    let (prompts, links) = changes(&doc, TEAM, &proposal);
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].name, "Kim");
    assert_eq!(links.len(), 1);
    assert!(links[0].added);
    // The team works, so its workflow stays as it is.
    board_edits::approve(&mut doc, "proposal-1");
    assert_eq!(list(&doc, "proposals").len(), 1);
    board_edits::apply_workflow(&mut doc, &proposal);
    assert_eq!(changes(&doc, TEAM, &proposal), (Vec::new(), Vec::new()));
    board_edits::reject(&mut doc, "proposal-1");
    assert!(list(&doc, "proposals").is_empty());
    assert_eq!(doc["tombstones"]["proposals"], json!(["proposal-1"]));
}

fn open(cx: &mut TestAppContext) -> (Entity<TeamTasks>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| Workspace::recorded(&recorded()));
    let (view, cx) =
        cx.add_window_view(|window, cx| TeamTasks::new(workspace, TEAM.into(), window, cx));
    cx.simulate_resize(size(px(1500.), px(800.)));
    (view, cx)
}

#[gpui_kit::test]
fn enter_adds_a_card_and_keeps_the_form(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("tasks-add", cx);
        window.render_frame(cx);
        window.input("Write the help page", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(titles(&view.board, Stage::Todo).len(), 3);
        let form = view.adding.as_ref().unwrap();
        assert!(form.task.state.read(cx).value().is_empty());
    });
    cx.update(|window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    });
    view.read_with(cx, |view, _| assert!(view.adding.is_none()));
}

#[gpui_kit::test]
fn a_member_filter_turns_on_and_off(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    for shown in [1, 0] {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("tasks-of-leo", cx);
            window.render_frame(cx);
        });
        view.read_with(cx, |view, _| {
            assert_eq!(view.member.is_some(), shown == 1);
        });
    }
}

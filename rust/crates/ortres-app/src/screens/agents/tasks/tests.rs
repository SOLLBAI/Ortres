use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;
use ortres_shared::team_runtime::turn::QueueOp;
use serde_json::{Value, json};

use super::board::{Card, board, split_issue};
use super::proposals::changes;
use super::*;
use crate::screens::agents::workspace::board_edits;
use crate::screens::agents::workspace::document::{by_id, group, list, text};
use crate::screens::agents::workspace::queue::{Wait, op, waits};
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
        [
            "Draw the payment form",
            "Let people pay with a saved card #412"
        ]
    );
    assert_eq!(
        titles(&board, Stage::Working),
        ["Add the order total endpoint"]
    );
    assert_eq!(board.columns[Stage::NeedsYou as usize].len(), 2);
    assert_eq!((board.done, board.count), (3, 8));
    let saved = card(&doc, "t8");
    assert_eq!(saved.place, Some(2));
    assert!(saved.issue.is_none());
    assert_eq!(saved.lines[0].0, "Waiting: #2 must finish first");
    let stopped = card(&doc, "t9");
    assert_eq!(stopped.status_word, Some("blocked"));
    assert!(stopped.can_complete && stopped.can_return);
    assert_eq!(stopped.can_remove, Some(8));
}

#[test]
fn only_a_github_issue_url_adds_the_issue_badge() {
    let mut doc = doc();
    let task = doc["tasks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|task| text(task, "id") == "t1")
        .unwrap();
    task["title"] = json!(
        "#12: Fix it\n\nhttps://github.com/example/shop/issues/12\n\nReproduce with an empty cart."
    );
    let linked = card(&doc, "t1");
    assert_eq!(linked.title, "Fix it");
    assert_eq!(linked.issue.as_ref().unwrap().number, 12);
    assert!(linked.description.contains("Reproduce with an empty cart."));

    let task = doc["tasks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|task| text(task, "id") == "t1")
        .unwrap();
    task["title"] = json!("#12: Fix it\n\nhttps://github.com.example.com/example/shop/issues/12");
    let internal = card(&doc, "t1");
    assert_eq!(internal.title, "#12: Fix it");
    assert!(internal.issue.is_none());
}

#[test]
fn a_failed_card_waits_for_the_user_only_when_the_manager_does_not_look_after_it() {
    let mut doc = doc();
    let manager = text(group(&doc, TEAM).unwrap(), "deputyId").to_owned();
    for item in doc["tasks"].as_array_mut().unwrap() {
        if text(item, "id") == "t1" {
            item["status"] = json!("failed");
        }
    }
    let failed = json!({
        "id": "r1", "agentId": "leo", "groupId": TEAM, "status": "failed", "handoffTaskId": "t1",
    });
    doc["groupRequests"] = json!([failed]);
    let title = "Add the order total endpoint";
    assert!(titles(&read(&doc), Stage::NeedsYou).contains(&title));
    doc["groupRequests"] = json!([failed, {
        "id": "r2", "agentId": manager, "groupId": TEAM, "status": "running",
    }]);
    assert!(titles(&read(&doc), Stage::Working).contains(&title));
    for group in doc["groups"].as_array_mut().unwrap() {
        group["decidePolicy"] = json!("ask");
    }
    assert!(titles(&read(&doc), Stage::NeedsYou).contains(&title));
}

#[test]
fn a_planned_task_can_be_sent_while_its_member_is_free() {
    let mut doc = doc();
    doc["groupRequests"] = json!([]);
    let item = doc["tasks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| text(item, "id") == "t2")
        .unwrap();
    item["agentId"] = json!("leo");
    assert!(!card(&doc, "t2").can_send);
    let item = by_id(list(&doc, "tasks"), "t2").unwrap();
    let mut planned = item.clone();
    planned.as_object_mut().unwrap().remove("queue");
    for item in doc["tasks"].as_array_mut().unwrap() {
        if text(item, "id") == "t2" {
            *item = planned.clone();
        }
    }
    assert!(card(&doc, "t2").can_send);
    doc["groupRequests"] = json!([{
        "id": "r1", "agentId": "leo", "groupId": TEAM, "status": "running",
    }]);
    assert!(!card(&doc, "t2").can_send);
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
fn the_rules_know_a_card_by_its_key() {
    let doc = doc();
    let key = text(&task(&doc, "t2")["queue"], "key").to_owned();
    assert_eq!(
        op(
            &doc,
            &Change::Send {
                task: "t2".into(),
                member: "leo".into(),
            }
        ),
        Some(QueueOp::Send {
            key: key.clone(),
            to: "Leo".into(),
        })
    );
    let nobody = Change::Assign {
        task: "t2".into(),
        member: None,
    };
    let Some(QueueOp::Edit(edit)) = op(&doc, &nobody) else {
        panic!("no edit");
    };
    assert_eq!((edit.key, edit.to), (key, Some(Vec::new())));
    let gone = Change::Remove {
        task: "gone".into(),
    };
    assert_eq!(op(&doc, &gone), None);
    let add = Change::Add {
        task: "Write the help page!".into(),
        member: None,
        urgent: false,
    };
    let Some(QueueOp::Add(card)) = op(&doc, &add) else {
        panic!("no card");
    };
    assert_eq!((card.key.as_str(), card.to), ("write-the-help-page", None));
}

#[test]
fn a_card_sent_to_a_member_waits_for_that_member() {
    let mut doc = doc();
    for item in doc["tasks"].as_array_mut().unwrap() {
        if text(item, "id") == "t2" {
            item["queue"]["pool"] = json!(["leo"]);
            item["queue"]["sentByUser"] = json!(true);
        }
    }
    assert_eq!(
        waits(&doc, TEAM).get("t2"),
        Some(&Wait::Busy(vec!["Leo".into()]))
    );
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
fn enter_sends_a_card_and_keeps_the_form(cx: &mut TestAppContext) {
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

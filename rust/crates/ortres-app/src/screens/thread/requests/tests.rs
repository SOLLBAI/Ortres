use std::sync::Arc;

use core::prelude::v1::test;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::json;

use super::children::asking;
use super::state::answer_box;
use crate::screens::thread::composer::recorded::{
    approval, asking_page, composer, config, connect, question, thread, write,
};
use crate::screens::thread::timeline::recorded::NOW;
use crate::screens::thread::timeline::rows::RowKind;
use crate::screens::thread::timeline::view::TimelineView;
use crate::theme::{Theme, apply_to_gpui_kit};

fn ready(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
}

#[gpui_kit::test]
fn a_decision_that_fails_is_reported_and_can_be_made_again(cx: &mut TestAppContext) {
    ready(cx);
    cx.update(|cx| connect(config(), cx).unwrap());
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&approval()), window, cx));
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            assert_eq!(composer.shown_approvals().count(), 1);
            composer.decide(
                "t".to_owned(),
                "a".to_owned(),
                "accept".to_owned(),
                window,
                cx,
            );
            assert!(composer.is_deciding("t", "a"));
        });
    });
    cx.run_until_parked();
    // The recorded server has no connection to send a decision over.
    composer.read_with(cx, |composer, _| {
        assert!(!composer.is_deciding("t", "a"));
        assert!(
            composer
                .active_draft()
                .unwrap()
                .notice
                .as_ref()
                .unwrap()
                .is_error
        );
        assert_eq!(composer.shown_approvals().count(), 1);
    });
}

#[gpui_kit::test]
fn a_picked_option_replaces_typed_text_and_goes_on(cx: &mut TestAppContext) {
    ready(cx);
    cx.update(|cx| connect(config(), cx).unwrap());
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&question()), window, cx));
    cx.update(|window, cx| {
        write(&composer, "somewhere else", window, cx);
        composer.update(cx, |composer, cx| composer.pick_option(0, window, cx));
    });
    composer.read_with(cx, |composer, cx| {
        let open = composer.open_question().unwrap();
        assert_eq!(composer.selected(&open, cx), [true, false]);
        assert_eq!(composer.drafts[&answer_box("q", "one")].text(cx), "");
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            assert_eq!(composer.open_question().unwrap().index, 1);
            // The last question has no answer yet, so nothing is sent.
            composer.advance_question(window, cx);
            assert!(!composer.open_question().unwrap().responding);
            composer.previous_question(window, cx);
            assert_eq!(composer.open_question().unwrap().index, 0);
        });
    });
}

#[gpui_kit::test]
fn a_pending_approval_shows_once_in_the_timeline(cx: &mut TestAppContext) {
    ready(cx);
    cx.update(|cx| connect(config(), cx).unwrap());
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&asking_page()), window, cx));
    let state = Arc::unwrap_or_clone(thread(&asking_page()));
    let view = cx.new(|cx| TimelineView::recorded(state, NOW, cx));
    view.update(cx, |view, cx| view.answer_with(composer.clone(), cx));
    let rows_of_the_request = |view: &TimelineView| {
        let rows = view.rows.items.iter();
        let rows = rows.filter(|row| row.item.id() == "i" || row.key.item.contains("approval"));
        rows.map(|row| matches!(row.kind, RowKind::Approval(_)))
            .collect::<Vec<_>>()
    };
    view.read_with(cx, |view, _| assert_eq!(rows_of_the_request(view), [true]));

    // A request whose step is not loaded still shows, after the other rows.
    let mut unloaded = asking_page();
    unloaded["turnItems"].as_array_mut().unwrap().pop();
    let state = thread(&unloaded);
    view.update(cx, |view, cx| view.show_recorded(state, cx));
    view.read_with(cx, |view, _| {
        assert_eq!(rows_of_the_request(view), [true]);
        assert!(matches!(
            view.rows.items.last().unwrap().kind,
            RowKind::Approval(_)
        ));
    });

    let mut answered = asking_page();
    answered["runtimeRequests"][0]["status"] = "resolved".into();
    let state = thread(&answered);
    view.update(cx, |view, cx| view.show_recorded(state, cx));
    // Answered, it is a step like any other, which folds with the command before it.
    view.read_with(cx, |view, _| {
        let mut rows = view.rows.items.iter();
        assert!(!rows.any(|row| matches!(row.kind, RowKind::Approval(_))));
    });
}

#[test]
fn held_digits_and_enter_do_nothing_on_a_question_card() {
    let event = |key: &'static str, is_held: bool| KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    };
    assert_eq!(
        super::view::question_key(&event("1", false), 2),
        Some(super::view::QuestionKey::Pick(0))
    );
    assert_eq!(
        super::view::question_key(&event("enter", false), 2),
        Some(super::view::QuestionKey::Advance)
    );
    assert_eq!(super::view::question_key(&event("1", true), 2), None);
    assert_eq!(super::view::question_key(&event("enter", true), 2), None);
}

#[gpui_kit::test]
fn a_held_key_down_leaves_the_question_draft_unchanged(cx: &mut TestAppContext) {
    ready(cx);
    cx.update(|cx| connect(config(), cx).unwrap());
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&question()), window, cx));
    for key in ["1", "enter"] {
        let event = KeyDownEvent {
            keystroke: Keystroke::parse(key).unwrap(),
            is_held: true,
            prefer_character_input: false,
        };
        cx.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                match super::view::question_key(&event, 2) {
                    Some(super::view::QuestionKey::Pick(option)) => {
                        composer.pick_option(option, window, cx);
                    }
                    Some(super::view::QuestionKey::Advance) => {
                        composer.advance_question(window, cx);
                    }
                    None => {}
                }
            });
        });
    }
    composer.read_with(cx, |composer, cx| {
        let open = composer.open_question().unwrap();
        assert_eq!(open.index, 0);
        assert_eq!(composer.selected(&open, cx), [false, false]);
        assert_eq!(composer.drafts[&answer_box("q", "one")].text(cx), "");
    });
}

#[test]
fn only_running_subagents_and_side_chats_ask_through_their_parent() {
    let child = |id: &str, relation: &str, status: &str, kind: &str| {
        Row::from(json!({ "id": id, "title": id, "status": status,
            "lineage": { "parentThreadId": "t", "relationshipToParent": relation },
            "pendingRuntimeRequest": { "kind": kind } }))
    };
    let threads = [
        child("working", "subagent", "running", "command"),
        child("finished", "subagent", "completed", "command"),
        child("asks", "subagent", "running", "user_input"),
        child("fork", "fork", "running", "command"),
    ];
    assert_eq!(asking(&threads, "env", "t"), [("working", "working")]);
}

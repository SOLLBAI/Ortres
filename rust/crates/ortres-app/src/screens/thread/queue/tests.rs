use core::prelude::v1::test;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::*;
use serde_json::json;

use super::stash::Stash;
use super::state::{before_after_move, plain_words, without_file_references};
use crate::screens::thread::composer::recorded::{composer, config, connect, working, write};
use crate::screens::thread::composer::state::{BoxId, Composer, Part};
use crate::theme::{Theme, apply_to_gpui_kit};

fn open(cx: &mut TestAppContext) -> (Entity<Composer>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
        connect(config(), cx).unwrap();
    });
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&working()), window, cx));
    (composer, cx)
}

struct Shown(AnyView);

impl Render for Shown {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

#[gpui_kit::test]
fn a_message_sent_behind_a_turn_is_shown_while_it_is_saved(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
        connect(config(), cx).unwrap();
    });
    let window = cx.add_window(|window, cx| {
        let made = composer(Some(&json!({})), window, cx);
        write(&made, "and then this", window, cx);
        made.update(cx, |composer, cx| {
            let draft = composer.draft(&BoxId::Thread, window, cx);
            draft.start_sending(window, cx);
            if let Some(sending) = &mut draft.sending {
                sending.queued = true;
            }
        });
        Shown(Part::of(made, Composer::draw_queue, cx))
    });
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("queued-saving").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_queued_message_of_an_agent_is_folded_behind_its_sender(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
        connect(config(), cx).unwrap();
    });
    let lists = json!({
        "runs": [{ "id": "q", "ordinal": 1, "status": "queued", "userMessageId": "m" }],
        "messages": [{ "id": "m", "text": "Check the sidebar", "createdBy": "agent",
            "senderThreadId": "other", "createdAt": "2026-06-20T00:00:00.000Z" }],
    });
    let window = cx.add_window(|window, cx| {
        let made = composer(Some(&lists), window, cx);
        Shown(Part::of(made, Composer::draw_queue, cx))
    });
    let is_open = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("queued-head-q").expanded()
        })
        .unwrap()
    };
    assert_eq!(is_open(cx), Some(false));
    cx.update_window(window.into(), |_, window, cx| {
        window.find("queued-head-q").click(window, cx);
    })
    .unwrap();
    assert_eq!(is_open(cx), Some(true));
}

#[gpui_kit::test]
fn editing_a_queued_message_leaves_the_draft_alone(cx: &mut TestAppContext) {
    let (composer, cx) = open(cx);
    cx.update(|window, cx| {
        write(&composer, "my draft", window, cx);
        composer.update(cx, |composer, cx| {
            composer.edit_queued("q1", window, cx);
            assert_eq!(composer.active_box(), BoxId::Queued);
            let text = composer.active_draft().unwrap().text(cx);
            assert_eq!(text, "Then update the documentation");
            composer.cancel_edit(window, cx);
            assert_eq!(composer.active_box(), BoxId::Thread);
            assert_eq!(composer.active_draft().unwrap().text(cx), "my draft");
        });
    });
}

#[gpui_kit::test]
fn a_stashed_prompt_changes_places_with_the_one_in_the_box(cx: &mut TestAppContext) {
    let (composer, cx) = open(cx);
    cx.update(|window, cx| {
        write(&composer, "first", window, cx);
        composer.update(cx, |composer, cx| composer.stash(window, cx));
        write(&composer, "second", window, cx);
        composer.update(cx, |composer, cx| {
            composer.restore_stashed(0, window, cx);
            assert_eq!(composer.active_draft().unwrap().text(cx), "first");
            let entries = &cx.global::<Stash>().entries;
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].text, "second");
        });
    });
}

#[gpui_kit::test]
fn an_empty_box_cannot_be_stashed(cx: &mut TestAppContext) {
    let (composer, cx) = open(cx);
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            composer.stash(window, cx);
            assert!(cx.global::<Stash>().entries.is_empty());
        });
    });
}

#[test]
fn a_moved_message_goes_before_the_one_after_its_new_place() {
    let ids = ["a", "b", "c"];
    assert_eq!(before_after_move(&ids, "c", 0), Some(Some("a")));
    assert_eq!(before_after_move(&ids, "a", 1), Some(Some("c")));
    assert_eq!(before_after_move(&ids, "a", 2), Some(None));
    assert_eq!(before_after_move(&ids, "a", 0), None);
    assert_eq!(before_after_move(&ids, "a", 3), None);
    assert_eq!(before_after_move(&ids, "gone", 0), None);
}

#[test]
fn the_words_of_a_prompt_come_without_marks() {
    assert_eq!(plain_words("  see it \n"), "see it");
    assert_eq!(without_file_references("no files"), "no files");
}

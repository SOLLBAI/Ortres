use core::prelude::v1::test;
use gpui_kit::*;

use super::state::{plain_words, without_file_references};
use crate::screens::thread::composer::recorded::{composer, config, connect, working, write};
use crate::screens::thread::composer::state::{BoxId, Composer};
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
            assert_eq!(composer.queue.stash.len(), 1);
            assert_eq!(composer.queue.stash[0].text, "second");
        });
    });
}

#[gpui_kit::test]
fn an_empty_box_cannot_be_stashed(cx: &mut TestAppContext) {
    let (composer, cx) = open(cx);
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            composer.stash(window, cx);
            assert!(composer.queue.stash.is_empty());
        });
    });
}

#[test]
fn the_words_of_a_prompt_come_without_marks() {
    assert_eq!(plain_words("  see it \n"), "see it");
    assert_eq!(without_file_references("no files"), "no files");
}

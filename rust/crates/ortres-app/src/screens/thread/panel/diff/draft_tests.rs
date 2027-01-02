//! A comment being typed on a diff stays through a newer diff and a lost connection.

use core::prelude::v1::test;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::TestAppContext;
use ortres_client::connection::RpcError;
use serde_json::{Value, json};

use super::patch::tests::{edit, section};
use super::view::DiffOptions;
use super::*;
use crate::screens::thread::panel::tests::open_panel;

const OPTIONS: DiffOptions = DiffOptions {
    split: false,
    wrap: false,
    hide_tests: false,
    collapsed: false,
};

fn read(files: &[String]) -> std::sync::Arc<patch::Document> {
    std::sync::Arc::new(patch::Document::read(vec![section(&files.concat())]))
}

fn under(path: &str, line: &str) -> Option<(String, Option<(String, String)>)> {
    let place = (path.to_owned(), line.to_owned());
    Some(("why?".to_owned(), Some(place)))
}

/// Writes a comment on the added line of `a.rs`, then shows `next`.
fn refreshed(
    next: &[String],
    cx: &mut TestAppContext,
) -> Option<(String, Option<(String, String)>)> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&crate::theme::Theme::light(), cx);
    });
    let window = cx
        .add_window(|_, cx| DiffView::new(OPTIONS, cx).on_comment(std::rc::Rc::new(|_, _, _| {})));
    window
        .update(cx, |view, window, cx| {
            view.set_document(read(&[edit("a.rs", "new"), edit("b.rs", "new")]), cx);
            view.type_comment("a.rs", 3, "why?", window, cx);
            view.refresh_document(read(next), cx);
            view.typed(cx)
        })
        .unwrap()
}

#[gpui_kit::test]
fn a_comment_stays_when_another_file_changed(cx: &mut TestAppContext) {
    let next = [edit("a.rs", "new"), edit("b.rs", "newer")];
    assert_eq!(refreshed(&next, cx), under("a.rs", "new"));
}

#[gpui_kit::test]
fn a_comment_moves_to_the_nearest_line_when_its_own_is_gone(cx: &mut TestAppContext) {
    assert_eq!(
        refreshed(&[edit("a.rs", "other")], cx),
        under("a.rs", "other")
    );
}

#[gpui_kit::test]
fn a_comment_is_kept_when_its_file_left_the_diff(cx: &mut TestAppContext) {
    let next = [edit("b.rs", "new")];
    assert_eq!(refreshed(&next, cx), Some(("why?".to_owned(), None)));
}

static LOST: AtomicBool = AtomicBool::new(false);

fn server(method: &str, _: &Value) -> Result<Value, RpcError> {
    let line = if LOST.load(Ordering::SeqCst) {
        "newer"
    } else {
        "new"
    };
    Ok(match method {
        "review.getDiffPreview" => json!({"cwd": "/work", "sources": [{"kind": "branch-range",
            "title": "x", "baseRef": "main", "headRef": "topic", "truncated": false,
            "diff": edit("src/main.rs", line)}]}),
        "review.getBranchCommits" => json!({"commits": [], "truncated": false}),
        "vcs.listRefs" => json!({"refs": [{"name": "main"}]}),
        other => return Err(RpcError::Fail(json!({"message": other}))),
    })
}

#[gpui_kit::test]
fn a_lost_connection_keeps_the_diff_and_the_comment(cx: &mut TestAppContext) {
    let opened = open_panel(None, server, cx);
    opened.show(PanelTab::Changes, cx);
    let changes = opened.panel.read_with(cx, |panel, _| {
        let changes = panel.changes.clone().unwrap();
        changes.downcast::<DiffPanel>().unwrap()
    });
    let diff = changes.read_with(cx, |changes, _| changes.view().clone());
    let typed = |cx: &mut TestAppContext| {
        cx.update_window(opened.window, |_, _, cx| {
            let diff = diff.read(cx);
            (!diff.document().files.is_empty(), diff.typed(cx))
        })
        .unwrap()
    };
    cx.update_window(opened.window, |_, window, cx| {
        diff.update(cx, |diff, cx| {
            diff.take_comments();
            diff.type_comment("src/main.rs", 3, "why?", window, cx);
        });
    })
    .unwrap();
    let connect = |down: bool, cx: &mut TestAppContext| {
        opened.server.down.store(down, Ordering::SeqCst);
        cx.update(|cx| cx.update_global::<crate::live::Live, _>(|_, _| {}));
        opened.draw(cx);
        cx.run_until_parked();
    };

    connect(true, cx);
    assert_eq!(typed(cx), (true, under("src/main.rs", "new")));
    // Refresh while there is no connection fails without taking the diff away.
    changes.update(cx, |changes, cx| changes.refresh(cx));
    cx.run_until_parked();
    assert_eq!(typed(cx), (true, under("src/main.rs", "new")));
    changes.read_with(cx, |changes, _| {
        assert!(matches!(changes.state, State::Ready));
    });

    LOST.store(true, Ordering::SeqCst);
    connect(false, cx);
    assert_eq!(typed(cx), (true, under("src/main.rs", "newer")));
}

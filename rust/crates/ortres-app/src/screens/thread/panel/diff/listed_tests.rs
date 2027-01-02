//! A diff that the server only lists, whose patches are read as their files come into view.

use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use ortres_client::connection::RpcError;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::screens::thread::panel::tests::{Opened, open_panel};

static FAIL_ONCE: AtomicBool = AtomicBool::new(true);

fn server(method: &str, payload: &Value) -> Result<Value, RpcError> {
    let source = |diff: String, files: Value, deferred: bool| {
        json!({"cwd": "/work", "sources": [{"id": "branch-range", "kind": "branch-range",
            "title": "x", "baseRef": "main", "headRef": "topic", "truncated": false,
            "patchesDeferred": deferred, "diff": diff, "files": files}]})
    };
    let stat = |path: &str| {
        json!({"path": path, "previousPath": null, "changeType": "change",
            "additions": 1, "deletions": 1})
    };
    Ok(match method {
        "review.getDiffPreview" if payload["file"].is_object() => {
            let path = payload["file"]["path"].as_str().unwrap_or_default();
            if path == "c.rs" && FAIL_ONCE.swap(false, Ordering::SeqCst) {
                return Err(RpcError::Fail(json!({"message": "git failed"})));
            }
            source(patch::tests::edit(path, "new"), json!([stat(path)]), false)
        }
        "review.getDiffPreview" => source(
            String::new(),
            json!([stat("c.rs"), stat("a.rs"), stat("b.rs")]),
            true,
        ),
        "review.getBranchCommits" => json!({"commits": [], "truncated": false}),
        "vcs.listRefs" => json!({"refs": [{"name": "main"}]}),
        other => return Err(RpcError::Fail(json!({"message": other}))),
    })
}

fn read(opened: &Opened) -> Vec<String> {
    let calls = opened.server.calls.lock().unwrap();
    let files = calls
        .iter()
        .filter_map(|(_, payload)| payload["file"]["path"].as_str());
    files.map(str::to_owned).collect()
}

fn lines(diff: &Entity<DiffView>, cx: &TestAppContext) -> Vec<(String, bool)> {
    diff.read_with(cx, |diff, _| {
        let files = diff.document().files.iter();
        files
            .map(|file| (file.path.clone(), !file.lines.is_empty()))
            .collect()
    })
}

#[gpui_kit::test]
fn reads_the_patch_of_each_file_that_comes_into_view(cx: &mut TestAppContext) {
    let opened = open_panel(None, server, cx);
    opened.show(PanelTab::Changes, cx);
    let diff = opened.panel.read_with(cx, |panel, cx| {
        let changes = panel.changes.clone().unwrap();
        let changes = changes.downcast::<DiffPanel>().unwrap();
        changes.read(cx).view().clone()
    });
    let listed = |read: [bool; 3]| {
        let paths = ["a.rs", "b.rs", "c.rs"];
        Vec::from_iter(paths.map(str::to_owned).into_iter().zip(read))
    };
    assert_eq!(lines(&diff, cx), listed([false, false, false]));
    // Folded files show no lines, so none are read.
    assert_eq!(read(&opened), Vec::<String>::new());

    diff.update(cx, |diff, cx| diff.reveal("b.rs", cx));
    opened.draw(cx);
    opened.draw(cx);
    assert_eq!(read(&opened), ["b.rs"]);
    assert_eq!(lines(&diff, cx), listed([false, true, false]));

    diff.update(cx, |diff, cx| diff.reveal("c.rs", cx));
    for _ in 0..3 {
        opened.draw(cx);
    }
    // A patch that did not come is not asked for again on its own.
    assert_eq!(read(&opened), ["b.rs", "c.rs"]);
    assert_eq!(lines(&diff, cx), listed([false, true, false]));
}

fn scrollable(method: &str, payload: &Value) -> Result<Value, RpcError> {
    Ok(match method {
        "review.getDiffPreview" => {
            let kind = payload["sourceKind"].as_str().unwrap_or("branch-range");
            // More than one window of rows, or the list would not scroll.
            let diff: String = (0..80)
                .map(|file| patch::tests::edit(&format!("f{file:02}.rs"), "x"))
                .collect();
            json!({"cwd": "/work", "sources": [{"id": kind, "kind": kind, "title": "x",
                "baseRef": "main", "headRef": "topic", "truncated": false,
                "patchesDeferred": false, "diff": diff, "files": []}]})
        }
        "review.getBranchCommits" => json!({"commits": [], "truncated": false}),
        "vcs.listRefs" => json!({"refs": [{"name": "main"}]}),
        other => return Err(RpcError::Fail(json!({"message": other}))),
    })
}

fn opened_scrollable(cx: &mut TestAppContext) -> (Opened, Entity<DiffPanel>, Entity<DiffView>) {
    let opened = open_panel(None, scrollable, cx);
    opened.show(PanelTab::Changes, cx);
    let changes = opened.panel.read_with(cx, |panel, _| {
        panel
            .changes
            .clone()
            .unwrap()
            .downcast::<DiffPanel>()
            .unwrap()
    });
    let diff = changes.read_with(cx, |panel, _| panel.view().clone());
    (opened, changes, diff)
}

#[gpui_kit::test]
fn switching_between_diffs_restores_each_selections_top_row(cx: &mut TestAppContext) {
    let (opened, changes, diff) = opened_scrollable(cx);
    diff.update(cx, |diff, cx| diff.scroll_to_row(7, cx));
    opened.draw(cx);
    assert_eq!(diff.read_with(cx, |diff, _| diff.top_row()), 7);

    changes.update(cx, |panel, cx| panel.select(Selection::Uncommitted, cx));
    opened.draw(cx);
    opened.draw(cx);
    diff.update(cx, |diff, cx| diff.scroll_to_row(4, cx));
    opened.draw(cx);

    changes.update(cx, |panel, cx| panel.select(Selection::Branch, cx));
    opened.draw(cx);
    opened.draw(cx);
    assert_eq!(diff.read_with(cx, |diff, _| diff.top_row()), 7);

    changes.update(cx, |panel, cx| panel.select(Selection::Uncommitted, cx));
    opened.draw(cx);
    opened.draw(cx);
    assert_eq!(diff.read_with(cx, |diff, _| diff.top_row()), 4);
}

#[gpui_kit::test]
fn a_diff_seen_for_the_first_time_starts_at_the_top(cx: &mut TestAppContext) {
    let (opened, changes, diff) = opened_scrollable(cx);
    diff.update(cx, |diff, cx| diff.scroll_to_row(6, cx));
    opened.draw(cx);
    changes.update(cx, |panel, cx| panel.select(Selection::Uncommitted, cx));
    opened.draw(cx);
    opened.draw(cx);
    assert_eq!(diff.read_with(cx, |diff, _| diff.top_row()), 0);
}

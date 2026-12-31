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

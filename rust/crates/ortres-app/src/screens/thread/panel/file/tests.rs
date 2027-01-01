use core::prelude::v1::test;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui_kit::TestAppContext;
use ortres_client::connection::RpcError;
use serde_json::{Value, json};

use super::*;
use crate::screens::thread::page::PanelTab;
use crate::screens::thread::panel::tests::{Opened, open_panel};

static CONFLICT_READS: AtomicUsize = AtomicUsize::new(0);

fn text_file(method: &str, payload: &Value) -> Result<Value, RpcError> {
    match method {
        "projects.readFile" if payload["relativePath"] == "gone.rs" => {
            Err(RpcError::Fail(json!({"failure": "operation_failed"})))
        }
        "projects.readFile" if payload["relativePath"] == "conflict.rs" => {
            let disk = CONFLICT_READS.fetch_add(1, Ordering::SeqCst) > 0;
            Ok(json!({"relativePath": payload["relativePath"],
                "contents": if disk { "disk\n" } else { "one\ntwo\n" },
                "byteLength": if disk { 5 } else { 8 }, "truncated": false,
                "contentHash": if disk { "new" } else { "old" }}))
        }
        "projects.readFile" => Ok(json!({"relativePath": payload["relativePath"],
            "contents": "one\ntwo\n", "byteLength": 8, "truncated": false})),
        "projects.writeFile" if payload["relativePath"] == "locked.rs" => {
            Err(RpcError::Fail(json!({"failure": "operation_failed"})))
        }
        "projects.writeFile"
            if payload["relativePath"] == "conflict.rs"
                && payload["expectedHash"] == json!("old") =>
        {
            Err(RpcError::Fail(json!({"failure": "stale_file"})))
        }
        "projects.writeFile" => Ok(json!({"relativePath": payload["relativePath"]})),
        _ => Err(RpcError::Interrupted),
    }
}

fn open_file(
    path: &str,
    scopes: Option<Vec<String>>,
    cx: &mut TestAppContext,
) -> (Opened, Entity<FileView>) {
    let opened = open_panel(scopes, text_file, cx);
    let tab = PanelTab::File {
        path: path.to_owned(),
        line: Some(2),
    };
    opened.show(tab, cx);
    let view = opened
        .panel
        .read_with(cx, |panel, _| panel.open_files[0].1.clone());
    (opened, view)
}

fn writes(opened: &Opened) -> Vec<Value> {
    let calls = opened.server.calls.lock().unwrap();
    let calls = calls
        .iter()
        .filter(|(method, _)| method == "projects.writeFile");
    calls
        .map(|(_, payload)| payload["contents"].clone())
        .collect()
}

fn type_text(opened: &Opened, view: &Entity<FileView>, text: &str, cx: &mut TestAppContext) {
    let editor = view.read_with(cx, |view, _| match &view.body {
        Body::Text(editor) => editor.clone(),
        _ => panic!("the file is no text"),
    });
    cx.update_window(opened.window, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.focus(window, cx));
    })
    .unwrap();
    cx.simulate_input(opened.window, text);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_conflicting_save_keeps_both_the_local_edit_and_the_disk_text(cx: &mut TestAppContext) {
    CONFLICT_READS.store(0, Ordering::SeqCst);
    let (opened, view) = open_file("conflict.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.conflict);
        assert_eq!(view.text(cx).as_deref(), Some("one\nxtwo\n"));
        assert_eq!(view.saved, "disk\n");
        assert_eq!(view.saved_hash.as_deref(), Some("new"));
    });
}

#[gpui_kit::test]
fn an_edit_is_written_after_a_moment(cx: &mut TestAppContext) {
    let (opened, view) = open_file("a.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    assert!(writes(&opened).is_empty());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    // The tab was opened at line 2, so that is where the text goes.
    assert_eq!(writes(&opened), [json!("one\nxtwo\n")]);
}

#[gpui_kit::test]
fn closing_a_file_writes_the_last_edit(cx: &mut TestAppContext) {
    let (opened, view) = open_file("a.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    drop(view);
    opened
        .panel
        .update(cx, |panel, cx| panel.edit(|tabs| tabs.close(0), cx));
    opened.draw(cx);
    assert_eq!(writes(&opened), [json!("one\nxtwo\n")]);
}

#[gpui_kit::test]
fn an_edit_that_could_not_be_written_is_there_when_the_file_is_opened_again(
    cx: &mut TestAppContext,
) {
    let (opened, view) = open_file("locked.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    drop(view);
    opened
        .panel
        .update(cx, |panel, cx| panel.edit(|tabs| tabs.close(0), cx));
    opened.draw(cx);
    let tab = PanelTab::File {
        path: "locked.rs".to_owned(),
        line: None,
    };
    opened.show(tab, cx);
    let view = opened
        .panel
        .read_with(cx, |panel, _| panel.open_files[0].1.clone());
    view.read_with(cx, |view, cx| {
        assert_eq!(view.text(cx).as_deref(), Some("one\nxtwo\n"));
    });
}

#[gpui_kit::test]
fn a_read_from_before_an_edit_does_not_replace_it(cx: &mut TestAppContext) {
    let (opened, view) = open_file("a.rs", None, cx);
    view.update(cx, |view, cx| {
        view.load(cx);
        view.edited("newer".to_owned(), cx);
        // The write of it ends before the read does.
        view.saves = Saves::default();
        view.saved = "newer".to_owned();
    });
    opened.draw(cx);
    view.read_with(cx, |view, _| assert_eq!(view.saved, "newer"));
}

#[gpui_kit::test]
fn without_the_permission_nothing_is_edited(cx: &mut TestAppContext) {
    let scopes = Some(vec!["filesystem:read".to_owned()]);
    let (opened, view) = open_file("a.rs", scopes, cx);
    type_text(&opened, &view, "x", cx);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(writes(&opened).is_empty());
}

#[gpui_kit::test]
fn a_missing_file_says_so(cx: &mut TestAppContext) {
    let (_opened, view) = open_file("gone.rs", None, cx);
    view.read_with(cx, |view, _| {
        assert!(matches!(&view.body, Body::Failed(error) if error == strings::UNREADABLE));
    });
}

fn quits(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| {
        cx.try_global::<crate::app::quit::tests::Quits>()
            .map_or(0, |quits| quits.0)
    })
}

/// Asks the app to quit; how often it has so far.
fn quit(cx: &mut TestAppContext) -> usize {
    cx.update(crate::app::quit::request);
    cx.run_until_parked();
    quits(cx)
}

#[gpui_kit::test]
fn quitting_writes_the_last_edit_first(cx: &mut TestAppContext) {
    let (opened, view) = open_file("a.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    assert!(writes(&opened).is_empty());
    let quits = quit(cx);
    assert_eq!(writes(&opened), [json!("one\nxtwo\n")]);
    assert_eq!(quits, 1);
}

#[gpui_kit::test]
fn quitting_asks_when_a_file_could_not_be_written(cx: &mut TestAppContext) {
    let (opened, view) = open_file("locked.rs", None, cx);
    type_text(&opened, &view, "x", cx);
    assert_eq!(quit(cx), 0);
    assert!(cx.has_pending_prompt());
    assert_eq!(quit(cx), 0);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "one question for two presses");

    assert_eq!(quit(cx), 0);
    cx.simulate_prompt_answer("Confirm");
    cx.run_until_parked();
    assert_eq!(quits(cx), 1);
}

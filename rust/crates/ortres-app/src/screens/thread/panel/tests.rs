use std::sync::{Arc, Mutex};
use std::time::Duration;

use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ortres_client::connection::{RpcError, RpcStream};
use ortres_client::store::{Row, ShellSnapshot, ShellState};
use serde_json::{Value, json};

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::shell::route::Route;
use crate::theme::apply_to_gpui_kit;

type Reply<T> = std::pin::Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// A server with one project, one thread and a few recorded answers.
pub struct Recorded {
    pub calls: Mutex<Vec<(String, Value)>>,
    answer: fn(&str, &Value) -> Result<Value, RpcError>,
    /// Only the test of a new thread has one: with it, more of the page asks the server.
    config: Option<Value>,
    /// Set to lose the connection.
    pub down: std::sync::atomic::AtomicBool,
}

impl Recorded {
    fn asked(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let calls = calls.iter().filter(|(asked, _)| asked == method);
        calls.map(|(_, payload)| payload.clone()).collect()
    }
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ortres_client::connection::ConnectionStatus {
        use ortres_client::connection::ConnectionStatus;
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            ConnectionStatus::Disconnected
        } else {
            ConnectionStatus::Connected
        }
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        self.config.clone().map(Arc::new)
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        let rows = |value: Value| Arc::new(vec![Row::from(value)]);
        Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot {
                sequence: 1,
                projects: rows(json!({"id": "p", "title": "Shop", "workspaceRoot": "/work"})),
                threads: rows(json!({"id": "t", "projectId": "p", "worktreePath": null})),
                older_settled: None,
                removals: 0,
            }),
            ..ShellState::default()
        }))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            Err(RpcError::Disconnected)
        } else {
            (self.answer)(&method, &payload)
        };
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

pub struct Opened {
    pub server: Arc<Recorded>,
    pub window: AnyWindowHandle,
    pub panel: Entity<PanelView>,
    pub context: Entity<ThreadContext>,
    _runtime: tokio::runtime::Runtime,
}

/// Opens the panel of the recorded thread in a window of its own.
pub fn open_panel(
    scopes: Option<Vec<String>>,
    answer: fn(&str, &Value) -> Result<Value, RpcError>,
    cx: &mut TestAppContext,
) -> Opened {
    open_panel_at("/env/t", scopes, answer, cx)
}

fn open_panel_at(
    route: &'static str,
    scopes: Option<Vec<String>>,
    answer: fn(&str, &Value) -> Result<Value, RpcError>,
    cx: &mut TestAppContext,
) -> Opened {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
        down: Default::default(),
        answer,
        config: route
            .starts_with("/new")
            .then(|| json!({ "environment": { "environmentId": "env" } })),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), scopes);
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let window = cx.add_window(|window, cx| {
        let context = cx.new(|cx| ThreadContext::new(&Route::parse(route), cx));
        PanelView::new(context, window, cx)
    });
    let panel = window.root(cx).unwrap();
    let context = panel.read_with(cx, |panel, _| panel.context.clone());
    Opened {
        server,
        window: window.into(),
        panel,
        context,
        _runtime: runtime,
    }
}

impl Opened {
    pub fn show(&self, tab: PanelTab, cx: &mut TestAppContext) {
        self.context
            .update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
        self.draw(cx);
        cx.run_until_parked();
        self.draw(cx);
    }

    pub fn draw(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    pub fn press(&self, keys: &str, cx: &mut TestAppContext) {
        cx.simulate_keystrokes(self.window, keys);
        self.draw(cx);
    }

    fn open_tabs(&self, cx: &TestAppContext) -> Vec<PanelTab> {
        self.panel.read_with(cx, |panel, _| panel.tabs().to_vec())
    }
}

fn files(method: &str, payload: &Value) -> Result<Value, RpcError> {
    Ok(match method {
        "projects.listEntries" if payload["directoryPath"] == "src" => {
            json!({"entries": [{"path": "src/main.rs", "kind": "file"}], "truncated": false})
        }
        "projects.listEntries" => json!({"entries": [
            {"path": "src", "kind": "directory"},
            {"path": "README.md", "kind": "file"}], "truncated": false}),
        "projects.readFile" => json!({"relativePath": payload["relativePath"],
            "contents": "one\ntwo\n", "byteLength": 8, "truncated": false}),
        "projects.writeFile" => json!({"relativePath": payload["relativePath"]}),
        "review.getDiffPreview" => json!({"cwd": "/work", "sources": [{"kind": "branch-range",
            "title": "x", "baseRef": "main", "headRef": "topic", "truncated": false,
            "diff": diff::patch::tests::edit("src/main.rs", "new")}]}),
        "review.getBranchCommits" => json!({"commits": [], "truncated": false}),
        "vcs.listRefs" => json!({"refs": [{"name": "main"}]}),
        other => return Err(RpcError::Fail(json!({"message": other}))),
    })
}

#[gpui_kit::test]
fn tabs_open_from_other_parts_and_from_the_keyboard(cx: &mut TestAppContext) {
    let opened = open_panel(None, files, cx);
    assert!(!opened.panel.read_with(cx, |panel, _| panel.is_open()));
    opened.show(PanelTab::Files, cx);
    assert_eq!(opened.open_tabs(cx), [PanelTab::Files]);
    // The drawer under the chat answers for the terminal.
    opened.show(PanelTab::Terminal, cx);
    assert_eq!(opened.open_tabs(cx), [PanelTab::Files]);
    opened.press("ctrl-w", cx);
    assert!(opened.open_tabs(cx).is_empty() || cfg!(target_os = "macos"));
}

fn two_files(method: &str, payload: &Value) -> Result<Value, RpcError> {
    Ok(match method {
        "projects.listEntries" => json!({"entries": [
            {"path": "README.md", "kind": "file"},
            {"path": "Cargo.toml", "kind": "file"}], "truncated": false}),
        "projects.readFile" | "projects.writeFile" => {
            json!({"relativePath": payload["relativePath"], "contents": "text", "byteLength": 4,
                "truncated": false})
        }
        _ => json!({}),
    })
}

#[gpui_kit::test]
fn dragging_one_of_two_selected_files_carries_both_mentions(cx: &mut TestAppContext) {
    let opened = open_panel(None, two_files, cx);
    opened.show(PanelTab::Files, cx);
    let explorer = opened
        .panel
        .read_with(cx, |panel, _| panel.files.clone().unwrap())
        .downcast::<files::FileExplorer>()
        .unwrap();
    explorer.update(cx, |explorer, cx| {
        explorer.select_with(0, false, false, cx);
        explorer.select_with(1, false, true, cx);
        assert_eq!(
            files::dragged_mentions(&explorer.dragged_paths(1)),
            "[README.md](README.md) [Cargo.toml](Cargo.toml)"
        );
    });
}

#[gpui_kit::test]
fn dragging_a_row_outside_the_selection_carries_only_that_row(cx: &mut TestAppContext) {
    let opened = open_panel(None, two_files, cx);
    opened.show(PanelTab::Files, cx);
    let explorer = opened
        .panel
        .read_with(cx, |panel, _| panel.files.clone().unwrap())
        .downcast::<files::FileExplorer>()
        .unwrap();
    explorer.update(cx, |explorer, cx| {
        explorer.select_with(0, false, false, cx);
        assert_eq!(explorer.dragged_paths(1), ["Cargo.toml"]);
    });
}

#[gpui_kit::test]
fn what_a_new_thread_opened_stays_with_the_thread_made_of_it(cx: &mut TestAppContext) {
    let draft = open_panel_at("/new?project=p", None, files, cx);
    let id = draft.context.read_with(cx, |context, _| {
        assert_eq!(context.thread_id(), None);
        context.work_id().map(str::to_owned)
    });
    let id = id.unwrap();
    draft.show(PanelTab::Changes, cx);
    draft.show(PanelTab::Files, cx);
    assert_eq!(
        draft.server.asked("projects.listEntries"),
        [json!({"cwd": "/work"})]
    );
    let opened = draft.open_tabs(cx);
    assert_eq!(opened, [PanelTab::Changes, PanelTab::Files]);
    // The tabs are written a moment after the last change.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    // The page of the thread that the first message makes of the draft.
    let sent = cx.add_window(|window, cx| {
        let route = Route::parse(&format!("/env/{id}"));
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        PanelView::new(context, window, cx)
    });
    let sent = sent.root(cx).unwrap();
    assert_eq!(sent.read_with(cx, |panel, _| panel.tabs().to_vec()), opened);
}

#[gpui_kit::test]
fn the_maximize_shortcut_opens_a_closed_panel_full_size_and_restores_its_width(
    cx: &mut TestAppContext,
) {
    let opened = open_panel(None, files, cx);
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-alt-e"
    } else {
        "ctrl-alt-e"
    };
    let width = opened.panel.read_with(cx, |panel, _| panel.tabs.width);
    assert!(!opened.panel.read_with(cx, |panel, _| panel.is_open()));
    opened.press(shortcut, cx);
    assert!(
        opened
            .panel
            .read_with(cx, |panel, _| { panel.is_open() && panel.tabs.maximized })
    );
    opened.press(shortcut, cx);
    assert!(opened.panel.read_with(cx, |panel, _| {
        panel.is_open() && !panel.tabs.maximized && panel.tabs.width == width
    }));
}

#[gpui_kit::test]
fn the_empty_panel_opens_a_surface_by_its_key(cx: &mut TestAppContext) {
    let opened = open_panel(None, files, cx);
    cx.update_window(opened.window, |_, window, cx| {
        opened
            .panel
            .update(cx, |panel, cx| panel.toggle(window, cx));
    })
    .unwrap();
    opened.draw(cx);
    opened.press("d", cx);
    assert_eq!(opened.open_tabs(cx), [PanelTab::Changes]);
}

#[gpui_kit::test]
fn a_folder_is_read_when_it_is_opened(cx: &mut TestAppContext) {
    let opened = open_panel(None, files, cx);
    opened.show(PanelTab::Files, cx);
    assert_eq!(
        opened.server.asked("projects.listEntries"),
        [json!({"cwd": "/work"})]
    );
    cx.update_window(opened.window, |_, window, cx| window.focus_next(cx))
        .unwrap();
    let explorer = opened
        .panel
        .read_with(cx, |panel, _| panel.files.clone().unwrap())
        .downcast::<files::FileExplorer>()
        .unwrap();
    explorer.update(cx, |explorer, cx| explorer.activate(0, cx));
    opened.draw(cx);
    assert_eq!(
        opened.server.asked("projects.listEntries").last(),
        Some(&json!({"cwd": "/work", "directoryPath": "src"}))
    );
    // The file inside opens in a tab of its own.
    explorer.update(cx, |explorer, cx| explorer.activate(1, cx));
    opened.draw(cx);
    let path = "src/main.rs".to_owned();
    assert_eq!(
        opened.open_tabs(cx),
        [PanelTab::Files, PanelTab::File { path, line: None }]
    );
    assert_eq!(
        opened.server.asked("projects.readFile"),
        [json!({"cwd": "/work", "relativePath": "src/main.rs"})]
    );
}

#[gpui_kit::test]
fn a_comment_on_a_line_goes_to_the_message_box(cx: &mut TestAppContext) {
    let opened = open_panel(None, files, cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&sent);
    let _listen = cx.update(|cx| {
        cx.subscribe(&opened.context, move |_, event, _| {
            if let ThreadEvent::InsertText(text) = event {
                seen.lock().unwrap().push(text.clone());
            }
        })
    });
    opened.show(PanelTab::Changes, cx);
    let panel = opened
        .panel
        .read_with(cx, |panel, _| panel.changes.clone().unwrap())
        .downcast::<diff::DiffPanel>()
        .unwrap();
    let view = panel.read_with(cx, |panel, _| panel.view().clone());
    cx.update_window(opened.window, |_, window, cx| {
        let focus = view.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    })
    .unwrap();
    // The file starts folded: open it, then go to the added line and comment on it.
    opened.press("down enter down down down enter", cx);
    cx.simulate_input(opened.window, "Why?");
    opened.press("ctrl-enter", cx);
    let sent = sent.lock().unwrap();
    if !cfg!(target_os = "macos") {
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("rangeLabel=\"+2\""), "{}", sent[0]);
        assert!(sent[0].contains("sectionId=\"branch\""), "{}", sent[0]);
        assert!(sent[0].contains("\nWhy?\n"), "{}", sent[0]);
    }
}

#[gpui_kit::test]
fn selecting_diff_rows_copies_code_without_markers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let patch = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,4 @@\n one\n-two\n+two changed\n+three\n four\n";
    let document = Arc::new(diff::patch::Document::read(vec![
        diff::patch::tests::section(patch),
    ]));
    let options = diff::view::DiffOptions {
        split: false,
        wrap: true,
        hide_tests: false,
        collapsed: false,
    };
    let window = cx.add_window(|_, cx| diff::view::DiffView::new(options, cx));
    let view = window.root(cx).unwrap();
    view.update(cx, |view, cx| view.set_document(document, cx));
    let draw = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    draw(cx);
    let bounds = |row, cx: &TestAppContext| {
        view.read_with(cx, |view, _| {
            view.row_bounds(row).expect("the row is drawn")
        })
    };
    let first = bounds(1, cx);
    let last = bounds(4, cx);
    let from = first.center();
    let to = last.center();
    let mut at = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    at.simulate_mouse_down(
        from,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    at.simulate_mouse_move(
        to,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    at.simulate_mouse_up(
        to,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    draw(cx);
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
    cx.simulate_keystrokes(window.into(), copy);
    let selected = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(selected.as_deref(), Some("one\ntwo\ntwo changed\nthree"));
}

#[gpui_kit::test]
fn selecting_diff_rows_keeps_them_after_scrolling_away(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let added: String = (0..200).map(|line| format!("+line {line}\n")).collect();
    let patch =
        format!("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -0,0 +1,200 @@\n{added}");
    let document = Arc::new(diff::patch::Document::read(vec![
        diff::patch::tests::section(&patch),
    ]));
    let options = diff::view::DiffOptions {
        split: false,
        wrap: true,
        hide_tests: false,
        collapsed: false,
    };
    let window = cx.add_window(|_, cx| diff::view::DiffView::new(options, cx));
    let view = window.root(cx).unwrap();
    view.update(cx, |view, cx| view.set_document(document, cx));
    let draw = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    draw(cx);
    let bounds = |row, cx: &TestAppContext| {
        view.read_with(cx, |view, _| {
            view.row_bounds(row).expect("the row is drawn")
        })
    };
    let first = bounds(1, cx);
    let last = bounds(3, cx);
    let from = first.center();
    let to = last.center();
    let mut at = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    at.simulate_mouse_down(
        from,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    at.simulate_mouse_move(
        to,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    at.simulate_mouse_up(
        to,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::default(),
    );
    view.update(cx, |view, cx| view.scroll_to_row(150, cx));
    draw(cx);
    assert!(
        view.read_with(cx, |view, _| view.row_bounds(1).is_none()),
        "the selected rows scrolled away"
    );
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
    cx.simulate_keystrokes(window.into(), copy);
    let selected = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(selected.as_deref(), Some("line 0\nline 1\nline 2"));
}

#[gpui_kit::test]
fn a_long_diff_keeps_its_place_when_it_is_read_again(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let patch = |from: usize| {
        let added: String = (0..50_000)
            .map(|line| format!("+line {}\n", from + line))
            .collect();
        let first = diff::patch::tests::edit("a.rs", "x");
        format!(
            "{first}diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -0,0 +1,50000 @@\n{added}"
        )
    };
    let read = |patch: String| {
        Arc::new(diff::patch::Document::read(vec![
            diff::patch::tests::section(&patch),
        ]))
    };
    let options = diff::view::DiffOptions {
        split: false,
        wrap: true,
        hide_tests: false,
        collapsed: false,
    };
    let window = cx.add_window(|_, cx| diff::view::DiffView::new(options, cx));
    let view = window.root(cx).unwrap();
    let draw = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    view.update(cx, |view, cx| view.set_document(read(patch(0)), cx));
    draw(cx);
    view.update(cx, |view, cx| view.reveal("b.rs", cx));
    draw(cx);
    let top = view.read_with(cx, |view, _| view.top_row());
    assert!(top > 0);
    // A newer version of the same files keeps the place.
    view.update(cx, |view, cx| view.refresh_document(read(patch(1)), cx));
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.top_row()), top);
}

#[gpui_kit::test]
fn the_diff_is_read_again_when_its_tab_comes_back(cx: &mut TestAppContext) {
    fn preview(method: &str, _: &Value) -> Result<Value, RpcError> {
        match method {
            "review.getDiffPreview" => Ok(json!({"sources": []})),
            _ => Err(RpcError::Interrupted),
        }
    }
    let opened = open_panel(None, preview, cx);
    opened.show(PanelTab::Changes, cx);
    let asked = opened.server.asked("review.getDiffPreview").len();
    assert_eq!(asked, 1);
    opened.show(PanelTab::Files, cx);
    opened.show(PanelTab::Changes, cx);
    assert_eq!(opened.server.asked("review.getDiffPreview").len(), 2);
}

//! What the pages ask the server: a page asks when it opens, not when it is drawn again or when
//! something else of the server changes.

use core::prelude::v1::test;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use gpui_kit::test::TestWindowExt as _;
use ortres_client::connection::{RpcError, RpcStream};
use ortres_client::store::{Row, ShellSnapshot, ShellState, ShellStatus};
use serde_json::json;

use super::sidebar::menu::Pick;
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::screens::thread::composer;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;
type Counts = BTreeMap<String, usize>;

struct Counting {
    asked: Mutex<Counts>,
    answers: bool,
    config: Arc<Value>,
    shell: Arc<ShellState>,
}

impl EnvironmentTransport for Counting {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        Some(Arc::clone(&self.shell))
    }
    fn call(&self, method: String, _: Value) -> Reply<Value> {
        *self.asked.lock().unwrap().entry(method).or_default() += 1;
        let answer = if self.answers {
            Ok(json!({}))
        } else {
            Err(RpcError::Fail(json!({ "message": "Not now." })))
        };
        Box::pin(async move { answer })
    }
    fn subscribe(&self, method: String, _: Value) -> Reply<RpcStream> {
        *self.asked.lock().unwrap().entry(method).or_default() += 1;
        let answers = self.answers;
        Box::pin(async move {
            if answers {
                // A stream that is open and says nothing.
                std::future::pending::<()>().await;
            }
            Err(RpcError::Fail(json!({ "message": "Not now." })))
        })
    }
}

struct App {
    server: Arc<Counting>,
    window: AnyWindowHandle,
    shell: Entity<Shell>,
    _runtime: tokio::runtime::Runtime,
}

impl App {
    /// The app with one server that is connected twice, as its own and as a paired one.
    async fn open(answers: bool, cx: &mut TestAppContext) -> Self {
        let threads = [("t1", "Fix the login")];
        Self::open_on(&threads, answers, cx).await
    }

    async fn open_on(threads: &[(&str, &str)], answers: bool, cx: &mut TestAppContext) -> Self {
        let project = json!({ "id": "p1", "title": "Shop", "workspaceRoot": "/shop" });
        let threads = threads
            .iter()
            .map(|(id, title)| Row::from(json!({ "id": id, "projectId": "p1", "title": title })))
            .collect();
        let server = Arc::new(Counting {
            asked: Mutex::default(),
            answers,
            config: Arc::new(json!({
                "environment": { "environmentId": "e1", "label": "Test" }, "settings": {},
            })),
            shell: Arc::new(ShellState {
                snapshot: Some(ShellSnapshot {
                    projects: Arc::new(vec![Row::from(project)]),
                    threads: Arc::new(threads),
                    ..ShellSnapshot::default()
                }),
                status: ShellStatus::Live,
                error: None,
            }),
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        data.add_transport("e1", server.clone(), None);
        let opening = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Live::with_data(Arc::new(data)));
            crate::open_app_window(cx)
        });
        let (window, shell) = opening.await.unwrap();
        Self {
            server,
            window,
            shell,
            _runtime: runtime,
        }
    }

    fn go(&self, path: &str, cx: &mut TestAppContext) {
        self.shell
            .update(cx, |shell, cx| shell.navigate_to_path(path, cx));
        self.pass(5, cx);
    }

    /// Lets the server change and the window draw, some times.
    fn pass(&self, times: usize, cx: &mut TestAppContext) {
        for _ in 0..times {
            cx.update(|cx| cx.update_global(|_: &mut Live, _| {}));
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
    }

    fn asked(&self) -> Counts {
        self.server.asked.lock().unwrap().clone()
    }

    fn count(&self, method: &str) -> usize {
        self.asked().get(method).copied().unwrap_or_default()
    }
}

/// A keystroke from GPUI's macOS backend has key `"3"` and no `key_char` for Cmd+Option+3,
/// because `parse_keystroke` uses the command layout; this walks the real shell key handler.
#[gpui_kit::test]
async fn usage_period_shortcuts_follow_macos_key_events(cx: &mut TestAppContext) {
    let app = App::open(true, cx).await;
    app.shell.update(cx, |shell, _| shell.is_mac = true);
    app.go("/usage", cx);
    let own = app
        .shell
        .read_with(cx, |shell, _| shell.focus_handle.clone());
    cx.update_window(app.window, |_, window, cx| window.focus(&own, cx))
        .unwrap();
    app.pass(2, cx);
    let window_days = |cx: &mut TestAppContext| {
        app.shell.update(cx, |shell, cx| {
            let page = shell
                .front()
                .expect("a page")
                .downcast::<crate::screens::usage::UsageScreen>()
                .expect("usage page");
            page.read(cx).model().window_days()
        })
    };
    cx.simulate_keystrokes(app.window, "cmd-shift-1");
    app.pass(1, cx);
    assert_eq!(window_days(cx), 1);
    // Cmd+Shift+3 is macOS's screenshot shortcut and must not change the period.
    cx.simulate_keystrokes(app.window, "cmd-shift-3");
    app.pass(1, cx);
    assert_eq!(window_days(cx), 1);
    cx.simulate_keystrokes(app.window, "cmd-alt-3");
    app.pass(1, cx);
    assert_eq!(window_days(cx), 30);
    cx.simulate_keystrokes(app.window, "cmd-alt-4");
    app.pass(1, cx);
    assert_eq!(window_days(cx), 90);
    cx.simulate_keystrokes(app.window, "cmd-shift-2");
    app.pass(1, cx);
    assert_eq!(window_days(cx), 7);
}

#[gpui_kit::test]
async fn a_sheet_and_the_page_under_it_do_not_ask_in_turns(cx: &mut TestAppContext) {
    const USAGE: &str = "server.getUsageSummary";
    let app = App::open(true, cx).await;
    for (under, method) in [
        ("/agents", "teamWorkspace.get"),
        ("/pull-requests", "pullRequests.list"),
    ] {
        app.go(under, cx);
        let (before, usage) = (app.count(method), app.count(USAGE));
        assert!(before > 0, "{under} asks nothing");
        app.go("/usage", cx);
        assert_eq!(app.count(USAGE), usage + 1, "over {under}");
        app.pass(10, cx);
        assert_eq!(app.count(USAGE), usage + 1, "over {under}");
        assert_eq!(app.count(method), before, "{under} under the sheet");
        app.shell.update(cx, |shell, cx| shell.close_modal(cx));
        app.pass(10, cx);
        assert_eq!(app.count(method), before, "{under} after the sheet");
    }
}

#[gpui_kit::test]
async fn the_file_picker_looks_in_the_project_of_a_new_thread(cx: &mut TestAppContext) {
    let app = App::open(true, cx).await;
    for (path, folder) in [
        ("/", Some("/shop")),
        ("/e1/t1", Some("/shop")),
        ("/agents", None),
    ] {
        app.go(path, cx);
        let shell = app.shell.clone();
        cx.update_window(app.window, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.toggle_search(SearchMode::Files, window, cx);
                let (screen, _) = shell.search.as_ref().unwrap();
                let target = screen.read(cx).model().target.clone();
                assert_eq!(target.map(|it| it.cwd).as_deref(), folder, "{path}");
                shell.toggle_search(SearchMode::Files, window, cx);
            });
        })
        .unwrap();
    }
}

/// The pages with a route of their own, and a thread.
fn routes() -> impl Iterator<Item = &'static str> {
    registry::SCREENS
        .iter()
        .filter(|screen| screen.implemented && screen.route != "*" && !screen.route.contains('<'))
        .map(|screen| screen.route)
        .chain(["/e1/t1"])
}

async fn none_asks_again(answers: bool, cx: &mut TestAppContext) {
    let app = App::open(answers, cx).await;
    let mut again = Vec::new();
    for route in routes() {
        app.go(route, cx);
        let before = app.asked();
        app.pass(5, cx);
        for (method, count) in app.asked() {
            let more = count - before.get(&method).copied().unwrap_or_default();
            if more > 0 {
                again.push(format!("{route} asked {method} {more} times more"));
            }
        }
    }
    assert!(again.is_empty(), "{again:#?}");
}

#[gpui_kit::test]
async fn an_open_page_asks_once_for_what_it_got(cx: &mut TestAppContext) {
    none_asks_again(true, cx).await;
}

#[gpui_kit::test]
async fn an_open_page_does_not_ask_at_once_for_what_failed(cx: &mut TestAppContext) {
    none_asks_again(false, cx).await;
}

#[gpui_kit::test]
async fn the_keyboard_comes_back_when_what_had_it_is_gone(cx: &mut TestAppContext) {
    let app = App::open(true, cx).await;
    app.go("/e1/t1", cx);
    let focus = |cx: &mut TestAppContext| {
        cx.update_window(app.window, |_, window, cx| window.focused(cx))
            .unwrap()
    };
    let own = app
        .shell
        .read_with(cx, |shell, _| shell.focus_handle.clone());
    let composer = focus(cx);
    assert!(composer.is_some() && composer.as_ref() != Some(&own));
    app.go("/agents", cx);
    assert_eq!(focus(cx), Some(own));
}

#[gpui_kit::test]
async fn putting_the_open_thread_away_moves_on_to_the_next_one(cx: &mut TestAppContext) {
    let threads = [("t1", "One"), ("t2", "Two"), ("t3", "Three")];
    let app = App::open_on(&threads, true, cx).await;
    let put_away = |ids: &[&str], pick: Pick, cx: &mut TestAppContext| {
        let shell = app.shell.clone();
        cx.update_window(app.window, |_, window, cx| {
            let theme = shell.read(cx).theme().clone();
            let sidebar = sidebar::shared(&theme, window, cx);
            sidebar.update(cx, |sidebar, cx| {
                sidebar.choose(ids);
                sidebar.pick(ids[0], pick, window, cx);
            });
        })
        .unwrap();
        app.pass(5, cx);
        app.shell
            .read_with(cx, |shell, _| shell.route().pathname().to_owned())
    };
    let snooze = Pick::Snooze {
        until_ms: 4_000_000_000_000,
    };
    app.go("/e1/t2", cx);
    // Another thread leaves the page as it is.
    assert_eq!(put_away(&["t1"], Pick::Settle, cx), "/e1/t2");
    let next = put_away(&["t2"], Pick::Settle, cx);
    assert!(next == "/e1/t1" || next == "/e1/t3", "{next}");
    // Threads put away together leave nothing to move on to.
    app.go("/e1/t2", cx);
    assert_eq!(put_away(&["t2", "t1", "t3"], snooze, cx), "/new");
}

#[gpui_kit::test]
async fn going_to_a_search_result_leads_to_its_row(cx: &mut TestAppContext) {
    use crate::ui::settings_target::wants;

    let app = App::open(true, cx).await;
    app.go("/settings/general#language", cx);
    assert!(cx.update(|cx| wants(&["language"], cx)));
    cx.update(|cx| crate::shell::replace("/settings/general#time-format", cx));
    app.pass(5, cx);
    assert!(cx.update(|cx| wants(&["time-format"], cx)));
    app.go("/settings/general", cx);
    assert!(!cx.update(|cx| wants(&["time-format"], cx)));
}

#[gpui_kit::test]
async fn typing_with_nothing_focused_goes_into_the_message_box(cx: &mut TestAppContext) {
    let app = App::open(true, cx).await;
    let own = app
        .shell
        .read_with(cx, |shell, _| shell.focus_handle.clone());
    cx.update_window(app.window, |_, window, cx| window.focus(&own, cx))
        .unwrap();
    app.pass(2, cx);
    cx.simulate_keystrokes(app.window, "hi");
    app.pass(2, cx);
    let text = cx
        .update_window(app.window, |_, window, cx| {
            let page = app.shell.read(cx).front().unwrap();
            let page = page.downcast::<ThreadPage>().ok().unwrap();
            let context = page.read(cx).context().clone();
            let composer = composer::state::for_context(&context, window, cx);
            composer.read_with(cx, |composer, cx| {
                composer
                    .active_draft()
                    .map(|draft| draft.text(cx).to_string())
                    .unwrap_or_default()
            })
        })
        .unwrap();
    assert_eq!(text, "hi");
    let focused = cx
        .update_window(app.window, |_, window, cx| window.focused(cx))
        .unwrap();
    assert!(focused.is_some() && focused.as_ref() != Some(&own));
}

#[gpui_kit::test]
async fn new_thread_opens_where_the_unsent_message_was_written(cx: &mut TestAppContext) {
    let app = App::open(true, cx).await;
    cx.update(|cx| {
        let preferred = ("defaultThreadEnvironmentId", "e1".into());
        crate::live::save_preferences(cx, &[preferred]).unwrap();
    });
    let new_thread = |cx: &mut TestAppContext| {
        app.go("/settings", cx);
        app.go("/new", cx);
        app.shell
            .read_with(cx, |shell, _| shell.route().query("project"))
    };
    assert_eq!(new_thread(cx).as_deref(), Some("p1"));
    cx.update_window(app.window, |_, window, cx| {
        let page = app.shell.read(cx).front().unwrap();
        let page = page.downcast::<ThreadPage>().ok().unwrap();
        let context = page.read(cx).context().clone();
        let composer = composer::state::for_context(&context, window, cx);
        composer::recorded::write(&composer, "a thought", window, cx);
    })
    .unwrap();
    app.pass(2, cx);
    assert!(cx.update(|cx| kept_place(app.window, cx).is_some()));
    // The address leaves the place to the page, which puts the message where it was.
    assert_eq!(new_thread(cx), None);
}

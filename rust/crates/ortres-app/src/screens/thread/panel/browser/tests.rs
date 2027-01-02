use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use core::prelude::v1::test;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _,
    Render, Styled as _, TestAppContext, Window, div,
};
use ortres_client::connection::{
    ConnectionStatus, Controller, PageDialog, PreviewControl, PreviewEvent, RpcError, RpcStream,
};
use ortres_client::store::{Row, ShellSnapshot, ShellState, ShellStatus};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::history;
use super::keys::DomKey;
use super::model::{self, Nav, Sessions};
use super::recorded::{loaded, session};
use super::view::{BrowserView, Wire};
use super::{open_link, open_terminal_link};
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::{self, Live};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::shell::route::Route;
use crate::theme::{Theme, apply_to_gpui_kit};
use crate::ui::InputField;
use crate::ui::input::input_state;

/// The streams a view opened and what it said to them.
#[derive(Clone, Default)]
struct Server {
    sent: Rc<RefCell<Vec<Value>>>,
    acks: Rc<Cell<usize>>,
    closed: Rc<Cell<usize>>,
    opened: Rc<RefCell<Vec<mpsc::UnboundedSender<PreviewEvent>>>>,
}

struct Recorded(Server);

impl Wire for Recorded {
    fn send(&self, input: &Value) {
        self.0.sent.borrow_mut().push(input.clone());
    }

    fn ack(&self) {
        self.0.acks.set(self.0.acks.get() + 1);
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.0.closed.set(self.0.closed.get() + 1);
    }
}

impl Server {
    fn emit(&self, event: PreviewEvent) {
        let opened = self.opened.borrow();
        opened.last().unwrap().send(event).unwrap();
    }
}

fn open(
    cx: &mut TestAppContext,
) -> (
    Server,
    gpui_kit::Entity<BrowserView>,
    gpui_kit::AnyWindowHandle,
) {
    cx.update(gpui_kit::init);
    cx.update(|cx| apply_to_gpui_kit(&Theme::light(), cx));
    let window = cx.add_window(|window, cx| BrowserView::new("thread".to_owned(), window, cx));
    let view = window.root(cx).unwrap();
    let server = shown(&view, cx);
    (server, view, window.into())
}

/// Gives the view a page whose stream is the returned server.
fn shown(view: &gpui_kit::Entity<BrowserView>, cx: &mut TestAppContext) -> Server {
    let server = Server::default();
    let streams = server.clone();
    view.update(cx, |view, cx| {
        view.recorded = true;
        view.size = Some((4096, 4096));
        view.set_connect(Box::new(move |_, _| {
            let (sender, receiver) = mpsc::unbounded_channel();
            streams.opened.borrow_mut().push(sender);
            Some((Box::new(Recorded(streams.clone())), receiver))
        }));
        view.sessions.put(&loaded());
        view.set_shown(true, cx);
    });
    cx.run_until_parked();
    server
}

#[gpui_kit::test]
fn a_hidden_tab_has_no_stream(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    assert_eq!(server.opened.borrow().len(), 1);
    assert_eq!(server.closed.get(), 0);
    view.update(cx, |view, cx| view.set_shown(false, cx));
    cx.run_until_parked();
    assert_eq!(server.closed.get(), 1);
    view.update(cx, |view, cx| view.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(server.opened.borrow().len(), 2);
}

#[gpui_kit::test]
fn each_frame_is_asked_for_after_the_last_one_is_shown(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    server.emit(PreviewEvent::Frame(include_bytes!("small.jpg").to_vec()));
    cx.run_until_parked();
    assert_eq!(server.acks.get(), 1);
    let size = view.read_with(cx, |view, _| view.frame_size());
    assert_eq!(size, Some((80., 40.)));
    server.emit(PreviewEvent::Frame(include_bytes!("fixture.jpg").to_vec()));
    cx.run_until_parked();
    let size = view.read_with(cx, |view, _| view.frame_size());
    assert_eq!(size, Some((800., 600.)));
    // A frame that cannot be read is still answered, or the stream would stand still.
    server.emit(PreviewEvent::Frame(vec![0]));
    cx.run_until_parked();
    assert_eq!(server.acks.get(), 3);
}

#[gpui_kit::test]
fn input_goes_out_only_with_control(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    let control = |controller| {
        PreviewEvent::Control(PreviewControl {
            can_operate: true,
            controller,
            dialog: None,
        })
    };
    server.emit(control(Controller::Agent));
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.navigate("http://a.test/".to_owned(), cx)
    });
    assert_eq!(*server.sent.borrow(), Vec::<Value>::new());
    server.emit(control(Controller::You));
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.navigate("http://a.test/".to_owned(), cx)
    });
    assert_eq!(
        server.sent.borrow().last(),
        Some(&json!({ "type": "navigate", "url": "http://a.test/" }))
    );
}

#[gpui_kit::test]
fn composed_text_is_sent_once_on_commit(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    let (server, view, window) = open(cx);
    emit_box(&server, None);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.replace_and_mark_text_in_range(None, "にほん", Some(0..3), window, cx);
            assert_eq!(view.composing.as_deref(), Some("にほん"));
            assert_eq!(view.marked_text_range(window, cx), Some(0..3));
        });
    })
    .unwrap();
    // The view also tells the page its size.
    let typed = || -> Vec<Value> {
        let sent = server.sent.borrow();
        let typed = sent.iter().filter(|input| input["type"] == "text");
        typed.cloned().collect()
    };
    assert!(typed().is_empty());
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.replace_text_in_range(Some(0..3), "にほん", window, cx);
            assert_eq!(view.composing, None);
            assert_eq!(view.marked_text_range(window, cx), None);
        });
    })
    .unwrap();
    assert_eq!(typed(), [json!({ "type": "text", "text": "にほん" })]);
}

#[gpui_kit::test]
fn a_closed_page_ends_its_stream(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    server.emit(PreviewEvent::Gone);
    cx.run_until_parked();
    assert_eq!(server.closed.get(), 1);
    assert!(view.read_with(cx, |view, _| view.sessions.active().is_none()));
}

fn event(kind: &str, revision: u64, snapshot: Value) -> Value {
    json!({
        "type": kind,
        "threadId": "thread",
        "tabId": snapshot["tabId"],
        "serverEpoch": "one",
        "revision": revision,
        "snapshot": snapshot,
    })
}

#[test]
fn sessions_follow_the_server_in_order() {
    let mut sessions = Sessions::default();
    sessions.list(&json!({ "sessions": [loaded()], "serverEpoch": "one", "revision": 3 }));
    let mut other = loaded();
    other["tabId"] = "popup".into();
    sessions.apply(&event("navigated", 4, other.clone()), "thread");
    assert_eq!(sessions.active().unwrap().tab_id, "tab");
    sessions.apply(&event("opened", 5, other), "thread");
    assert_eq!(sessions.active().unwrap().tab_id, "popup");
    // Older news and another thread's news change nothing.
    let failed = json!({
        "type": "failed", "threadId": "thread", "tabId": "popup", "serverEpoch": "one",
        "revision": 4, "url": "http://a.test/", "code": -2, "description": "",
    });
    sessions.apply(&failed, "thread");
    sessions.apply(&event("closed", 6, loaded()), "elsewhere");
    assert!(matches!(sessions.active().unwrap().nav, Nav::Loaded { .. }));
    sessions.apply(
        &event("closed", 6, session(json!({ "_tag": "Idle" }))),
        "thread",
    );
    assert_eq!(sessions.active().unwrap().tab_id, "popup");
}

#[test]
fn maps_a_point_onto_the_page_drawn_whole_and_centred() {
    let stage = (100., 50., 400., 400.);
    let point = |x, y, clamp| model::page_point((x, y), stage, (800., 400.), (1600., 800.), clamp);
    // The picture is 400 by 200, with 100 above and below.
    assert_eq!(point(100., 150., false), Some((0., 0.)));
    assert_eq!(point(300., 250., false), Some((800., 400.)));
    assert_eq!(point(300., 100., false), None);
    assert_eq!(point(300., 100., true), Some((800., 0.)));
}

#[test]
fn lists_local_servers_by_port() {
    let servers = model::local_servers(
        &json!({ "servers": [
        { "host": "localhost", "port": 8080, "url": "http://localhost:8080", "processName": null },
        { "host": "localhost", "port": 5173, "url": "http://localhost:5173", "processName": "vite" },
    ] }),
        &[],
    );
    let rows: Vec<_> = servers
        .iter()
        .map(|server| (server.title.as_str(), server.address.as_str()))
        .collect();
    assert_eq!(
        rows,
        [("vite", "localhost:5173"), ("Listening", "localhost:8080")]
    );
}

#[test]
fn zoom_steps_stop_at_the_ends() {
    assert_eq!(model::step_zoom(1., true), 1.1);
    assert_eq!(model::step_zoom(1., false), 0.9);
    assert_eq!(model::step_zoom(5., true), 5.);
    assert_eq!(model::step_zoom(0.25, false), 0.25);
    assert_eq!(
        model::host_of("http://user@localhost:5173/a?b"),
        "localhost:5173"
    );
}

#[test]
fn names_keys_as_the_dom_does() {
    let read = |name, typed| {
        let key = DomKey::read(name, typed);
        (key.key.clone(), key.code.clone(), key.key_code)
    };
    let expected = |key: &str, code: &str, key_code| (key.to_owned(), code.to_owned(), key_code);
    assert_eq!(read("a", Some("A")), expected("A", "KeyA", Some(65)));
    assert_eq!(read("1", Some("!")), expected("!", "Digit1", Some(49)));
    assert_eq!(
        read("left", None),
        expected("ArrowLeft", "ArrowLeft", Some(37))
    );
    assert_eq!(DomKey::read("enter", None).text(false), Some("\r"));
    assert_eq!(DomKey::read("space", None).text(false), Some(" "));
    assert_eq!(DomKey::read("c", None).text(true), None);
}

#[test]
fn a_scripts_address_comes_first_and_is_opened_as_written() {
    let configured = model::bounded_urls(
        [
            "http://localhost:8080/admin",
            "https://example.com",
            "ftp://localhost",
        ]
        .into_iter(),
    );
    assert_eq!(configured, ["http://localhost:8080/admin"]);
    let list = json!({ "configuredUrlProbing": false, "servers": [
        { "host": "localhost", "port": 5173, "url": "http://localhost:5173", "processName": "vite" },
        { "host": "127.0.0.1", "port": 8080, "url": "http://127.0.0.1:8080", "processName": "api" },
    ] });
    let servers = model::local_servers(&list, &configured);
    let urls: Vec<_> = servers.iter().map(|server| server.url.as_str()).collect();
    assert_eq!(
        urls,
        ["http://localhost:8080/admin", "http://localhost:5173"]
    );
}

#[test]
fn keeps_one_visit_for_an_address_without_its_password() {
    let mut visits = Vec::new();
    history::record(&mut visits, "http://user:secret@localhost:5173/cart", 1);
    history::record(&mut visits, "https://example.com/", 2);
    assert!(history::name(
        &mut visits,
        "http://127.0.0.1:5173/cart",
        " Cart "
    ));
    history::record(&mut visits, "http://127.0.0.1:5173/cart", 3);
    let kept: Vec<_> = visits
        .iter()
        .map(|visit| (history::label(&visit.url), visit.title.as_deref(), visit.at))
        .collect();
    assert_eq!(
        kept,
        [
            ("127.0.0.1:5173/cart".to_owned(), Some("Cart"), 3),
            ("example.com".to_owned(), None, 2),
        ]
    );
    assert!(!format!("{visits:?}").contains("secret"));
    let stored = history::write(None, "project", &visits);
    assert_eq!(history::read(Some(&stored), "project"), visits);
}

#[test]
fn an_agents_page_is_shown_once_for_each_request() {
    let event = |kind: &str, request: &str, reveal: bool| {
        json!({
            "type": kind, "threadId": "thread", "tabId": "tab", "revision": 1,
            "snapshot": {
                "tabId": "tab", "runtime": "server", "reveal": reveal,
                "revealRequest": { "id": request }, "updatedAt": "2026-01-01T00:00:00.000Z",
            },
        })
    };
    let mut sessions = model::Sessions::default();
    assert!(!sessions.reveals(&event("opened", "one", false), "thread"));
    assert!(!sessions.reveals(&event("opened", "one", true), "other"));
    assert!(sessions.reveals(&event("opened", "one", true), "thread"));
    sessions.apply(&event("opened", "one", true), "thread");
    assert!(!sessions.reveals(&event("navigated", "one", true), "thread"));
    assert!(sessions.reveals(&event("navigated", "two", true), "thread"));
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// A connected server that draws browser pages and has the thread `thread`.
struct Served {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    server_browser: bool,
}

impl Default for Served {
    fn default() -> Self {
        Self {
            calls: Arc::default(),
            server_browser: true,
        }
    }
}

impl EnvironmentTransport for Served {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(json!({
            "environment": { "capabilities": { "serverBrowser": self.server_browser } },
        })))
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        let project = json!({ "id": "p1", "title": "Shop", "workspaceRoot": "/shop" });
        let thread = json!({ "id": "thread", "projectId": "p1", "title": "Fix" });
        Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot {
                projects: Arc::new(vec![Row::from(project)]),
                threads: Arc::new(vec![Row::from(thread)]),
                ..ShellSnapshot::default()
            }),
            status: ShellStatus::Live,
            error: None,
        }))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({})) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

struct Linked {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    context: gpui_kit::Entity<ThreadContext>,
    _runtime: tokio::runtime::Runtime,
}

fn linked(target: &str, cx: &mut TestAppContext) -> Linked {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Served::default();
    let calls = server.calls.clone();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, Arc::new(server), None);
    let context = cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        live::save_preferences(cx, &[("browserLinkTarget", json!(target))]).unwrap();
        cx.new(|cx| ThreadContext::new(&Route::parse("/local/thread"), cx))
    });
    Linked {
        calls,
        context,
        _runtime: runtime,
    }
}

impl Linked {
    fn click(&self, url: &str, cx: &mut TestAppContext) -> Vec<(String, Value)> {
        cx.update(|cx| open_link(url, Some(&self.context), cx));
        cx.run_until_parked();
        std::mem::take(&mut self.calls.lock().unwrap())
    }
}

#[gpui_kit::test]
fn a_link_opens_where_the_setting_says(cx: &mut TestAppContext) {
    let app = linked("app", cx);
    let calls = app.click("https://example.com/a", cx);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "preview.open");
    assert_eq!(calls[0].1["threadId"], "thread");
    assert_eq!(calls[0].1["url"], "https://example.com/a");
    assert_eq!(calls[0].1["runtime"], "server");
    assert_eq!(cx.opened_url(), None);
    // Only web pages can be shown in the tab.
    assert!(app.click("mailto:a@example.com", cx).is_empty());
    assert_eq!(cx.opened_url().as_deref(), Some("mailto:a@example.com"));
}

#[gpui_kit::test]
fn the_system_browser_takes_links_by_default_and_with_the_modifier(cx: &mut TestAppContext) {
    let app = linked("system", cx);
    assert!(app.click("https://example.com/a", cx).is_empty());
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/a"));
    cx.update(|cx| live::save_preferences(cx, &[("browserLinkTarget", json!("app"))]).unwrap());
    let window = cx.add_empty_window();
    window.simulate_modifiers_change(Modifiers {
        platform: true,
        ..Modifiers::default()
    });
    window.update(|window, _| window.activate_window());
    assert!(app.click("https://example.com/b", cx).is_empty());
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/b"));
    // In a terminal that key is what follows the link at all.
    cx.update(|cx| open_terminal_link("https://example.com/c", "thread", cx));
    cx.run_until_parked();
    assert_eq!(
        app.calls.lock().unwrap()[0].1["url"],
        "https://example.com/c"
    );
}

#[gpui_kit::test]
fn a_remote_localhost_link_never_opens_on_this_computer(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Served::default();
    let calls = server.calls.clone();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport("remote", Arc::new(server), None);
    let context = cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        live::save_preferences(cx, &[("browserLinkTarget", json!("system"))]).unwrap();
        cx.new(|cx| ThreadContext::new(&Route::parse("/remote/thread"), cx))
    });
    cx.update(|cx| open_link("http://localhost:5173/", Some(&context), cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None);
    let calls = std::mem::take(&mut *calls.lock().unwrap());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "preview.open");
    assert_eq!(calls[0].1["url"], "http://localhost:5173/");
    // A public link from that thread still goes to the system browser.
    cx.update(|cx| open_link("https://example.com/a", Some(&context), cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/a"));
}

#[gpui_kit::test]
fn a_remote_localhost_link_is_not_opened_when_the_machine_cannot_browse(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Served {
        calls: Arc::default(),
        server_browser: false,
    };
    let calls = server.calls.clone();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport("remote", Arc::new(server), None);
    let context = cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        live::save_preferences(cx, &[("browserLinkTarget", json!("system"))]).unwrap();
        cx.new(|cx| ThreadContext::new(&Route::parse("/remote/thread"), cx))
    });
    cx.update(|cx| open_link("http://localhost:5173/", Some(&context), cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None);
    assert!(calls.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn a_page_opened_for_a_link_brings_the_browser_tab_forward(cx: &mut TestAppContext) {
    let app = linked("app", cx);
    cx.update(gpui_kit::init);
    cx.update(|cx| apply_to_gpui_kit(&Theme::light(), cx));
    let window = cx.add_window(|window, cx| BrowserView::new("thread".to_owned(), window, cx));
    let view = window.root(cx).unwrap();
    view.update(cx, |view, _| view.context = Some(app.context.downgrade()));
    let shown = Rc::new(Cell::new(0));
    let count = shown.clone();
    let _events = cx.update(|cx| {
        cx.subscribe(&app.context, move |_, event, _| {
            if matches!(event, ThreadEvent::OpenPanel(PanelTab::Browser)) {
                count.set(count.get() + 1);
            }
        })
    });
    app.click("https://example.com/a", cx);
    assert_eq!(shown.get(), 1);
}

#[gpui_kit::test]
fn what_lies_over_the_page_keeps_its_clicks_and_typing(cx: &mut TestAppContext) {
    let (server, _, window) = open(cx);
    server.emit(PreviewEvent::Control(PreviewControl {
        can_operate: true,
        controller: Controller::You,
        dialog: Some(PageDialog {
            prompts: true,
            message: "Your name?".to_owned(),
            default_value: String::new(),
        }),
    }));
    server.emit(PreviewEvent::Viewport {
        width: 800.,
        height: 600.,
    });
    server.emit(PreviewEvent::Frame(include_bytes!("fixture.jpg").to_vec()));
    cx.run_until_parked();
    server.sent.borrow_mut().clear();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("browser-prompt-field", cx);
        window.render_frame(cx);
        window.input("Ada", cx);
        window.render_frame(cx);
        window.click("browser-accept", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        *server.sent.borrow(),
        [json!({ "type": "dialog", "accept": true, "promptText": "Ada" })]
    );
}

#[gpui_kit::test]
fn the_apps_shortcuts_work_while_the_page_has_the_keyboard(cx: &mut TestAppContext) {
    let (server, _, window) = open(cx);
    server.emit(PreviewEvent::Control(PreviewControl {
        can_operate: true,
        controller: Controller::You,
        dialog: None,
    }));
    cx.run_until_parked();
    let heard = Rc::new(Cell::new(0));
    let count = heard.clone();
    let _keys = cx.update(|cx| {
        cx.observe_keystrokes(move |event, _, _| {
            if event.keystroke.key == "k" {
                count.set(count.get() + 1);
            }
        })
    });
    server.sent.borrow_mut().clear();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("browser-page", cx);
        window.press("cmd-k", cx);
        // A plain letter is the page's alone.
        window.press("k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(heard.get(), 1);
    let keys = server.sent.borrow();
    let downs = keys.iter().filter(|input| input["action"] == "down");
    assert_eq!(downs.filter(|input| input["type"] == "key").count(), 2);
}

/// A page with the keyboard, then a box of its own over it.
fn asks(prompts: bool, cx: &mut TestAppContext) -> (Server, gpui_kit::AnyWindowHandle) {
    let (server, _, window) = open(cx);
    server.emit(PreviewEvent::Viewport {
        width: 800.,
        height: 600.,
    });
    server.emit(PreviewEvent::Frame(include_bytes!("fixture.jpg").to_vec()));
    emit_box(&server, None);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("browser-page", cx);
    })
    .unwrap();
    emit_box(
        &server,
        Some(PageDialog {
            prompts,
            message: "Your name?".to_owned(),
            default_value: String::new(),
        }),
    );
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    server.sent.borrow_mut().clear();
    (server, window)
}

fn emit_box(server: &Server, dialog: Option<PageDialog>) {
    server.emit(PreviewEvent::Control(PreviewControl {
        can_operate: true,
        controller: Controller::You,
        dialog,
    }));
}

fn keys(window: gpui_kit::AnyWindowHandle, typed: &str, press: &str, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        if !typed.is_empty() {
            window.input(typed, cx);
            window.render_frame(cx);
        }
        window.press(press, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_prompt_takes_the_keyboard_and_gives_it_back(cx: &mut TestAppContext) {
    let (server, window) = asks(true, cx);
    keys(window, "Ada", "enter", cx);
    assert_eq!(
        *server.sent.borrow(),
        [json!({ "type": "dialog", "accept": true, "promptText": "Ada" })]
    );
    emit_box(&server, None);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    server.sent.borrow_mut().clear();
    keys(window, "", "a", cx);
    let sent = server.sent.borrow();
    assert_eq!(sent[0]["type"], "key");
    assert_eq!(sent[0]["key"], "a");
}

#[gpui_kit::test]
fn enter_accepts_a_box_of_the_page_and_escape_dismisses_it(cx: &mut TestAppContext) {
    let (server, window) = asks(false, cx);
    keys(window, "", "x", cx);
    keys(window, "", "enter", cx);
    keys(window, "", "escape", cx);
    assert_eq!(
        *server.sent.borrow(),
        [
            json!({ "type": "dialog", "accept": true }),
            json!({ "type": "dialog", "accept": false })
        ]
    );
}

#[gpui_kit::test]
fn escape_in_the_field_of_a_prompt_dismisses_it(cx: &mut TestAppContext) {
    let (server, window) = asks(true, cx);
    keys(window, "Ada", "escape", cx);
    assert_eq!(
        *server.sent.borrow(),
        [json!({ "type": "dialog", "accept": false })]
    );
}

/// One page of `preview.list` or `preview.open`.
fn page(tab: &str, profile: &str) -> Value {
    json!({
        "threadId": "t",
        "tabId": tab,
        "navStatus": { "_tag": "Success", "url": format!("http://{tab}.test/"), "title": tab },
        "profileId": profile,
        "runtime": "server",
        "updatedAt": tab,
    })
}

/// The thread's panel with the pages `a` and `b` of the given profile listed.
fn paged(
    profile: &str,
    cx: &mut TestAppContext,
) -> (crate::screens::thread::panel::tests::Opened, Server) {
    let app = crate::screens::thread::panel::tests::open_panel(
        None,
        |method, _| match method {
            "preview.open" => Ok(page("c", "default")),
            _ => Ok(Value::Null),
        },
        cx,
    );
    app.show(PanelTab::Browser, cx);
    let server = Server::default();
    let streams = server.clone();
    let view = app.panel.read_with(cx, |panel, _| panel.browser()).unwrap();
    view.update(cx, |view, cx| {
        view.recorded = true;
        view.set_connect(Box::new(move |_, _| {
            let (sender, receiver) = mpsc::unbounded_channel();
            streams.opened.borrow_mut().push(sender);
            Some((Box::new(Recorded(streams.clone())), receiver))
        }));
        view.sessions.list(&json!({
            "sessions": [page("a", profile), page("b", profile)],
            "serverEpoch": "one",
            "revision": 1,
        }));
        view.sync(cx);
    });
    app.draw(cx);
    app.draw(cx);
    (app, server)
}

fn page_tab(id: &str) -> PanelTab {
    PanelTab::Page { id: id.to_owned() }
}

fn asked(app: &crate::screens::thread::panel::tests::Opened, method: &str) -> Vec<Value> {
    let calls = app.server.calls.lock().unwrap();
    let calls = calls.iter().filter(|(asked, _)| asked == method);
    calls.map(|(_, payload)| payload.clone()).collect()
}

#[gpui_kit::test]
fn every_page_has_a_tab_and_only_the_one_in_front_streams(cx: &mut TestAppContext) {
    let (app, server) = paged("default", cx);
    let tabs = |cx: &mut TestAppContext| app.panel.read_with(cx, |panel, _| panel.tabs().to_vec());
    assert_eq!(tabs(cx), [page_tab("a"), page_tab("b")]);
    let title = app
        .panel
        .read_with(cx, |panel, cx| panel.tab_title(&page_tab("a"), cx));
    assert_eq!(title, "a");
    let (opened, closed) = (server.opened.borrow().len(), server.closed.get());
    assert_eq!(opened - closed, 1);
    app.panel.update(cx, |panel, cx| {
        panel.edit(|tabs| tabs.active = 0, cx);
    });
    app.draw(cx);
    assert_eq!(server.closed.get(), closed + 1);
    assert_eq!(server.opened.borrow().len(), opened + 1);
    // Closing a tab closes its page, and only that one.
    app.panel.update(cx, |panel, cx| {
        panel.edit(|tabs| tabs.close(1), cx);
    });
    app.draw(cx);
    let closed_pages = asked(&app, "preview.close");
    assert_eq!(closed_pages, [json!({ "threadId": "t", "tabId": "b" })]);
    assert_eq!(tabs(cx), [page_tab("a")]);
}

#[gpui_kit::test]
fn the_panels_list_opens_a_new_page_each_time(cx: &mut TestAppContext) {
    let (app, _) = paged("default", cx);
    cx.update_window(app.window, |_, window, cx| {
        app.panel
            .update(cx, |panel, cx| panel.add(PanelTab::Browser, window, cx));
    })
    .unwrap();
    app.draw(cx);
    let opened = asked(&app, "preview.open");
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0]["runtime"], "server");
    assert_eq!(opened[0].get("url"), None);
    app.panel.read_with(cx, |panel, _| {
        assert_eq!(panel.tabs.current(), Some(&page_tab("c")));
    });
}

#[gpui_kit::test]
fn an_incognito_visit_is_not_kept(cx: &mut TestAppContext) {
    for (profile, kept) in [("incognito", 0), ("default", 1)] {
        let (app, server) = paged(profile, cx);
        server.emit(PreviewEvent::Control(PreviewControl {
            can_operate: true,
            controller: Controller::You,
            dialog: None,
        }));
        app.draw(cx);
        let view = app.panel.read_with(cx, |panel, _| panel.browser()).unwrap();
        view.update(cx, |view, cx| {
            view.navigate("http://secret.test/".to_owned(), cx);
        });
        let visits = view.read_with(cx, |view, _| view.visits.len());
        assert_eq!(visits, kept, "{profile}");
    }
}

#[gpui_kit::test]
fn a_download_can_be_saved_until_it_was(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    server.emit(PreviewEvent::Download {
        id: "d".to_owned(),
        file_name: "report.csv".to_owned(),
    });
    cx.run_until_parked();
    // It stays when another page is looked at, and is still asked of its own.
    view.update(cx, |view, cx| view.select("other", cx));
    let download = view.read_with(cx, |view, _| view.downloads[0].clone());
    assert_eq!(download.tab_id, loaded()["tabId"].as_str().unwrap());
    view.update(cx, |view, cx| {
        view.keep_download(download.clone(), b"a,b".to_vec(), cx);
    });
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |view, _| view.downloads.len()), 1);
    let path = std::env::temp_dir().join(format!("ortres-download-{}", std::process::id()));
    let chosen = path.clone();
    view.update(cx, |view, cx| {
        view.keep_download(download, b"a,b".to_vec(), cx);
    });
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), b"a,b");
    std::fs::remove_file(path).unwrap();
    assert_eq!(view.read_with(cx, |view, _| view.downloads.len()), 0);
}

/// The page beside a field that is not the browser's, as the message box is.
struct Beside {
    field: gpui_kit::Entity<InputState>,
    view: gpui_kit::Entity<BrowserView>,
}

impl Render for Beside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("message")
                    .test_support()
                    .child(InputField::new("message-field", self.field.clone())),
            )
            .child(div().flex_1().child(self.view.clone()))
    }
}

#[gpui_kit::test]
fn a_box_leaves_the_keyboard_where_the_user_types(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| apply_to_gpui_kit(&Theme::light(), cx));
    let window = cx.add_window(|window, cx| Beside {
        field: input_state(window, cx, ""),
        view: cx.new(|cx| BrowserView::new("thread".to_owned(), window, cx)),
    });
    let (field, view) = window
        .update(cx, |beside, _, _| {
            (beside.field.clone(), beside.view.clone())
        })
        .unwrap();
    let server = shown(&view, cx);
    let window = gpui_kit::AnyWindowHandle::from(window);
    emit_box(&server, None);
    cx.run_until_parked();
    let draw = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    };
    let click = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    click("message", cx);
    emit_box(
        &server,
        Some(PageDialog {
            prompts: true,
            message: "Your name?".to_owned(),
            default_value: String::new(),
        }),
    );
    draw(cx);
    server.sent.borrow_mut().clear();
    keys(window, "half a message", "enter", cx);
    assert_eq!(*server.sent.borrow(), Vec::<Value>::new());
    let typed = field.read_with(cx, |field, _| field.value().to_string());
    assert_eq!(typed, "half a message");
    click("browser-prompt-field", cx);
    keys(window, "Ada", "enter", cx);
    assert_eq!(
        *server.sent.borrow(),
        [json!({ "type": "dialog", "accept": true, "promptText": "Ada" })]
    );
    emit_box(&server, None);
    draw(cx);
    keys(window, " mor", "e", cx);
    let typed = field.read_with(cx, |field, _| field.value().to_string());
    assert_eq!(typed, "half a message more");
}

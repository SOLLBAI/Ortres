use std::cell::{Cell, RefCell};
use std::rc::Rc;

use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use ortres_client::connection::{Controller, PreviewControl, PreviewEvent};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::history;
use super::keys::DomKey;
use super::model::{self, Nav, Sessions};
use super::recorded::{loaded, session};
use super::view::{BrowserView, Wire};
use crate::theme::{Theme, apply_to_gpui_kit};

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
        view.set_panel(true, true, cx);
    });
    cx.run_until_parked();
    (server, view, window.into())
}

#[gpui_kit::test]
fn a_hidden_tab_has_no_stream(cx: &mut TestAppContext) {
    let (server, view, _) = open(cx);
    assert_eq!(server.opened.borrow().len(), 1);
    assert_eq!(server.closed.get(), 0);
    view.update(cx, |view, cx| view.set_panel(true, false, cx));
    cx.run_until_parked();
    assert_eq!(server.closed.get(), 1);
    view.update(cx, |view, cx| view.set_panel(true, true, cx));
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

//! The browser tab on a recorded frame, for pictures and tests. No server is asked.

use gpui_kit::*;
use ortres_client::connection::{Controller, PreviewControl, PreviewEvent};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::model;
use super::view::{BrowserView, Connect, Wire};
use crate::screens::thread::page::{PanelTab, ThreadContext};
use crate::screens::thread::panel::PanelView;
use crate::shell::route::Route;

const FRAME: &[u8] = include_bytes!("fixture.jpg");

/// What the browser tab of a picture shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    Connected,
    Connecting,
    Failed,
    Empty,
}

/// A tab on the server as `preview.list` describes it.
pub fn session(nav: Value) -> Value {
    json!({
        "threadId": "thread",
        "tabId": "tab",
        "navStatus": nav,
        "canGoBack": true,
        "canGoForward": false,
        "viewport": { "_tag": "fill" },
        "runtime": "server",
        "profileId": "default",
        "updatedAt": "2026-01-01T00:00:00.000Z",
    })
}

pub fn loaded() -> Value {
    session(json!({ "_tag": "Success", "url": "http://localhost:5173/cart", "title": "Cart" }))
}

/// Keeps the recorded stream open and says nothing back.
struct Silent(#[allow(dead_code)] mpsc::UnboundedSender<PreviewEvent>);

impl Wire for Silent {
    fn send(&self, _: &Value) {}

    fn ack(&self) {}
}

fn replay(events: Vec<PreviewEvent>) -> Connect {
    Box::new(move |_, _| {
        let (sender, receiver) = mpsc::unbounded_channel();
        for event in events.clone() {
            let _ = sender.send(event);
        }
        Some((Box::new(Silent(sender)), receiver))
    })
}

fn connected() -> Vec<PreviewEvent> {
    vec![
        PreviewEvent::Connecting,
        PreviewEvent::Connected,
        PreviewEvent::Viewport {
            width: 800.,
            height: 600.,
        },
        PreviewEvent::Control(PreviewControl {
            can_operate: true,
            controller: Controller::You,
            dialog: None,
        }),
        PreviewEvent::Frame(FRAME.to_vec()),
    ]
}

impl BrowserView {
    fn show_recorded(&mut self, scene: Scene, cx: &mut Context<Self>) {
        self.recorded = true;
        // Larger than any picture of it, so the stream does not start over while it is drawn.
        self.size = Some((4096, 4096));
        let events = match scene {
            Scene::Connected => connected(),
            _ => vec![PreviewEvent::Connecting],
        };
        self.set_connect(replay(events));
        let snapshot = match scene {
            Scene::Connected | Scene::Connecting => loaded(),
            Scene::Failed => session(json!({
                "_tag": "LoadFailed",
                "url": "http://localhost:5173/cart",
                "title": "",
                "code": -102,
                "description": "ERR_CONNECTION_REFUSED",
            })),
            Scene::Empty => {
                self.servers = model::local_servers(&json!({ "servers": [
                    { "host": "localhost", "port": 5173, "url": "http://localhost:5173",
                      "processName": "vite" },
                    { "host": "localhost", "port": 8080, "url": "http://localhost:8080",
                      "processName": null },
                ] }));
                return;
            }
        };
        self.sessions.put(&snapshot);
    }
}

/// The panel at the right of an empty chat.
struct Stage(Entity<PanelView>);

impl Render for Stage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .justify_end()
            .bg(crate::theme::Theme::installed(cx).colors.background)
            .child(self.0.clone())
    }
}

pub fn panel(scene: Scene, window: &mut Window, cx: &mut App) -> AnyView {
    let context = cx.new(|cx| ThreadContext::new(&Route::parse("/recorded/thread"), cx));
    let panel = cx.new(|cx| PanelView::new(context, window, cx));
    panel.update(cx, |panel, cx| {
        for (_, view) in &panel.others {
            if let Ok(browser) = view.clone().downcast::<BrowserView>() {
                browser.update(cx, |browser, cx| browser.show_recorded(scene, cx));
            }
        }
        panel.tabs.open = true;
        panel.tabs.show(PanelTab::Browser);
        panel.sync_streams(cx);
    });
    cx.new(|_| Stage(panel)).into()
}

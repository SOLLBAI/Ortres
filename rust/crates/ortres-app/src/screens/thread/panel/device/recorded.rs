//! The device tab on a recorded frame, for pictures and tests. No server is asked.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::{DeviceEvent, Orientation, ScreenConfig};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::view::{Connect, DeviceView, Settings, Source, Wire};
use crate::screens::thread::page::{PanelTab, ThreadContext};
use crate::screens::thread::panel::PanelView;
use crate::shell::route::Route;

const FRAME: &[u8] = include_bytes!("fixture.jpg");

/// What the device tab of a picture shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    Connected,
    Connecting,
    Failed,
    List,
    Setup,
}

/// A `DeviceServiceState` with one simulator.
pub fn state(onboarded: bool, open: bool) -> Value {
    let sessions = if open {
        json!([{ "threadId": "thread", "hostId": "local", "deviceId": "phone",
                 "platform": "ios", "openedAt": "2026-01-01T00:00:00.000Z" }])
    } else {
        json!([])
    };
    json!({
        "hosts": [{
            "id": "local", "label": "This computer", "kind": "local",
            "hubInstalled": true, "agentDeviceInstalled": false,
            "platforms": [
                { "platform": "ios", "available": true },
                { "platform": "android", "available": true },
            ],
        }],
        "hostStatus": "ready",
        "hostStatuses": { "local": { "status": "ready" } },
        "devices": [
            { "hostId": "local", "id": "phone", "platform": "ios", "name": "iPhone 17",
              "version": "iOS 26.0", "booted": true, "physical": false },
            { "hostId": "local", "id": "pixel", "platform": "android", "name": "Pixel 10",
              "version": "Android 16", "booted": false, "physical": false },
        ],
        "sessions": sessions,
        "onboardingCompleted": onboarded,
        "agentAccessEnabled": false,
        "hubBasePath": "/api/device-hub",
        "revision": 1,
    })
}

/// Keeps the recorded stream open.
struct Silent {
    _frames: watch::Sender<Arc<Vec<u8>>>,
    _events: mpsc::UnboundedSender<DeviceEvent>,
}

impl Wire for Silent {
    fn send(&self, _: u8, _: &Value) {}
}

fn replay(frame: &'static [u8], events: Vec<DeviceEvent>) -> Connect {
    Box::new(move |_, _, _| {
        let (frames, newest) = watch::channel(Arc::new(frame.to_vec()));
        let (sender, receiver) = mpsc::unbounded_channel();
        for event in events.clone() {
            let _ = sender.send(event);
        }
        let wire = Silent {
            _frames: frames,
            _events: sender,
        };
        Some((Box::new(wire), Source::Jpeg(newest), receiver))
    })
}

impl DeviceView {
    fn show_recorded(&mut self, scene: Scene, cx: &mut Context<Self>) {
        self.recorded = true;
        self.settings = Settings {
            of: ("local".to_owned(), "phone".to_owned()),
            appearance: Some("light".to_owned()),
            text_size: Some("default".to_owned()),
            ..Settings::default()
        };
        let connected = vec![
            DeviceEvent::Screen(ScreenConfig {
                width: 390.,
                height: 844.,
                orientation: Orientation::Portrait,
                input_unavailable: false,
            }),
            DeviceEvent::Input {
                connected: true,
                detail: None,
            },
        ];
        self.set_connect(match scene {
            Scene::Connected => replay(FRAME, connected),
            Scene::Failed => replay(&[], vec![DeviceEvent::NoVideo]),
            _ => replay(&[], Vec::new()),
        });
        let open = !matches!(scene, Scene::List | Scene::Setup);
        self.set_state(&state(scene != Scene::Setup, open), cx);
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
        panel.tabs.open = true;
        panel.tabs.show(PanelTab::Device);
        panel.sync_streams(cx);
        for (_, view) in &panel.others {
            if let Ok(device) = view.clone().downcast::<DeviceView>() {
                device.update(cx, |device, cx| device.show_recorded(scene, cx));
            }
        }
    });
    cx.new(|_| Stage(panel)).into()
}

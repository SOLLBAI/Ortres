//! The device tab: the thread's simulators, their setup and the picture of the open one
//! (`DevicePanel.tsx`).

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::{
    AndroidStream, AndroidVideo, DeviceEvent, DeviceStream, DeviceStreamTarget, Frames,
    Orientation, ScreenConfig,
};
use ortres_shared::png::extract_png;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::browser::frame::Picture;
use super::super::browser::keys::DomKey;
use super::super::browser::wire;
use super::super::file::document::save_as;
use super::super::shared::{failure, is_connected, may, menu_button, message, tool_button};
use super::extras::Extras;
use super::model::{self, Device, State};
use super::strings;
use super::tools::Tools;
use super::turn::decode_held;
use super::video::{Drawn, Video};
use crate::data::{DataError, SETTINGS_WRITE};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner, Switch};

const TOUCH: u8 = 0x03;
const BUTTON: u8 = 0x04;
const KEY: u8 = 0x06;
const ORIENTATION: u8 = 0x07;
/// Two presses of Home this close open the app switcher.
const DOUBLE_PRESS: Duration = Duration::from_millis(400);
const CONTEXT: &str = "DeviceScreen";
/// An Android stream that has drawn nothing after this long has failed.
const FIRST_PICTURE: Duration = Duration::from_secs(15);

/// Marks that the keys of the device's screen are bound.
struct KeysBound;

impl Global for KeysBound {}

/// The way input goes back to a running stream.
pub trait Wire {
    /// A message of serve-sim's input socket.
    fn send(&self, tag: u8, payload: &Value);

    /// A message of serve-emu's socket.
    fn say(&self, _message: &Value) {}
}

impl Wire for DeviceStream {
    fn send(&self, tag: u8, payload: &Value) {
        DeviceStream::send(self, tag, payload);
    }
}

impl Wire for AndroidStream {
    fn send(&self, _: u8, _: &Value) {}

    fn say(&self, message: &Value) {
        AndroidStream::send(self, message);
    }
}

/// Where the picture comes from.
pub enum Source {
    /// The newest JPEG of an iOS Simulator.
    Jpeg(Frames),
    /// The H.264 packets of an Android device, in order.
    H264(mpsc::Receiver<AndroidVideo>),
}

pub type Stream = (Box<dyn Wire>, Source, mpsc::UnboundedReceiver<DeviceEvent>);

/// Opens a stream to an iOS (`true`) or Android device; `None` without a server.
pub type Connect = Box<dyn Fn(DeviceStreamTarget, bool, &App) -> Option<Stream>>;

fn connect_live(target: DeviceStreamTarget, ios: bool, cx: &App) -> Option<Stream> {
    let (session, runtime) = wire::server(cx)?;
    let http = session.http().clone();
    Some(if ios {
        let (stream, frames, events) = DeviceStream::start(http, target, &runtime);
        (Box::new(stream), Source::Jpeg(frames), events)
    } else {
        let (stream, packets, events) = AndroidStream::start(http, target, &runtime);
        (Box::new(stream), Source::H264(packets), events)
    })
}

struct Running {
    target: DeviceStreamTarget,
    wire: Box<dyn Wire>,
    _frames: Task<()>,
    _events: Task<()>,
    _patience: Option<Task<()>>,
}

/// What the running stream has said.
#[derive(Default)]
pub(super) struct Screen {
    pub(super) picture: Picture,
    /// The frame on screen, to draw again when the device turns.
    frame: Arc<Vec<u8>>,
    config: Option<ScreenConfig>,
    takes_input: bool,
    input_detail: Option<String>,
    failure: Option<String>,
    android: bool,
}

impl Screen {
    fn orientation(&self) -> Orientation {
        self.config
            .map_or_else(Default::default, |it| it.orientation)
    }
}

#[derive(Default)]
struct Touch {
    down: bool,
    moved: Option<Value>,
    flushing: bool,
}

/// The tab asks to be closed.
pub struct CloseTab;

impl EventEmitter<CloseTab> for DeviceView {}

/// The settings of a device that the rail changes (`DeviceSettings`).
#[derive(Default)]
pub struct Settings {
    pub(super) of: (String, String),
    pub(super) appearance: Option<String>,
    pub(super) text_size: Option<String>,
    /// Every setting as the server sent it.
    pub(super) all: Value,
    pub(super) foreground: Option<String>,
    pub(super) loaded: bool,
}

impl Settings {
    fn read(of: (String, String), detail: &Value) -> Self {
        let held = |key: &str| {
            let value = detail.get("settings")?.get(key)?.as_str()?;
            Some(value.to_owned())
        };
        Self {
            of,
            appearance: held("appearance"),
            text_size: held("textSize"),
            all: detail["settings"].clone(),
            foreground: detail["foregroundApp"]["id"].as_str().map(str::to_owned),
            loaded: true,
        }
    }
}

pub struct DeviceView {
    thread_id: String,
    /// Whether the panel holds the tab.
    present: bool,
    pub(super) shown: bool,
    /// Shows a recorded state and asks no server.
    pub(super) recorded: bool,
    pub(super) state: Option<State>,
    state_events: Option<Task<()>>,
    probed: bool,
    /// Whether `device.list` is on its way.
    listing: bool,
    connect: Connect,
    running: Option<Running>,
    pub(super) screen: Screen,
    pub(super) chosen: Option<(String, String)>,
    /// Whether a device that the thread opens is shown without being picked.
    follows: bool,
    pending: Option<Device>,
    pub(super) settings: Settings,
    /// Whether a setting is being changed.
    pub(super) acting: bool,
    /// The panel of device tools, while it is open.
    pub(super) tools: Option<Tools>,
    pub(super) extras: Extras,
    /// The width of the device's part of the tab, which decides where the tools go.
    body_width: Pixels,
    capturing: bool,
    pub(super) error: Option<String>,
    /// The setup step.
    step: usize,
    saving: Option<&'static str>,
    pub(super) stage: Bounds<Pixels>,
    touch: Touch,
    home_pressed: Option<Instant>,
    focus: FocusHandle,
    _live: Subscription,
}

impl DeviceView {
    pub fn new(thread_id: String, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| this.screen.picture.clear(cx))
            .detach();
        if !cx.has_global::<KeysBound>() {
            cx.set_global(KeysBound);
            // Tab belongs to the device while its screen has the focus.
            cx.bind_keys(
                ["tab", "shift-tab"].map(|keys| KeyBinding::new(keys, NoAction {}, Some(CONTEXT))),
            );
        }
        Self {
            thread_id,
            present: false,
            shown: false,
            recorded: false,
            state: None,
            state_events: None,
            probed: false,
            listing: false,
            connect: Box::new(connect_live),
            running: None,
            screen: Screen::default(),
            chosen: None,
            follows: true,
            pending: None,
            settings: Settings::default(),
            acting: false,
            tools: None,
            extras: Extras::default(),
            body_width: Pixels::default(),
            capturing: false,
            error: None,
            step: 0,
            saving: None,
            stage: Bounds::default(),
            touch: Touch::default(),
            home_pressed: None,
            focus: cx.focus_handle(),
            _live: cx.observe_global::<Live>(|this, cx| this.sync(cx)),
        }
    }

    #[cfg(any(test, feature = "shots"))]
    pub(super) fn set_connect(&mut self, connect: Connect) {
        self.connect = connect;
    }

    /// Whether the panel holds the tab, and whether the tab is the one that is looked at. Hiding
    /// it ends the stream; the device stays open on the server.
    pub fn set_panel(&mut self, present: bool, shown: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.present, present) && !present {
            // Opened again, the tab offers the list.
            self.chosen = None;
            self.follows = false;
        }
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.sync(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn frame_size(&self) -> Option<(f32, f32)> {
        self.screen.picture.size()
    }

    pub(super) fn sync(&mut self, cx: &mut Context<Self>) {
        if !self.shown {
            self.state_events = None;
            self.probed = false;
            self.stop(cx);
            self.sync_extras(cx);
            return;
        }
        if !self.recorded {
            if !is_connected(cx) {
                self.state_events = None;
                self.probed = false;
                cx.notify();
                return;
            }
            if self.state_events.is_none() {
                self.state_events = wire::follow(
                    "subscribeDeviceState",
                    json!({}),
                    |this: &mut Self, state, cx| this.set_state(&state, cx),
                    cx,
                );
            }
        }
        self.sync_stream(cx);
        self.sync_extras(cx);
        self.read_settings(cx);
        cx.notify();
    }

    /// Whether the server can run commands on the device's host.
    pub(super) fn runs_commands(&self, device: &Device) -> bool {
        let host = self.state.as_ref().and_then(|it| it.host(&device.host_id));
        host.is_some_and(|host| matches!(host.kind.as_str(), "local" | "ssh"))
    }

    fn read_settings(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.active().filter(|device| self.runs_commands(device)) else {
            return;
        };
        let of = (device.host_id.clone(), device.id.clone());
        if self.recorded || self.settings.of == of {
            return;
        }
        self.settings = Settings {
            of: of.clone(),
            ..Settings::default()
        };
        let payload = json!({ "hostId": device.host_id, "deviceId": device.id });
        live::call(cx, "device.detail", payload, move |this, result, cx| {
            this.take_settings(of, result, cx);
        });
    }

    /// Takes the answer of `device.detail` or `device.action`.
    fn take_settings(
        &mut self,
        of: (String, String),
        result: Result<Value, DataError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(detail) if self.settings.of == of => self.settings = Settings::read(of, &detail),
            Ok(_) => {}
            Err(error) => self.error = Some(failure(&error)),
        }
        cx.notify();
    }

    pub(super) fn act(&mut self, kind: &'static str, value: &str, cx: &mut Context<Self>) {
        self.run(json!({ "type": kind, "value": value }), None, cx);
    }

    /// Runs one `device.action`; `sent` is emptied once the server has taken it.
    pub(super) fn run(
        &mut self,
        mut action: Value,
        sent: Option<(Entity<InputState>, AnyWindowHandle)>,
        cx: &mut Context<Self>,
    ) {
        if self.acting {
            return;
        }
        let of = self.settings.of.clone();
        action["hostId"] = of.0.clone().into();
        action["deviceId"] = of.1.clone().into();
        self.acting = true;
        self.error = None;
        cx.notify();
        live::call(cx, "device.action", action, move |this, result, cx| {
            this.acting = false;
            if result.is_ok()
                && let Some((input, window)) = sent
            {
                let _ = window.update(cx, |_, window, cx| {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                });
            }
            this.take_settings(of, result, cx);
        });
    }

    /// Saves the simulator's screen as a PNG file.
    fn capture(&mut self, device: &Device, cx: &mut Context<Self>) {
        let target = DeviceStreamTarget {
            host_id: device.host_id.clone(),
            device_id: device.id.clone(),
        };
        let name = model::screenshot_name(&device.name, now_ms());
        self.capturing = true;
        self.error = None;
        cx.notify();
        wire::request(
            cx,
            |session| async move { session.http().device_screenshot(&target).await },
            move |this, answer, cx| {
                this.capturing = false;
                match answer {
                    Ok((status, body)) if (200..300).contains(&status) => {
                        match extract_png(&body) {
                            Some(png) => save_as(&name, Arc::new(png.to_vec()), cx),
                            None => this.error = Some(strings::SCREENSHOT_CUT.to_owned()),
                        }
                    }
                    Ok((status, _)) => {
                        this.error = Some(
                            strings::SCREENSHOT_STATUS.replace("{status}", &status.to_string()),
                        );
                    }
                    Err(_) => this.error = Some(strings::SCREENSHOT_FAILED.to_owned()),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn set_state(&mut self, state: &Value, cx: &mut Context<Self>) {
        let state = State::read(state);
        // Asking for the list starts the device hub.
        if !self.recorded && !self.probed && state.is_enabled() {
            self.probed = true;
            self.list(cx);
        }
        self.state = Some(state);
        self.sync(cx);
    }

    fn list(&mut self, cx: &mut Context<Self>) {
        self.listing = true;
        cx.notify();
        live::call(cx, "device.list", json!({}), |this, result, cx| {
            this.listing = false;
            if let Err(error) = result {
                this.error = Some(failure(&error));
            }
            cx.notify();
        });
    }

    /// The device this thread has open and the tab shows.
    pub(super) fn active(&self) -> Option<Device> {
        let state = self.state.as_ref()?;
        let (host_id, id) = self.chosen.clone().or_else(|| {
            self.follows
                .then(|| state.latest_session(&self.thread_id))?
        })?;
        state
            .has_session(&self.thread_id, &host_id, &id)
            .then(|| state.device(&host_id, &id).cloned())?
    }

    /// Why the app cannot show the picture of `device`.
    pub(super) fn undecodable(&self, device: &Device) -> Option<&'static str> {
        let simlock = self
            .state
            .as_ref()
            .and_then(|state| state.host(&device.host_id))
            .is_some_and(|host| host.kind == "simlock");
        simlock.then_some(strings::NO_DECODER)
    }

    fn sync_stream(&mut self, cx: &mut Context<Self>) {
        let target = self
            .active()
            .filter(|device| self.undecodable(device).is_none())
            .map(|device| {
                let target = DeviceStreamTarget {
                    host_id: device.host_id,
                    device_id: device.id,
                };
                (target, device.ios)
            });
        match (&self.running, target) {
            (Some(running), Some((target, _))) if running.target == target => {}
            (_, Some((target, ios))) => {
                if self.screen.failure.is_none() {
                    self.stop(cx);
                    self.start(target, ios, cx);
                }
            }
            (_, None) => self.stop(cx),
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        self.screen.picture.clear(cx);
        self.screen = Screen::default();
        self.touch = Touch::default();
    }

    fn start(&mut self, target: DeviceStreamTarget, ios: bool, cx: &mut Context<Self>) {
        let Some((wire, source, mut events)) = (self.connect)(target.clone(), ios, cx) else {
            return;
        };
        self.screen.android = !ios;
        let frames = match source {
            Source::Jpeg(mut frames) => cx.spawn(async move |this, cx| {
                // Frames that come while one decodes replace each other.
                loop {
                    let bytes = frames.borrow_and_update().clone();
                    if !bytes.is_empty() && Self::show(&this, bytes, cx).await.is_none() {
                        break;
                    }
                    if frames.changed().await.is_err() {
                        break;
                    }
                }
            }),
            Source::H264(packets) => {
                cx.spawn(async move |this, cx| Self::play(this, packets, cx).await)
            }
        };
        let patience = (!ios).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FIRST_PICTURE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.screen.picture.image().is_none() {
                        this.fail(strings::NO_VIDEO.to_owned(), cx);
                        cx.notify();
                    }
                });
            })
        });
        let events = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this.update(cx, |this, cx| this.apply(event, cx)).is_err() {
                    break;
                }
            }
        });
        self.running = Some(Running {
            target,
            wire,
            _frames: frames,
            _events: events,
            _patience: patience,
        });
    }

    /// Decodes an Android stream off the window's thread. The decoder lives only as long as this.
    async fn play(
        this: WeakEntity<Self>,
        mut packets: mpsc::Receiver<AndroidVideo>,
        cx: &mut AsyncApp,
    ) {
        let mut video = Video::default();
        while let Some(first) = packets.recv().await {
            let mut waiting = vec![first];
            while let Ok(next) = packets.try_recv() {
                waiting.push(next);
            }
            let Ok(renderer) = this.update(cx, |_, cx| cx.svg_renderer()) else {
                break;
            };
            let (back, drawn) = cx
                .background_executor()
                .spawn(async move {
                    let drawn = video.take(waiting, &renderer);
                    (video, drawn)
                })
                .await;
            video = back;
            if !matches!(this.update(cx, |this, cx| this.draw(drawn, cx)), Ok(true)) {
                break;
            }
        }
    }

    /// Whether the stream goes on.
    fn draw(&mut self, drawn: Drawn, cx: &mut Context<Self>) -> bool {
        if drawn.failed {
            self.fail(strings::CANNOT_RECEIVE.to_owned(), cx);
            cx.notify();
            return false;
        }
        if drawn.ask_key
            && let Some(running) = &self.running
        {
            running
                .wire
                .say(&json!({ "type": "reset-video", "ack": false }));
        }
        if let Some(image) = drawn.image {
            self.screen.picture.replace(image, cx);
            cx.notify();
        }
        true
    }

    /// Decodes a frame off the window's thread and puts it on screen.
    async fn show(this: &WeakEntity<Self>, bytes: Arc<Vec<u8>>, cx: &mut AsyncApp) -> Option<()> {
        let (renderer, orientation) = this
            .update(cx, |this, cx| {
                this.screen.frame = bytes.clone();
                (cx.svg_renderer(), this.screen.orientation())
            })
            .ok()?;
        let image = cx
            .background_executor()
            .spawn(async move { decode_held(bytes.to_vec(), orientation, renderer) })
            .await;
        this.update(cx, |this, cx| {
            if let Some(image) = image {
                this.screen.picture.replace(image, cx);
                cx.notify();
            }
        })
        .ok()
    }

    fn apply(&mut self, event: DeviceEvent, cx: &mut Context<Self>) {
        match event {
            DeviceEvent::Screen(config) => {
                let turned = self.screen.orientation() != config.orientation;
                self.screen.config = Some(config);
                if turned && !self.screen.frame.is_empty() {
                    let frame = self.screen.frame.clone();
                    cx.spawn(async move |this, cx| {
                        Self::show(&this, frame, cx).await;
                    })
                    .detach();
                }
            }
            DeviceEvent::Input { connected, detail } => {
                self.screen.takes_input = connected;
                self.screen.input_detail = detail;
                if !connected {
                    self.touch = Touch::default();
                }
            }
            DeviceEvent::LeaseEnded(reason) => {
                let reason = reason.unwrap_or_else(|| strings::ENDED.to_owned());
                self.fail(strings::LEASE_ENDED.replace("{reason}", &reason), cx);
            }
            DeviceEvent::NoVideo => self.fail(strings::NO_VIDEO.to_owned(), cx),
            DeviceEvent::VideoFailed => self.fail(strings::CANNOT_RECEIVE.to_owned(), cx),
            DeviceEvent::WebRtcOnly => self.fail(strings::NO_WEBRTC.to_owned(), cx),
        }
        cx.notify();
    }

    fn fail(&mut self, why: String, cx: &mut Context<Self>) {
        self.stop(cx);
        self.screen.failure = Some(why);
    }

    fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.screen.failure = None;
        self.running = None;
        self.sync(cx);
    }

    fn open(&mut self, device: Device, cx: &mut Context<Self>) {
        let payload = json!({
            "threadId": self.thread_id,
            "hostId": device.host_id,
            "deviceId": device.id,
            "platform": device.platform(),
        });
        self.error = None;
        self.pending = Some(device.clone());
        cx.notify();
        live::call(cx, "device.open", payload, move |this, result, cx| {
            this.pending = None;
            match result {
                Ok(_) => this.chosen = Some((device.host_id, device.id)),
                Err(error) => this.error = Some(failure(&error)),
            }
            this.sync(cx);
        });
    }

    fn power_off(&mut self, device: &Device, cx: &mut Context<Self>) {
        let payload = json!({
            "threadId": self.thread_id,
            "hostId": device.host_id,
            "deviceId": device.id,
            "shutdown": true,
        });
        self.chosen = None;
        live::call(cx, "device.close", payload, |this, result, cx| {
            if let Err(error) = result {
                this.error = Some(failure(&error));
                cx.notify();
            }
        });
        self.sync(cx);
    }

    fn configure(&mut self, what: &'static str, payload: Value, cx: &mut Context<Self>) {
        self.saving = Some(what);
        cx.notify();
        live::call(cx, "device.configure", payload, |this, result, cx| {
            this.saving = None;
            if let Err(error) = result {
                this.error = Some(failure(&error));
            }
            cx.notify();
        });
    }

    fn send(&self, tag: u8, payload: &Value) {
        if let Some(running) = &self.running
            && self.screen.takes_input
        {
            running.wire.send(tag, payload);
        }
    }

    fn say(&self, message: &Value) {
        if let Some(running) = &self.running
            && self.screen.takes_input
        {
            running.wire.say(message);
        }
    }

    /// A touch as the running stream reads it.
    fn touch_message(&self, kind: &str, (x, y): (f32, f32)) -> Value {
        if !self.screen.android {
            return json!({ "type": kind, "x": x, "y": y });
        }
        let action = match kind {
            "begin" => "down",
            "move" => "move",
            _ => "up",
        };
        json!({ "type": "touch", "action": action, "x": x, "y": y })
    }

    fn send_touch(&self, message: &Value) {
        if self.screen.android {
            self.say(message);
        } else {
            self.send(TOUCH, message);
        }
    }

    /// A position of the window as the simulator counts it, from 0 to 1 across the picture.
    fn touch_at(&self, position: Point<Pixels>, clamp: bool) -> Option<(f32, f32)> {
        let frame = self.screen.picture.size()?;
        let stage = (
            f32::from(self.stage.origin.x),
            f32::from(self.stage.origin.y),
            f32::from(self.stage.size.width),
            f32::from(self.stage.size.height),
        );
        let (x, y) = super::super::browser::model::page_point(
            (f32::from(position.x), f32::from(position.y)),
            stage,
            frame,
            (1., 1.),
            clamp,
        )?;
        let shown = (x as f32, y as f32);
        let sideways = self.screen.config.is_some_and(|it| it.width > it.height);
        Some(if sideways {
            shown
        } else {
            model::raw_point(self.screen.orientation(), shown)
        })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if let Some(at) = self.touch_at(event.position, false) {
            self.touch.down = true;
            self.send_touch(&self.touch_message("begin", at));
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent) {
        if !std::mem::take(&mut self.touch.down) {
            return;
        }
        self.flush();
        if let Some(at) = self.touch_at(event.position, true) {
            self.send_touch(&self.touch_message("end", at));
        }
    }

    /// A drag goes out once a frame, the newest point.
    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.touch.down {
            return;
        }
        let Some(at) = self.touch_at(event.position, true) else {
            return;
        };
        self.touch.moved = Some(self.touch_message("move", at));
        if !self.touch.flushing {
            self.touch.flushing = true;
            cx.on_next_frame(window, |this, _, _| this.flush());
        }
    }

    fn flush(&mut self) {
        self.touch.flushing = false;
        if let Some(moved) = self.touch.moved.take() {
            self.send_touch(&moved);
        }
    }

    /// Sends one key; held modifiers go down with it and come up after it, as GPUI reports no
    /// events of their own for them.
    fn key(
        &mut self,
        down: bool,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = &keystroke.modifiers;
        // As in the web, the platform's chords stay the app's on an Android screen, paste aside.
        if self.screen.android && held.platform && keystroke.key != "v" {
            return;
        }
        cx.stop_propagation();
        if keystroke.key == "escape" && held.shift {
            window.blur(cx);
            return;
        }
        if self.screen.android {
            if down {
                self.android_key(keystroke, cx);
            }
            return;
        }
        let key = DomKey::read(&keystroke.key, keystroke.key_char.as_deref());
        let Some(usage) = model::hid_usage(&key.code) else {
            return;
        };
        let kind = if down { "down" } else { "up" };
        let modifiers = [
            (held.control, 0xe0u8),
            (held.shift, 0xe1),
            (held.alt, 0xe2),
            (held.platform, 0xe3),
        ];
        let modifiers = modifiers
            .into_iter()
            .filter_map(|(held, usage)| held.then_some(usage));
        if down {
            for usage in modifiers.clone() {
                self.send(KEY, &json!({ "type": "down", "usage": usage }));
            }
        }
        self.send(KEY, &json!({ "type": kind, "usage": usage }));
        if !down {
            for usage in modifiers {
                self.send(KEY, &json!({ "type": "up", "usage": usage }));
            }
        }
    }

    /// An Android device takes a key when it goes down, and pasted text in pieces.
    fn android_key(&self, keystroke: &Keystroke, cx: &App) {
        let held = &keystroke.modifiers;
        let paste = (keystroke.key == "v" && (held.control || held.platform))
            || (keystroke.key == "insert" && held.shift);
        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                for chunk in model::text_chunks(&text) {
                    self.say(&json!({ "type": "text", "text": chunk }));
                }
            }
            return;
        }
        let key = DomKey::read(&keystroke.key, keystroke.key_char.as_deref()).key;
        if let Some(message) = model::android_key(&key, held.control || held.platform) {
            self.say(&message);
        }
    }

    fn home(&mut self) {
        let again = self
            .home_pressed
            .is_some_and(|pressed| pressed.elapsed() < DOUBLE_PRESS);
        self.home_pressed = (!again).then(Instant::now);
        if self.screen.android {
            let kind = if again { "recents" } else { "home" };
            self.say(&json!({ "type": kind }));
            return;
        }
        let button = if again { "app_switcher" } else { "home" };
        self.send(BUTTON, &json!({ "button": button }));
    }

    fn rotate(&self) {
        let next = model::next_orientation(self.screen.orientation());
        self.send(
            ORIENTATION,
            &json!({ "orientation": model::orientation_name(next) }),
        );
    }

    fn render_stage(&self, device: &Device, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let drawn = self.stage;
        let measure = canvas(
            move |bounds, _, cx| {
                if bounds != drawn {
                    let view = view.clone();
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.stage = bounds;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        // Laid over the stage, so its own size cannot push the stage past the panel.
        let picture = self.screen.picture.image().map(|image| {
            img(ImageSource::Render(image))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(ObjectFit::Contain)
        });
        let why = self
            .undecodable(device)
            .map(str::to_owned)
            .or_else(|| self.screen.failure.clone());
        let can_retry = self.undecodable(device).is_none();
        let waiting = why.is_none() && picture.is_none();
        let cover = why.map(|why| {
            div()
                .id("device-failed")
                .role(Role::Alert)
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px_6()
                .text_xs()
                .text_center()
                .child(
                    div()
                        .w_full()
                        .text_color(theme.colors.destructive)
                        .child(why),
                )
                .when(can_retry, |cover| {
                    cover.child(
                        Button::new("device-reconnect")
                            .label(strings::RECONNECT)
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Outline)
                            .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                    )
                })
        });
        let lost = (!waiting && !self.screen.takes_input && self.screen.picture.image().is_some())
            .then(|| match &self.screen.input_detail {
                Some(detail) => strings::INPUT_LOST_DETAIL.replace("{detail}", detail),
                None => strings::INPUT_LOST.to_owned(),
            });
        div()
            .id("device-screen")
            .role(Role::Group)
            .aria_label(if device.ios {
                strings::IOS_SCREEN
            } else {
                strings::ANDROID_SCREEN
            })
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .m_3()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event, _, _| this.mouse_up(event)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event, _, _| this.mouse_up(event)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.key(true, &event.keystroke, window, cx);
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                this.key(false, &event.keystroke, window, cx);
            }))
            .child(measure)
            .children(picture)
            .children(self.element_frames(theme))
            .when(waiting, |stage| {
                stage.child(div().absolute().inset_0().child(loading(
                    &device.name,
                    "",
                    strings::CONNECTING_VIDEO,
                    theme,
                )))
            })
            .children(cover)
            .children(lost.map(|words| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .justify_center()
                    .p_2()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(theme.sizes.radius_md)
                            .bg(theme.colors.background.opacity(0.85))
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(words),
                    )
            }))
            .into_any_element()
    }

    /// The buttons beside the picture.
    fn render_rail(&self, device: &Device, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let shows = self.undecodable(device).is_none();
        let disabled = !self.screen.takes_input;
        let kind = self
            .state
            .as_ref()
            .and_then(|state| state.host(&device.host_id))
            .map(|host| host.kind.clone())
            .unwrap_or_default();
        let power_off = if kind == "simlock" {
            strings::RETURN_TO_POOL
        } else {
            strings::POWER_OFF
        };
        let view = cx.entity();
        let held = device.clone();
        div()
            .id("device-rail")
            .role(Role::Group)
            .aria_label(strings::CONTROLS)
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .justify_center()
            .w(px(56.))
            .pr_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .p_2()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.5))
                    .when(shows, |rail| {
                        rail.child(
                            tool_button("device-home", AssetIcon::House, strings::HOME, false)
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, _, _| this.home())),
                        )
                    })
                    .when(shows && device.ios, |rail| {
                        rail.child(
                            tool_button(
                                "device-rotate",
                                AssetIcon::RotateCcw,
                                strings::ROTATE,
                                false,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(|this, _, _, _| this.rotate())),
                        )
                    })
                    .when(shows && !device.ios, |rail| {
                        rail.child(
                            tool_button(
                                "device-back-button",
                                AssetIcon::ChevronLeft,
                                strings::BUTTON_BACK,
                                false,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(|this, _, _, _| {
                                this.say(&json!({ "type": "back" }));
                            })),
                        )
                        .child(
                            tool_button(
                                "device-recents",
                                AssetIcon::Square,
                                strings::RECENTS,
                                false,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(|this, _, _, _| {
                                this.say(&json!({ "type": "recents" }));
                            })),
                        )
                        .when(self.runs_commands(device), |rail| {
                            rail.child(self.render_turns(cx))
                        })
                    })
                    .when_some(
                        self.extras.fold.as_ref().and_then(|fold| {
                            let state = fold.state.filter(|state| state.supported)?;
                            Some((state, fold.pending))
                        }),
                        |rail, (state, pending)| {
                            let fold =
                                |id: &'static str,
                                 icon: AssetIcon,
                                 label: &'static str,
                                 pressed: bool,
                                 posture: &'static str| {
                                    tool_button(id, icon, label, pressed)
                                        .disabled(pending)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send_fold(Some(posture), cx);
                                        }))
                                };
                            rail.child(fold(
                                "device-fold",
                                AssetIcon::FoldVertical,
                                strings::FOLD,
                                state.closed,
                                "closed",
                            ))
                            .child(fold(
                                "device-unfold",
                                AssetIcon::UnfoldVertical,
                                strings::UNFOLD,
                                state.opened,
                                "opened",
                            ))
                        },
                    )
                    .when(self.runs_commands(device), |rail| {
                        rail.child(self.render_appearance(cx))
                            .child(self.render_text_size(cx))
                            .child(
                                tool_button(
                                    "device-tools-toggle",
                                    AssetIcon::SlidersHorizontal,
                                    strings::DEVICE_TOOLS,
                                    self.tools.is_some(),
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_tools(window, cx);
                                    },
                                )),
                            )
                    })
                    .when(kind != "simlock", |rail| {
                        let device = device.clone();
                        let label = if self.capturing {
                            strings::CAPTURING
                        } else {
                            strings::SCREENSHOT
                        };
                        let streaming = self.screen.picture.image().is_some();
                        rail.child(
                            tool_button("device-screenshot", AssetIcon::Camera, label, false)
                                .disabled(!streaming || self.capturing)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.capture(&device, cx);
                                })),
                        )
                    })
                    .child(
                        menu_button("device-more")
                            .icon(Icon::new(AssetIcon::Ellipsis))
                            .accessibility_label(strings::MORE)
                            .tooltip(strings::MORE)
                            .dropdown_menu(move |menu, _, _| {
                                let (view, device) = (view.clone(), held.clone());
                                menu.item(PopupMenuItem::new(power_off).on_click(
                                    move |_, _, cx| {
                                        view.update(cx, |this, cx| this.power_off(&device, cx));
                                    },
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The turns an Android device can be told to take.
    fn render_turns(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        menu_button("device-turn")
            .icon(Icon::new(AssetIcon::RotateCcw))
            .accessibility_label(strings::ROTATE)
            .tooltip(strings::ROTATE)
            .disabled(self.acting)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in strings::TURNS {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.act("setOrientation", value, cx));
                    }));
                }
                menu
            })
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> IconButton {
        let dark = self.settings.appearance.as_deref() == Some("dark");
        let (icon, label, next) = if dark {
            (AssetIcon::Sun, strings::TO_LIGHT, "light")
        } else {
            (AssetIcon::Moon, strings::TO_DARK, "dark")
        };
        tool_button("device-appearance", icon, label, false)
            .disabled(self.acting || self.settings.appearance.is_none())
            .on_click(cx.listener(move |this, _, _, cx| this.act("setAppearance", next, cx)))
    }

    fn render_text_size(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let held = self.settings.text_size.clone();
        menu_button("device-text-size")
            .icon(Icon::new(AssetIcon::Type))
            .accessibility_label(strings::TEXT_SIZE)
            .tooltip(strings::TEXT_SIZE)
            .disabled(self.acting || held.is_none())
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in strings::TEXT_SIZES {
                    let view = view.clone();
                    let item = PopupMenuItem::new(label).checked(held.as_deref() == Some(value));
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.act("setTextSize", value, cx));
                    }));
                }
                menu
            })
    }

    fn render_list(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (ready, busy) = state.readiness();
        let grouped = state.grouped();
        let empty = grouped.is_empty();
        let muted = theme.colors.muted_foreground;
        let mut column = div()
            .mx_auto()
            .w_full()
            .max_w(px(576.))
            .flex()
            .flex_col()
            .gap_6()
            .when(empty, |column| {
                column.my_auto().items_center().text_center()
            });
        if empty {
            let words = if state.status == "failed" {
                state
                    .detail
                    .clone()
                    .unwrap_or_else(|| strings::HUB_FAILED.to_owned())
            } else {
                strings::NONE_FOUND.to_owned()
            };
            column = column
                .child(Icon::new(AssetIcon::Smartphone).size(px(24.)))
                .child(div().w_full().max_w(px(384.)).child(words));
        }
        if ready {
            for (ios, devices) in grouped {
                let title = if ios {
                    strings::IOS_SIMULATORS
                } else {
                    strings::ANDROID_EMULATORS
                };
                let rows = devices
                    .into_iter()
                    .enumerate()
                    .map(|(index, device)| self.render_device(index, device, state, theme, cx));
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(Icon::new(AssetIcon::Smartphone).size(px(16.)))
                                .child(div().font_weight(FontWeight::MEDIUM).child(title)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .border_1()
                                .border_color(theme.colors.border)
                                .rounded(theme.sizes.radius_md)
                                .children(rows),
                        ),
                );
            }
        }
        let has_android = state.devices.iter().any(|device| !device.ios);
        let unavailable = state.hosts.iter().any(|host| {
            host.platforms
                .iter()
                .any(|platform| !platform.0 && !platform.1)
        });
        if ready && !state.is_android_uncertain() && !has_android && !unavailable {
            column = column.child(div().max_w(px(384.)).text_xs().child(strings::NO_ANDROID));
        }
        if !busy {
            column = column.child(
                div().flex().when(empty, |row| row.justify_center()).child(
                    Button::new("device-refresh")
                        .label(strings::REFRESH)
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Outline)
                        .on_click(cx.listener(|this, _, _, cx| this.list(cx))),
                ),
            );
        }
        div()
            .id("device-list")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .px_5()
            .py_8()
            .text_sm()
            .text_color(muted)
            .child(column)
            .into_any_element()
    }

    fn render_device(
        &self,
        index: usize,
        device: &Device,
        state: &State,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = state
            .host(&device.host_id)
            .map_or(strings::DEVICE_HOST, |host| host.label.as_str());
        let running = if device.booted {
            strings::RUNNING
        } else {
            strings::STOPPED
        };
        let detail = format!("{host} · {} · {running}", device.version);
        let (label, icon) = if device.booted {
            (strings::OPEN, AssetIcon::ArrowUpRight)
        } else {
            (strings::START, AssetIcon::Play)
        };
        let pending = self
            .pending
            .as_ref()
            .is_some_and(|it| it.host_id == device.host_id && it.id == device.id);
        let held = device.clone();
        let platform = device.platform();
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size_8()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .child(Icon::new(AssetIcon::Smartphone).size(px(16.))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.foreground)
                            .child(device.name.clone()),
                    )
                    .child(div().truncate().text_xs().child(detail)),
            )
            .child(
                Button::new(format!("device-open-{platform}-{index}"))
                    .label(label)
                    .icon(Icon::new(icon))
                    .aria_label(format!("{label} {}", device.name))
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .loading(pending)
                    .disabled(self.pending.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| this.open(held.clone(), cx))),
            )
            .into_any_element()
    }

    fn render_setup(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let can_configure = may(SETTINGS_WRITE, cx) && self.saving.is_none();
        let (ready, busy) = state.readiness();
        let enabled = state.is_enabled();
        let muted = theme.colors.muted_foreground;
        let step = self.step;
        let button = |id: &'static str, label: &'static str, variant: ButtonVariant| {
            Button::new(id)
                .label(label)
                .size(ButtonSize::Sm)
                .variant(variant)
        };
        let status = |words: &'static str, waiting: bool| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(muted)
                .child(if waiting {
                    Spinner::new("device-setup-spinner").into_any_element()
                } else {
                    Icon::new(AssetIcon::Check).size(px(12.)).into_any_element()
                })
                .child(words)
        };
        let title = |words: &'static str| div().font_weight(FontWeight::MEDIUM).child(words);
        let toggle = |words: &'static str, switch: Switch| {
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_4()
                .child(div().flex_1().min_w_0().text_color(muted).child(words))
                .child(switch)
        };
        let view = cx.entity();
        let steps =
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(strings::STEPS.iter().enumerate().map(|(index, label)| {
                    div()
                        .id(("device-step", index))
                        .role(Role::Button)
                        .text_xs()
                        .text_color(if index == step {
                            theme.colors.foreground
                        } else {
                            muted
                        })
                        .when(index < step && !busy, |it| {
                            it.cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.step = index;
                                    cx.notify();
                                }))
                        })
                        .child(format!("{}. {label}", index + 1))
                }));
        let mut body = div().flex().flex_col().gap_3();
        if step == 0 {
            let view = view.clone();
            body = body.child(title(strings::ENABLE_HUB)).child(toggle(
                strings::HUB_TEXT,
                Switch::new("device-hub")
                    .checked(enabled)
                    .aria_label(strings::ENABLE_HUB_LABEL)
                    .disabled(!can_configure || busy)
                    .on_change(move |checked, _, cx| {
                        let mut payload = json!({ "enabled": checked });
                        if !checked {
                            payload["agentAccessEnabled"] = false.into();
                        }
                        view.update(cx, |this, cx| this.configure("hub", payload, cx));
                    }),
            ));
            if self.saving == Some("hub") || busy {
                let words = match state.status.as_str() {
                    "installing" => strings::INSTALLING_HUB,
                    "starting" => strings::STARTING_HUB,
                    _ => strings::UPDATING_HUB,
                };
                body = body.child(status(words, true));
            } else if ready {
                body = body.child(status(strings::HUB_READY, false));
            }
        }
        let local_missing = state
            .hosts
            .iter()
            .any(|host| host.kind == "local" && !host.platforms.iter().any(|platform| platform.1));
        if step == 1 || (step == 0 && enabled && local_missing) {
            let platforms = [true, false].map(|ios| {
                let (ready, words) = state.platform_status(ios);
                let icon = if ready {
                    AssetIcon::Check
                } else {
                    AssetIcon::CircleAlert
                };
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .rounded(theme.sizes.radius_md)
                    .child(Icon::new(icon).size(px(16.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(title(if ios { "iOS" } else { "Android" }))
                            .child(div().text_xs().text_color(muted).child(words)),
                    )
            });
            body = body
                .child(title(strings::CHECK_SUPPORT))
                .children(platforms)
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(strings::EITHER_PLATFORM),
                )
                .child(
                    div().flex().child(
                        button(
                            "device-check",
                            if self.listing {
                                strings::CHECKING
                            } else {
                                strings::CHECK_AGAIN
                            },
                            ButtonVariant::Outline,
                        )
                        .loading(self.listing)
                        .disabled(!enabled || busy)
                        .on_click(cx.listener(|this, _, _, cx| this.list(cx))),
                    ),
                );
        }
        if step == 2 {
            let view = view.clone();
            body = body.child(title(strings::ALLOW_CONTROL)).child(toggle(
                strings::AGENT_TEXT,
                Switch::new("device-agents")
                    .checked(state.agent_access)
                    .aria_label(strings::ALLOW_LABEL)
                    .disabled(!can_configure || !enabled || busy)
                    .on_change(move |checked, _, cx| {
                        let payload = json!({ "agentAccessEnabled": checked });
                        view.update(cx, |this, cx| this.configure("agent", payload, cx));
                    }),
            ));
            if state.agent_access && ready && state.hosts.iter().any(|host| host.has_agent_tools) {
                body = body.child(status(strings::AGENT_READY, false));
            }
            body = body.child(div().text_xs().text_color(muted).child(strings::LEAVE_OFF));
        }
        let updates = self.host_updates(state, theme, cx);
        if state.status == "failed"
            && let Some(detail) = &state.detail
        {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(detail.clone()),
            );
        }
        let back = if step > 0 {
            button("device-back", strings::BACK, ButtonVariant::Outline)
                .disabled(busy || self.saving.is_some())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.step = this.step.saturating_sub(1);
                    cx.notify();
                }))
        } else {
            button("device-cancel", strings::CANCEL, ButtonVariant::Outline)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(CloseTab)))
        };
        let next = if step < 2 {
            button("device-continue", strings::CONTINUE, ButtonVariant::Default)
                .disabled(!ready || self.saving.is_some())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.step += 1;
                    cx.notify();
                }))
        } else {
            let label = if self.saving == Some("complete") {
                strings::SAVING
            } else {
                strings::DONE
            };
            button("device-done", label, ButtonVariant::Default)
                .disabled(!can_configure || !ready)
                .on_click(cx.listener(|this, _, _, cx| {
                    let payload = json!({ "onboardingCompleted": true });
                    this.configure("complete", payload, cx);
                }))
        };
        div()
            .id("device-setup")
            .size_full()
            .overflow_y_scroll()
            .px_5()
            .py_6()
            .text_sm()
            .child(
                div()
                    .mx_auto()
                    .max_w(px(512.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(strings::SET_UP),
                            )
                            .child(div().text_color(muted).child(strings::SET_UP_TEXT)),
                    )
                    .child(steps)
                    .children(updates)
                    .child(body)
                    .child(div().flex().justify_end().gap_2().child(back).child(next)),
            )
            .into_any_element()
    }

    /// What is said over the list: discovery problems, devices that boot and what went wrong.
    fn render_notices(
        &self,
        state: &State,
        listing: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut notices = self.host_updates(state, theme, cx);
        let line = || {
            div()
                .flex()
                .flex_none()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.border)
                .text_xs()
        };
        if listing {
            for (index, host) in state.hosts.iter().enumerate() {
                let detail = state
                    .statuses
                    .iter()
                    .find(|(id, _)| *id == host.id)
                    .filter(|(_, status)| status.status == "ready")
                    .and_then(|(_, status)| status.detail.clone());
                if let Some(detail) = detail {
                    let label = strings::RETRY_DISCOVERY.replace("{host}", &host.label);
                    notices.push(
                        line()
                            .text_color(theme.colors.muted_foreground)
                            .child(div().flex_1().min_w_0().child(detail))
                            .child(
                                Button::new(format!("device-retry-{index}"))
                                    .label(if self.listing {
                                        strings::RETRYING
                                    } else {
                                        strings::RETRY
                                    })
                                    .aria_label(label)
                                    .size(ButtonSize::Sm)
                                    .variant(ButtonVariant::Ghost)
                                    .disabled(self.listing)
                                    .on_click(cx.listener(|this, _, _, cx| this.list(cx))),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let booting: Vec<&str> = state
            .booting
            .iter()
            .filter(|(thread, _)| *thread == self.thread_id)
            .map(|(_, name)| name.as_str())
            .collect();
        if !booting.is_empty() {
            let words = strings::STARTING.replace("{names}", &booting.join(", "));
            notices.push(
                line()
                    .text_color(theme.colors.muted_foreground)
                    .child(div().flex_1().min_w_0().child(words))
                    .into_any_element(),
            );
        }
        if let Some(error) = &self.error {
            notices.push(
                line()
                    .id("device-error")
                    .role(Role::Alert)
                    .text_color(theme.colors.destructive)
                    .bg(theme.colors.destructive.opacity(0.05))
                    .child(
                        Icon::new(AssetIcon::CircleAlert)
                            .size(px(14.))
                            .flex_none()
                            .mt_1(),
                    )
                    .child(div().flex_1().min_w_0().child(error.clone()))
                    .child(
                        tool_button(
                            "device-dismiss",
                            AssetIcon::X,
                            strings::DISMISS_ERROR,
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            );
        }
        notices
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis())
}

/// `DeviceLoadingView`: opening the device is the first step, its video the second.
fn loading(name: &str, description: &str, words: &str, theme: &Theme) -> AnyElement {
    let muted = theme.colors.muted_foreground;
    let step = |done: bool| {
        div().flex_1().h_1().rounded_full().bg(if done {
            theme.colors.foreground.opacity(0.6)
        } else {
            theme.colors.muted
        })
    };
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px_6()
        .py_10()
        .bg(theme.colors.background)
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .w_full()
                .max_w(px(384.))
                .text_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size_12()
                        .rounded(theme.sizes.radius_xl)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.muted.opacity(0.3))
                        .child(
                            Icon::new(AssetIcon::Smartphone)
                                .size(px(24.))
                                .text_color(muted),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(name.to_owned()),
                        )
                        .when(!description.is_empty(), |names| {
                            names.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(description.to_owned()),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(Spinner::new("device-loading"))
                        .child(words.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .w(px(96.))
                        .child(step(true))
                        .child(step(words == strings::CONNECTING_VIDEO)),
                ),
        )
        .into_any_element()
}

impl Render for DeviceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let root = div()
            .id("device-tab")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0();
        if !self.recorded && !is_connected(cx) {
            return root.child(message("device-offline", strings::NOT_CONNECTED, &theme));
        }
        let Some(state) = self.state.clone() else {
            return root.child(loading(strings::DEVICES, "", strings::FINDING, &theme));
        };
        if !state.onboarded || !state.is_enabled() {
            let error = self.error.clone().map(|error| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(error)
            });
            return root
                .children(error)
                .child(self.render_setup(&state, &theme, cx));
        }
        let active = self.active();
        let notices = self.render_notices(&state, active.is_none(), &theme, cx);
        let (_, busy) = state.readiness();
        let body = if let Some(device) = active {
            let tools = self
                .runs_commands(&device)
                .then(|| {
                    let beside = self.body_width >= px(700.);
                    self.render_tools(&device, &theme, beside, cx)
                })
                .flatten();
            let view = cx.entity().downgrade();
            let drawn = self.body_width;
            let measure = canvas(
                move |bounds, _, cx| {
                    let width = bounds.size.width;
                    if width != drawn {
                        let view = view.clone();
                        cx.defer(move |cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.body_width = width;
                                cx.notify();
                            });
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full();
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .child(measure)
                .child(self.render_stage(&device, &theme, cx))
                .child(self.render_rail(&device, &theme, cx))
                .children(tools)
                .into_any_element()
        } else if let Some(device) = &self.pending {
            let host = state
                .host(&device.host_id)
                .map_or(strings::DEVICE_HOST, |host| host.label.as_str());
            let words = if device.booted {
                strings::OPENING_DEVICE
            } else {
                strings::STARTING_DEVICE
            };
            let description = format!("{host} · {}", device.version);
            loading(&device.name, &description, words, &theme)
        } else if busy {
            let words = if state.status == "installing" {
                state
                    .detail
                    .as_deref()
                    .unwrap_or(strings::INSTALLING_SUPPORT)
            } else {
                strings::FINDING
            };
            loading(strings::DEVICES, "", words, &theme)
        } else {
            self.render_list(&state, &theme, cx)
        };
        root.children(notices)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}

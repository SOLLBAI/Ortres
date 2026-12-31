use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use core::prelude::v1::test;
use gpui_kit::{AppContext as _, TestAppContext};
use openh264::OpenH264API;
use openh264::encoder::{Encoder, EncoderConfig};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use ortres_client::connection::{AndroidVideo, DeviceEvent, Orientation};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::model::{self, State};
use super::recorded::state;
use super::tools::coordinates;
use super::turn::turn;
use super::video::Video;
use super::view::{DeviceView, Source, Wire};
use crate::theme::{Theme, apply_to_gpui_kit};

/// The sending ends of one stream.
type Held = (
    watch::Sender<Arc<Vec<u8>>>,
    mpsc::UnboundedSender<DeviceEvent>,
);

#[derive(Clone, Default)]
struct Server {
    opened: Rc<Cell<usize>>,
    closed: Rc<Cell<usize>>,
    held: Rc<RefCell<Vec<Held>>>,
}

struct Recorded(Server);

impl Wire for Recorded {
    fn send(&self, _: u8, _: &Value) {}
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.0.closed.set(self.0.closed.get() + 1);
    }
}

fn open(cx: &mut TestAppContext) -> (Server, gpui_kit::Entity<DeviceView>) {
    cx.update(gpui_kit::init);
    cx.update(|cx| apply_to_gpui_kit(&Theme::light(), cx));
    let window = cx.add_window(|_, cx| DeviceView::new("thread".to_owned(), cx));
    let view = window.root(cx).unwrap();
    let server = Server::default();
    let streams = server.clone();
    view.update(cx, |view, cx| {
        view.recorded = true;
        view.set_connect(Box::new(move |_, _, _| {
            let (frames, newest) = watch::channel(Arc::new(Vec::new()));
            let (events, receiver) = mpsc::unbounded_channel();
            streams.opened.set(streams.opened.get() + 1);
            streams.held.borrow_mut().push((frames, events));
            Some((
                Box::new(Recorded(streams.clone())),
                Source::Jpeg(newest),
                receiver,
            ))
        }));
        // The panel is built before it holds the tab.
        view.set_panel(false, false, cx);
        view.set_panel(true, true, cx);
        view.set_state(&state(true, true), cx);
    });
    cx.run_until_parked();
    (server, view)
}

#[gpui_kit::test]
fn a_hidden_tab_has_no_stream(cx: &mut TestAppContext) {
    let (server, view) = open(cx);
    assert_eq!((server.opened.get(), server.closed.get()), (1, 0));
    view.update(cx, |view, cx| view.set_panel(true, false, cx));
    cx.run_until_parked();
    assert_eq!(server.closed.get(), 1);
    view.update(cx, |view, cx| view.set_panel(true, true, cx));
    cx.run_until_parked();
    assert_eq!(server.opened.get(), 2);
}

#[gpui_kit::test]
fn only_the_newest_frame_is_drawn(cx: &mut TestAppContext) {
    let (server, view) = open(cx);
    {
        let held = server.held.borrow();
        let frames = &held[0].0;
        frames.send_replace(Arc::new(include_bytes!("../browser/fixture.jpg").to_vec()));
        frames.send_replace(Arc::new(include_bytes!("../browser/small.jpg").to_vec()));
    }
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.frame_size()),
        Some((80., 40.))
    );
}

#[gpui_kit::test]
fn a_failed_stream_stays_ended(cx: &mut TestAppContext) {
    let (server, view) = open(cx);
    server.held.borrow()[0]
        .1
        .send(DeviceEvent::NoVideo)
        .unwrap();
    cx.run_until_parked();
    view.update(cx, |view, cx| view.sync(cx));
    assert_eq!((server.opened.get(), server.closed.get()), (1, 1));
}

#[test]
fn reads_the_state_and_orders_the_devices() {
    let mut value = state(true, true);
    value["devices"][1]["platform"] = "ios".into();
    let held = State::read(&value);
    let names: Vec<_> = held.grouped()[0]
        .1
        .iter()
        .map(|device| device.name.as_str())
        .collect();
    // Running devices come first.
    assert_eq!(names, ["iPhone 17", "Pixel 10"]);
    assert_eq!(
        held.latest_session("thread"),
        Some(("local".into(), "phone".into()))
    );
    assert_eq!(held.latest_session("other"), None);
    assert_eq!(held.readiness(), (true, false));
}

#[test]
fn says_why_a_platform_is_not_ready() {
    let mut value = state(true, false);
    value["devices"] = json!([]);
    let held = State::read(&value);
    assert!(
        held.platform_status(true)
            .1
            .starts_with("Xcode is installed, but no iOS")
    );
    value["hosts"][0]["platforms"][0] =
        json!({ "platform": "ios", "available": false, "reason": "Needs macOS." });
    assert_eq!(
        State::read(&value).platform_status(true),
        (false, "Needs macOS.".to_owned())
    );
}

#[test]
fn turns_pixels_and_touches_the_same_way() {
    // Two pixels beside each other, turned clockwise, lie above each other.
    let pixels = [1, 0, 0, 0, 2, 0, 0, 0];
    let (turned, size) = turn(&pixels, (2, 1), Orientation::LandscapeLeft);
    assert_eq!((turned, size), (vec![1, 0, 0, 0, 2, 0, 0, 0], (1, 2)));
    let (turned, _) = turn(&pixels, (2, 1), Orientation::LandscapeRight);
    assert_eq!(turned, [2, 0, 0, 0, 1, 0, 0, 0]);
    // The top right of the shown picture is the top left of the upright one.
    assert_eq!(
        model::raw_point(Orientation::LandscapeLeft, (1., 0.)),
        (0., 0.)
    );
    assert_eq!(
        model::raw_point(Orientation::LandscapeRight, (0., 1.)),
        (0., 0.)
    );
}

#[test]
fn names_keys_by_their_usb_usage() {
    assert_eq!(model::hid_usage("KeyA"), Some(0x04));
    assert_eq!(model::hid_usage("Digit1"), Some(0x1e));
    assert_eq!(model::hid_usage("Digit0"), Some(0x27));
    assert_eq!(model::hid_usage("F1"), Some(0x3a));
    assert_eq!(model::hid_usage("ArrowUp"), Some(0x52));
    assert_eq!(model::hid_usage(""), None);
}

#[gpui_kit::test]
fn the_picture_stays_inside_the_window(cx: &mut TestAppContext) {
    let (server, view) = open(cx);
    // Twice as high as it is wide: fitted to the width alone it would be far too high.
    server.held.borrow()[0]
        .0
        .send_replace(Arc::new(include_bytes!("fixture.jpg").to_vec()));
    cx.run_until_parked();
    let window = cx.windows()[0];
    let (stage, height) = cx
        .update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            (
                view.read(cx).stage.size.height,
                window.viewport_size().height,
            )
        })
        .unwrap();
    assert!(
        stage > gpui_kit::px(0.) && stage < height,
        "{stage} in {height}"
    );
}

#[test]
fn a_location_is_on_the_globe() {
    assert_eq!(coordinates(" 10.5", "-20 "), Some((10.5, -20.)));
    assert_eq!(coordinates("91", "0"), None);
    assert_eq!(coordinates("0", "181"), None);
    assert_eq!(coordinates("", "0"), None);
    assert_eq!(coordinates("NaN", "0"), None);
}

#[test]
fn a_tree_becomes_frames_without_those_of_the_whole_screen() {
    let tree = json!([{
        "frame": { "x": 0, "y": 0, "width": 200, "height": 400 },
        "children": [
            { "AXLabel": "Done", "frame": { "x": 20, "y": 40, "width": 100, "height": 40 } },
            { "frame": { "x": 0, "y": 0, "width": 0, "height": 10 } },
        ],
    }]);
    let held = model::ax_elements(&tree).expect("a tree");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].label, "Done");
    assert_eq!(
        (held[0].x, held[0].y, held[0].width, held[0].height),
        (0.1, 0.1, 0.5, 0.1)
    );
    assert_eq!(model::ax_elements(&json!({ "error": "off" })), None);
}

#[test]
fn a_fold_answer_is_read_or_says_why_not() {
    let body = json!({ "ok": true, "fold": { "supported": true, "posture": "closed" } });
    let closed = model::Fold {
        supported: true,
        closed: true,
        opened: false,
    };
    assert_eq!(model::Fold::read(200, &body), Ok(closed));
    let refused = json!({ "error": "Busy." });
    assert_eq!(model::Fold::read(409, &refused), Err("Busy.".to_owned()));
    assert_eq!(
        model::Fold::read(500, &json!(null)),
        Err("Fold command failed (500).".to_owned())
    );
}

/// Encodes pictures whose left half is red and right half blue.
struct Pattern(Encoder);

impl Pattern {
    fn new() -> Self {
        let config = EncoderConfig::new().skip_frames(false);
        Self(Encoder::with_api_config(OpenH264API::from_source(), config).unwrap())
    }

    /// The next packet of the stream; the first one and one of a new size are key frames.
    fn packet(&mut self, width: usize, height: usize) -> Vec<u8> {
        let mut pixels = Vec::with_capacity(width * height * 3);
        for at in 0..width * height {
            let left = at % width < width / 2;
            pixels.extend_from_slice(if left { &[220, 30, 30] } else { &[30, 30, 220] });
        }
        let picture = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&pixels, (width, height)));
        self.0.encode(&picture).unwrap().to_vec()
    }
}

fn sent(data: Vec<u8>) -> AndroidVideo {
    AndroidVideo::Packet { data, key: None }
}

#[gpui_kit::test]
fn decodes_the_pattern_and_follows_its_size(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let mut pattern = Pattern::new();
    let mut video = Video::default();
    let drawn = video.take(vec![sent(pattern.packet(64, 48))], &renderer);
    let image = drawn.image.unwrap();
    assert!(!drawn.failed && !drawn.ask_key);
    let size = image.size(0);
    assert_eq!((size.width.0, size.height.0), (64, 48));
    let pixels = image.as_bytes(0).unwrap();
    // Blue, green, red, in the middle of the left half and of the right one.
    let at = |x: usize| &pixels[(24 * 64 + x) * 4..][..3];
    assert!(at(16)[2] > 170 && at(16)[0] < 80, "{:?}", at(16));
    assert!(at(48)[0] > 170 && at(48)[2] < 80, "{:?}", at(48));
    // The device folds: another size in the middle of the stream.
    let drawn = video.take(vec![sent(pattern.packet(48, 64))], &renderer);
    let size = drawn.image.unwrap().size(0);
    assert_eq!((size.width.0, size.height.0), (48, 64));
}

#[gpui_kit::test]
fn waits_for_a_key_frame_after_a_loss(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let mut pattern = Pattern::new();
    let mut video = Video::default();
    let first = pattern.packet(64, 48);
    let delta = pattern.packet(64, 48);
    assert!(
        video
            .take(vec![sent(first.clone())], &renderer)
            .image
            .is_some()
    );
    let drawn = video.take(vec![AndroidVideo::Lost, sent(delta)], &renderer);
    assert!(drawn.image.is_none() && drawn.ask_key && !drawn.failed);
    let drawn = video.take(vec![sent(first)], &renderer);
    assert!(drawn.image.is_some() && !drawn.ask_key);
}

#[gpui_kit::test]
fn broken_and_oversized_streams_fail(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let mut video = Video::default();
    video.take(vec![sent(Pattern::new().packet(64, 48))], &renderer);
    let mut broken = vec![0, 0, 0, 1, 0x65];
    broken.extend([0xff; 64]);
    assert!(video.take(vec![sent(broken)], &renderer).failed);

    // Parameters that declare 8192 by 8192: 512 macroblocks each way.
    let side = "0000000001000000000";
    let bits = format!("1 1 011 010 0 {side} {side} 1 1").replace(' ', "");
    let mut huge = vec![0, 0, 0, 1, 0x67, 66, 0, 30];
    for byte in bits.as_bytes().chunks(8) {
        let value = byte.iter().fold(0, |value, bit| value << 1 | (bit - b'0'));
        huge.push(value << (8 - byte.len()));
    }
    assert!(Video::default().take(vec![sent(huge)], &renderer).failed);
}

#[test]
fn names_android_keys_and_cuts_pasted_text() {
    let key = |name: &str, command| model::android_key(name, command);
    assert_eq!(key("Escape", false), Some(json!({ "type": "back" })));
    let enter = json!({ "type": "key", "keycode": 66 });
    assert_eq!(key("Enter", false), Some(enter));
    let typed = json!({ "type": "text", "text": "é" });
    assert_eq!(key("é", false), Some(typed));
    assert_eq!(key("a", true), None);
    assert_eq!(key("F1", false), None);
    let text = "é".repeat(200);
    let chunks = model::text_chunks(&text);
    assert_eq!(chunks.len(), 2);
    assert_eq!((chunks[0].len(), chunks.concat()), (300, text.clone()));
}

#[gpui_kit::test]
fn an_android_device_is_shown_and_its_decoder_dropped(cx: &mut TestAppContext) {
    let (server, view) = open(cx);
    let held = Rc::new(RefCell::new(Vec::new()));
    let (packets, events, closed) = (held.clone(), server.clone(), server.closed.clone());
    view.update(cx, |view, cx| {
        view.set_panel(true, false, cx);
        view.set_connect(Box::new(move |_, ios, _| {
            assert!(!ios);
            let (sender, receiver) = mpsc::channel(4);
            let (says, heard) = mpsc::unbounded_channel();
            packets.borrow_mut().push((sender, says));
            let wire: Box<dyn Wire> = Box::new(Recorded(events.clone()));
            Some((wire, Source::H264(receiver), heard))
        }));
        let mut value = state(true, true);
        value["sessions"][0]["deviceId"] = "pixel".into();
        value["sessions"][0]["platform"] = "android".into();
        view.set_state(&value, cx);
        view.set_panel(true, true, cx);
    });
    cx.run_until_parked();
    held.borrow()[0]
        .0
        .try_send(sent(Pattern::new().packet(64, 48)))
        .unwrap();
    cx.run_until_parked();
    let size = view.read_with(cx, |view, _| view.frame_size());
    assert_eq!(size, Some((64., 48.)));
    let before = closed.get();
    view.update(cx, |view, cx| view.set_panel(true, false, cx));
    cx.run_until_parked();
    assert_eq!(closed.get(), before + 1);
    assert_eq!(view.read_with(cx, |view, _| view.frame_size()), None);
    // The decoder's task is gone, and its end of the channel with it.
    assert!(held.borrow()[0].0.is_closed());
}

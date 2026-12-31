//! An iOS Simulator's screen and input (`client-runtime/src/device/stream.ts`): the MJPEG form of
//! serve-sim's picture, which needs no video decoder, and the socket its input goes up on. A frame
//! the viewer has not taken is replaced by the next, so a slow viewer only ever skips.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use reqwest::Method;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::{AbortOnDrop, EnvironmentHttp, HttpError};

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(15);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_REFUSALS: u32 = 3;
const LEASE_ENDED_CODE: u16 = 4001;
const SCREEN_CONFIG_TAG: u8 = 0x82;
const ADMITTED_TAG: u8 = 0x83;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const HELPER: [&str; 5] = ["api", "device-hub", "vendor", "serve-sim", "helper"];

/// The simulator to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceStreamTarget {
    pub host_id: String,
    pub device_id: String,
}

/// How the simulator is turned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Portrait,
    LandscapeLeft,
    UpsideDown,
    LandscapeRight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenConfig {
    pub width: f64,
    pub height: f64,
    pub orientation: Orientation,
    pub input_unavailable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeviceEvent {
    Screen(ScreenConfig),
    /// Whether input is taken now; `detail` says why the socket closed.
    Input {
        connected: bool,
        detail: Option<String>,
    },
    /// The stream ended and stays ended until it is started again.
    LeaseEnded(Option<String>),
    NoVideo,
    VideoFailed,
    /// The device's picture only goes over WebRTC, which this app cannot receive.
    WebRtcOnly,
}

/// The newest frame the viewer has not taken.
pub type Frames = watch::Receiver<Arc<Vec<u8>>>;

/// One viewer of one simulator. Dropping it closes the picture and the input.
pub struct DeviceStream {
    input: mpsc::UnboundedSender<Vec<u8>>,
    _task: AbortOnDrop,
}

impl DeviceStream {
    pub fn start(
        http: EnvironmentHttp,
        target: DeviceStreamTarget,
        runtime: &tokio::runtime::Handle,
    ) -> (Self, Frames, mpsc::UnboundedReceiver<DeviceEvent>) {
        let (input, outgoing) = mpsc::unbounded_channel();
        let (events, receiver) = mpsc::unbounded_channel();
        let (frames, newest) = watch::channel(Arc::new(Vec::new()));
        let task = runtime.spawn(run(http, target, outgoing, frames, events));
        let stream = Self {
            input,
            _task: AbortOnDrop(task),
        };
        (stream, newest, receiver)
    }

    /// Sends one message of serve-sim's input socket: a tag byte and JSON.
    pub fn send(&self, tag: u8, payload: &Value) {
        let mut message = vec![tag];
        message.extend_from_slice(payload.to_string().as_bytes());
        let _ = self.input.send(message);
    }
}

impl EnvironmentHttp {
    /// serve-sim's screenshot of the device: the status and the body, a PNG.
    pub async fn device_screenshot(
        &self,
        target: &DeviceStreamTarget,
    ) -> Result<(u16, Vec<u8>), HttpError> {
        let segments = [
            "api",
            "device-hub",
            "vendor",
            "serve-sim",
            "api",
            "screenshot",
        ];
        let query = [
            ("device", target.device_id.as_str()),
            ("hostId", target.host_id.as_str()),
        ];
        let limit = 32 * 1024 * 1024;
        self.media(
            Method::POST,
            &segments,
            &query,
            None,
            limit,
            SCREENSHOT_TIMEOUT,
        )
        .await
    }
}

async fn run(
    http: EnvironmentHttp,
    target: DeviceStreamTarget,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    frames: watch::Sender<Arc<Vec<u8>>>,
    events: mpsc::UnboundedSender<DeviceEvent>,
) {
    // The helper takes input only once it captures, which reading the picture starts.
    let (primed, is_primed) = watch::channel(false);
    let end = tokio::select! {
        end = video(&http, &target, &frames, &primed) => end,
        end = input_socket(&http, &target, input, is_primed, &events) => end,
    };
    let _ = events.send(end);
}

/// Cuts the parts out of a `multipart/x-mixed-replace` answer by their `Content-Length`.
#[derive(Default)]
struct Parts(Vec<u8>);

impl Parts {
    /// The newest frame that `chunk` completes; `Err` for framing this client does not know.
    fn push(&mut self, chunk: &[u8]) -> Result<Option<Vec<u8>>, ()> {
        self.0.extend_from_slice(chunk);
        let mut frame = None;
        let mut used = 0;
        loop {
            let rest = &self.0[used..];
            let Some(head_end) = rest.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                if rest.len() > MAX_HEADER_BYTES {
                    return Err(());
                }
                break;
            };
            let length = String::from_utf8_lossy(&rest[..head_end])
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .filter(|length| *length <= MAX_FRAME_BYTES)
                .ok_or(())?;
            let start = head_end + 4;
            let Some(body) = rest.get(start..start + length) else {
                break;
            };
            frame = Some(body.to_vec());
            // The line end after the body belongs to this part.
            used += start + length;
            used += self.0[used..]
                .iter()
                .take_while(|byte| matches!(byte, b'\r' | b'\n'))
                .count();
        }
        self.0.drain(..used);
        Ok(frame)
    }
}

async fn video(
    http: &EnvironmentHttp,
    target: &DeviceStreamTarget,
    frames: &watch::Sender<Arc<Vec<u8>>>,
    primed: &watch::Sender<bool>,
) -> DeviceEvent {
    let mut segments = HELPER.to_vec();
    segments.extend([target.device_id.as_str(), "stream.mjpeg"]);
    let query = [("hostId", target.host_id.as_str())];
    loop {
        let mut parts = Parts::default();
        let first = tokio::time::timeout(FIRST_FRAME_TIMEOUT, async {
            let mut response = http.media_stream(&segments, &query).await.ok()?;
            loop {
                let chunk = response.chunk().await.ok()??;
                if let Some(frame) = parts.push(&chunk).ok()? {
                    return Some((response, frame));
                }
            }
        })
        .await;
        match first {
            Err(_) => return DeviceEvent::NoVideo,
            Ok(None) if !*primed.borrow() => return DeviceEvent::VideoFailed,
            Ok(None) => {}
            Ok(Some((mut response, frame))) => {
                frames.send_replace(Arc::new(frame));
                primed.send_replace(true);
                // A still screen sends nothing, so only the end of the answer ends this.
                while let Ok(Some(chunk)) = response.chunk().await {
                    match parts.push(&chunk) {
                        Ok(Some(frame)) => {
                            frames.send_replace(Arc::new(frame));
                        }
                        Ok(None) => {}
                        Err(()) => return DeviceEvent::VideoFailed,
                    }
                }
            }
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

/// A binary message of the input socket.
fn parse(message: &[u8], admitted: &mut bool, unavailable: &mut bool) -> Vec<DeviceEvent> {
    let Some((&tag, payload)) = message.split_first() else {
        return Vec::new();
    };
    let input = |admitted: bool, unavailable: bool| DeviceEvent::Input {
        connected: admitted && !unavailable,
        detail: unavailable.then(|| "Simulator input is unavailable".to_owned()),
    };
    match tag {
        ADMITTED_TAG => {
            *admitted = true;
            vec![input(true, *unavailable)]
        }
        SCREEN_CONFIG_TAG => {
            let Ok(config) = serde_json::from_slice::<Value>(payload) else {
                return Vec::new();
            };
            let number = |key: &str| config.get(key).and_then(Value::as_f64).unwrap_or(0.);
            *unavailable = config.get("inputUnavailable").and_then(Value::as_bool) == Some(true);
            let orientation = match config.get("orientation").and_then(Value::as_str) {
                Some("landscape_left") => Orientation::LandscapeLeft,
                Some("portrait_upside_down") => Orientation::UpsideDown,
                Some("landscape_right") => Orientation::LandscapeRight,
                _ => Orientation::Portrait,
            };
            vec![
                input(*admitted, *unavailable),
                DeviceEvent::Screen(ScreenConfig {
                    width: number("width"),
                    height: number("height"),
                    orientation,
                    input_unavailable: *unavailable,
                }),
            ]
        }
        _ => Vec::new(),
    }
}

async fn input_socket(
    http: &EnvironmentHttp,
    target: &DeviceStreamTarget,
    mut input: mpsc::UnboundedReceiver<Vec<u8>>,
    mut primed: watch::Receiver<bool>,
    events: &mpsc::UnboundedSender<DeviceEvent>,
) -> DeviceEvent {
    if primed.wait_for(|primed| *primed).await.is_err() {
        return DeviceEvent::VideoFailed;
    }
    let mut segments = HELPER.to_vec();
    segments.push("ws");
    let mut refusals = 0;
    loop {
        let detail = match socket(http, target, &segments, &mut input, events).await {
            Ok(Some((LEASE_ENDED_CODE, reason))) => {
                return DeviceEvent::LeaseEnded((!reason.is_empty()).then_some(reason));
            }
            Ok(close) => {
                refusals = 0;
                close.map(|(code, reason)| {
                    if reason.is_empty() {
                        format!("closed {code}")
                    } else {
                        reason
                    }
                })
            }
            Err(()) => {
                refusals += 1;
                Some("input socket refused".to_owned())
            }
        };
        let _ = events.send(DeviceEvent::Input {
            connected: false,
            detail,
        });
        // A server that keeps refusing is not asked for ever.
        if refusals >= MAX_REFUSALS {
            return std::future::pending().await;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

/// One connection of the input socket. `Ok` holds how the server closed it, `Err` that it could
/// not be opened.
async fn socket(
    http: &EnvironmentHttp,
    target: &DeviceStreamTarget,
    segments: &[&str],
    input: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    events: &mpsc::UnboundedSender<DeviceEvent>,
) -> Result<Option<(u16, String)>, ()> {
    let ticket = http.media_ticket().await.map_err(|_: HttpError| ())?;
    let mut url = http.socket_path(segments);
    url.query_pairs_mut()
        .append_pair("device", &target.device_id)
        .append_pair("hostId", &target.host_id)
        .append_pair("wsTicket", &ticket);
    // The URL holds the ticket, so no error that could name it is kept.
    let mut socket = super::tls::open_socket(&url, None, false)
        .await
        .map_err(|_: SocketError| ())?;
    // Touches made for the last connection are not meant for this one.
    while input.try_recv().is_ok() {}
    let (mut admitted, mut unavailable) = (false, false);
    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    for event in parse(&bytes, &mut admitted, &mut unavailable) {
                        let _ = events.send(event);
                    }
                }
                Some(Ok(Message::Close(close))) => {
                    return Ok(close.map(|close| (close.code.into(), close.reason.to_string())));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Ok(None),
            },
            message = input.recv() => match message {
                Some(message) if admitted && !unavailable => {
                    if socket.send(Message::Binary(message.into())).await.is_err() {
                        return Ok(None);
                    }
                }
                Some(_) => {}
                None => return Ok(None),
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn part(body: &str) -> String {
        let length = body.len();
        format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {length}\r\n\r\n{body}\r\n")
    }

    #[test]
    fn keeps_the_newest_frame_of_what_has_arrived() {
        let mut parts = Parts::default();
        let all = format!("{}{}", part("one"), part("two"));
        let (start, end) = all.split_at(all.len() - 3);
        assert_eq!(parts.push(start.as_bytes()), Ok(Some(b"one".to_vec())));
        assert_eq!(parts.push(end.as_bytes()), Ok(Some(b"two".to_vec())));
        let both = format!("{}{}", part("three"), part("four"));
        assert_eq!(parts.push(both.as_bytes()), Ok(Some(b"four".to_vec())));
        assert!(parts.0.is_empty());
        assert_eq!(Parts::default().push(b"--frame\r\n\r\nbody"), Err(()));
    }

    #[test]
    fn takes_input_only_once_admitted_and_available() {
        let (mut admitted, mut unavailable) = (false, false);
        let mut read = |message: &[u8]| parse(message, &mut admitted, &mut unavailable);
        let config = br#"X{"width":390,"height":844,"orientation":"landscape_left"}"#;
        let mut config = config.to_vec();
        config[0] = SCREEN_CONFIG_TAG;
        let screen = ScreenConfig {
            width: 390.,
            height: 844.,
            orientation: Orientation::LandscapeLeft,
            input_unavailable: false,
        };
        let input = |connected| DeviceEvent::Input {
            connected,
            detail: None,
        };
        assert_eq!(read(&config), [input(false), DeviceEvent::Screen(screen)]);
        assert_eq!(read(&[ADMITTED_TAG]), [input(true)]);
        assert_eq!(read(&[0x90, b'{', b'}']), []);
    }
}

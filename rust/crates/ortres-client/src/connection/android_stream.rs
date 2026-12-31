//! An Android device's screen and input (`client-runtime/src/device/stream.ts`): serve-emu's
//! socket, which carries H.264 in Annex B form one way and JSON input the other. Every packet the
//! picture needs comes in order; when the viewer falls behind, what is queued for it ends in
//! `Lost` and the picture starts again at a key frame.

use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use reqwest::Method;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::{AbortOnDrop, DeviceEvent, DeviceStreamTarget, EnvironmentHttp, HttpError};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_REFUSALS: u32 = 3;
const MAX_PACKET_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROBE_BYTES: usize = 64 * 1024;
/// Packets the viewer may be behind.
const QUEUE: usize = 32;
const HEAD_BYTES: usize = 16;
const VENDOR: [&str; 4] = ["api", "device-hub", "vendor", "serve-emu"];

/// What the picture socket sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AndroidVideo {
    /// The encoder starts again, at another size perhaps.
    Restart,
    /// Packets were dropped; nothing before the next key frame can be decoded.
    Lost,
    Packet {
        data: Vec<u8>,
        /// Whether it is a key frame, when the server says so.
        key: Option<bool>,
    },
}

/// One viewer of one device. Dropping it closes the socket.
pub struct AndroidStream {
    input: mpsc::UnboundedSender<String>,
    _task: AbortOnDrop,
}

impl AndroidStream {
    pub fn start(
        http: EnvironmentHttp,
        target: DeviceStreamTarget,
        runtime: &tokio::runtime::Handle,
    ) -> (
        Self,
        mpsc::Receiver<AndroidVideo>,
        mpsc::UnboundedReceiver<DeviceEvent>,
    ) {
        let (input, outgoing) = mpsc::unbounded_channel();
        let (events, receiver) = mpsc::unbounded_channel();
        let (video, packets) = mpsc::channel(QUEUE);
        let task = runtime.spawn(run(http, target, outgoing, video, events));
        let stream = Self {
            input,
            _task: AbortOnDrop(task),
        };
        (stream, packets, receiver)
    }

    /// Sends one message of serve-emu's socket.
    pub fn send(&self, message: &Value) {
        let _ = self.input.send(message.to_string());
    }
}

/// A binary message without serve-emu's `SEMU` head, when it has one.
fn packet(message: &[u8]) -> AndroidVideo {
    let semu = message.len() > HEAD_BYTES && message.starts_with(b"SEMU\x01");
    let (key, data) = if semu {
        (Some(message[5] & 1 != 0), &message[HEAD_BYTES..])
    } else {
        (None, message)
    };
    AndroidVideo::Packet {
        data: data.to_vec(),
        key,
    }
}

fn is_restart(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .is_ok_and(|message| message["type"].as_str() == Some("video-session"))
}

/// Whether the server's answer about a device says that its picture only goes over WebRTC.
fn is_webrtc(status: u16, body: &[u8]) -> bool {
    let Ok(answer) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let settings = match &answer["streamSettings"] {
        Value::Null => &answer["stream"],
        settings => settings,
    };
    (200..300).contains(&status) && settings["transport"].as_str() == Some("webrtc")
}

/// Queues what the viewer takes; a full queue drops until there is room for `Lost`.
fn queue(video: &mpsc::Sender<AndroidVideo>, lost: &mut bool, next: AndroidVideo) {
    if *lost {
        if video.try_send(AndroidVideo::Lost).is_err() {
            return;
        }
        *lost = false;
    }
    if video.try_send(next).is_err() {
        *lost = true;
    }
}

async fn run(
    http: EnvironmentHttp,
    target: DeviceStreamTarget,
    mut input: mpsc::UnboundedReceiver<String>,
    video: mpsc::Sender<AndroidVideo>,
    events: mpsc::UnboundedSender<DeviceEvent>,
) {
    if webrtc_only(&http, &target).await {
        let _ = events.send(DeviceEvent::WebRtcOnly);
        return;
    }
    let mut refusals = 0;
    loop {
        let detail = match socket(&http, &target, &mut input, &video, &events).await {
            Ok(close) => {
                refusals = 0;
                close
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
            let _ = events.send(DeviceEvent::VideoFailed);
            return;
        }
        if video.send(AndroidVideo::Restart).await.is_err() {
            return;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

async fn webrtc_only(http: &EnvironmentHttp, target: &DeviceStreamTarget) -> bool {
    let mut segments = VENDOR.to_vec();
    segments.push("api");
    let query = [
        ("device", target.device_id.as_str()),
        ("hostId", target.host_id.as_str()),
    ];
    let answer: Result<_, HttpError> = http
        .media(
            Method::GET,
            &segments,
            &query,
            None,
            MAX_PROBE_BYTES,
            PROBE_TIMEOUT,
        )
        .await;
    answer.is_ok_and(|(status, body)| is_webrtc(status, &body))
}

/// One connection. `Ok` holds why it closed, `Err` that it could not be opened.
async fn socket(
    http: &EnvironmentHttp,
    target: &DeviceStreamTarget,
    input: &mut mpsc::UnboundedReceiver<String>,
    video: &mpsc::Sender<AndroidVideo>,
    events: &mpsc::UnboundedSender<DeviceEvent>,
) -> Result<Option<String>, ()> {
    let ticket = http.media_ticket().await.map_err(|_: HttpError| ())?;
    let mut segments = VENDOR.to_vec();
    segments.push("ws");
    let mut url = http.socket_path(&segments);
    url.query_pairs_mut()
        .append_pair("device", &target.device_id)
        .append_pair("frame-meta", "1")
        .append_pair("hostId", &target.host_id)
        .append_pair("wsTicket", &ticket);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_PACKET_BYTES))
        .max_frame_size(Some(MAX_PACKET_BYTES));
    // The URL holds the ticket, so no error that could name it is kept.
    let mut socket = super::tls::open_socket(&url, Some(config), false)
        .await
        .map_err(|_: SocketError| ())?;
    // Touches made for the last connection are not meant for this one.
    while input.try_recv().is_ok() {}
    let _ = events.send(DeviceEvent::Input {
        connected: true,
        detail: None,
    });
    let mut lost = false;
    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Binary(bytes))) => queue(video, &mut lost, packet(&bytes)),
                Some(Ok(Message::Text(text))) if is_restart(&text) => {
                    if video.send(AndroidVideo::Restart).await.is_err() {
                        return Ok(None);
                    }
                    lost = false;
                }
                Some(Ok(Message::Close(close))) => {
                    return Ok(close.map(|close| {
                        if close.reason.is_empty() {
                            format!("closed {}", u16::from(close.code))
                        } else {
                            close.reason.to_string()
                        }
                    }));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Ok(None),
            },
            message = input.recv() => match message {
                Some(message) => {
                    if socket.send(Message::Text(message.into())).await.is_err() {
                        return Ok(None);
                    }
                }
                None => return Ok(None),
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_head_of_a_packet() {
        let mut message = b"SEMU\x01\x01\0\0\0\0\0\0\0\0\0\x07".to_vec();
        message.extend_from_slice(&[0, 0, 1, 0x65]);
        let data = vec![0, 0, 1, 0x65];
        let key = Some(true);
        assert_eq!(packet(&message), AndroidVideo::Packet { data, key });
        let data = vec![0, 0, 1, 0x41];
        let bare = packet(&data);
        assert_eq!(bare, AndroidVideo::Packet { data, key: None });
    }

    #[test]
    fn knows_what_the_server_says() {
        assert!(is_restart(r#"{"type":"video-session"}"#));
        assert!(!is_restart(r#"{"type":"clipboard"}"#));
        assert!(is_webrtc(200, br#"{"stream":{"transport":"webrtc"}}"#));
        assert!(is_webrtc(
            200,
            br#"{"streamSettings":{"transport":"webrtc"}}"#
        ));
        assert!(!is_webrtc(200, br#"{"stream":{"transport":"ws"}}"#));
        assert!(!is_webrtc(404, br#"{"stream":{"transport":"webrtc"}}"#));
    }

    #[test]
    fn says_that_packets_were_dropped() {
        let (video, mut packets) = mpsc::channel(2);
        let mut lost = false;
        for _ in 0..4 {
            queue(&video, &mut lost, AndroidVideo::Restart);
        }
        assert!(lost);
        assert_eq!(packets.try_recv(), Ok(AndroidVideo::Restart));
        assert_eq!(packets.try_recv(), Ok(AndroidVideo::Restart));
        queue(&video, &mut lost, AndroidVideo::Restart);
        assert_eq!(packets.try_recv(), Ok(AndroidVideo::Lost));
        assert_eq!(packets.try_recv(), Ok(AndroidVideo::Restart));
    }
}

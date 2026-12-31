//! The server browser's stream, `preview/serverBrowserStream.ts` and the retries of
//! `ServerBrowserSurface.tsx`: JPEG frames come down, input goes up.
//!
//! The server keeps one frame on its way and waits for [`PreviewStream::ack`], so a viewer that
//! acknowledges a frame only when it has drawn it never falls behind.

use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use reqwest::Method;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::{AbortOnDrop, EnvironmentHttp, HttpError};

const PATH: [&str; 3] = ["api", "preview-stream", "ws"];
const GONE_CODE: u16 = 4404;
const HOST_SETUP_CODE: u16 = 4503;
const MAX_REFUSALS: u32 = 3;
const ACK: &str = r#"{"type":"ack"}"#;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ANSWER_BYTES: usize = 64 * 1024;

/// Which tab to watch and how large a picture to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewStreamTarget {
    pub thread_id: String,
    pub tab_id: String,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Controller {
    Agent,
    You,
    AnotherViewer,
    Unclaimed,
}

/// A dialog the page holds open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageDialog {
    pub message: String,
    pub default_value: String,
    pub prompts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewControl {
    pub can_operate: bool,
    pub controller: Controller,
    pub dialog: Option<PageDialog>,
}

impl PreviewControl {
    /// Whether the server takes input of this kind from this viewer.
    pub fn accepts(&self, kind: &str) -> bool {
        self.can_operate && (kind == "takeControl" || self.controller == Controller::You)
    }
}

/// What the server's host lacks to run its browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostNeed {
    Sandbox,
    Libraries,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreviewEvent {
    /// A new attempt; what the last connection said no longer holds.
    Connecting,
    Connected,
    Frame(Vec<u8>),
    /// The page's size in CSS pixels, which input positions count in.
    Viewport {
        width: f64,
        height: f64,
    },
    Control(PreviewControl),
    Pointer {
        x: f64,
        y: f64,
    },
    Clipboard(String),
    Download {
        id: String,
        file_name: String,
    },
    FileChooser {
        id: String,
        multiple: bool,
    },
    FileChooserClosed(String),
    Popup(String),
    /// The stream ended and stays ended until it is started again.
    HostSetup {
        need: HostNeed,
        command: String,
    },
    Refused,
    Gone,
}

/// One viewer of one tab. Dropping it closes the socket.
pub struct PreviewStream {
    outgoing: mpsc::UnboundedSender<String>,
    _task: AbortOnDrop,
}

impl PreviewStream {
    /// Connects on `runtime` and keeps connecting until the stream ends for good.
    pub fn start(
        http: EnvironmentHttp,
        target: PreviewStreamTarget,
        runtime: &tokio::runtime::Handle,
    ) -> (Self, mpsc::UnboundedReceiver<PreviewEvent>) {
        let (outgoing, input) = mpsc::unbounded_channel();
        let (events, receiver) = mpsc::unbounded_channel();
        let task = runtime.spawn(run(http, target, input, events));
        let stream = Self {
            outgoing,
            _task: AbortOnDrop(task),
        };
        (stream, receiver)
    }

    /// Sends one input message; lost while there is no connection.
    pub fn send(&self, input: &Value) {
        let _ = self.outgoing.send(input.to_string());
    }

    /// Asks for the next frame.
    pub fn ack(&self) {
        let _ = self.outgoing.send(ACK.to_owned());
    }
}

/// What a page's file picker did not take.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UploadError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Request(#[from] HttpError),
}

impl EnvironmentHttp {
    /// A file the page downloaded, which stays on the server until it is read.
    pub async fn preview_download(
        &self,
        thread_id: &str,
        tab_id: &str,
        id: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, HttpError> {
        let segments = ["api", "preview-stream", "download"];
        let query = [("threadId", thread_id), ("tabId", tab_id), ("id", id)];
        let (status, body) = self
            .media(
                Method::GET,
                &segments,
                &query,
                None,
                max_bytes,
                TRANSFER_TIMEOUT,
            )
            .await?;
        if status == 200 {
            return Ok(body);
        }
        Err(HttpError::UndeclaredStatus {
            url: segments.join("/"),
            status,
        })
    }

    /// Answers the page's file picker; no files cancels it.
    pub async fn preview_upload(
        &self,
        thread_id: &str,
        tab_id: &str,
        chooser: &str,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<(), UploadError> {
        let mut bytes = [0; 16];
        let boundary = match getrandom::fill(&mut bytes) {
            Ok(()) => format!("ortres-{:032x}", u128::from_le_bytes(bytes)),
            Err(_) => "ortres-preview-upload".to_owned(),
        };
        let segments = ["api", "preview-stream", "upload"];
        let query = [
            ("threadId", thread_id),
            ("tabId", tab_id),
            ("chooser", chooser),
        ];
        let body = (
            format!("multipart/form-data; boundary={boundary}"),
            multipart(&boundary, &files),
        );
        let (status, answer) = self
            .media(
                Method::POST,
                &segments,
                &query,
                Some(body),
                MAX_ANSWER_BYTES,
                TRANSFER_TIMEOUT,
            )
            .await?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&answer).trim().to_owned();
        Err(UploadError::Refused(if text.is_empty() {
            "The upload was refused.".to_owned()
        } else {
            text
        }))
    }
}

/// One `file` part per file, as `FormData` sends them.
fn multipart(boundary: &str, files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, bytes) in files {
        let name = name
            .replace('\r', "%0D")
            .replace('\n', "%0A")
            .replace('"', "%22");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// How one connection ended.
#[derive(Debug, Default)]
struct Ended {
    opened: bool,
    /// The upgrade or the ticket was refused.
    refused: bool,
    code: Option<u16>,
    reason: String,
    /// A frame or the page's size arrived.
    streamed: bool,
}

#[derive(Debug, PartialEq)]
enum Next {
    Retry(Duration),
    Stop(PreviewEvent),
}

#[derive(Debug, Default)]
struct Retries {
    failures: u32,
    refusals: u32,
}

impl Retries {
    fn after(&mut self, ended: &Ended) -> Next {
        if ended.streamed {
            *self = Self::default();
        }
        match ended.code {
            Some(GONE_CODE) => return Next::Stop(PreviewEvent::Gone),
            Some(HOST_SETUP_CODE) => return Next::Stop(host_setup(&ended.reason)),
            _ => {}
        }
        if ended.refused || matches!(ended.code, Some(1008 | 4401)) {
            self.refusals += 1;
            if self.refusals >= MAX_REFUSALS {
                return Next::Stop(PreviewEvent::Refused);
            }
            let delay = match self.refusals {
                1 => 0,
                refusals => 1_000 << (refusals - 1),
            };
            return Next::Retry(Duration::from_millis(delay));
        }
        let delay = (500u64 << self.failures.min(5)).min(10_000);
        self.failures += 1;
        Next::Retry(Duration::from_millis(delay))
    }
}

fn host_setup(reason: &str) -> PreviewEvent {
    let reason: Value = serde_json::from_str(reason).unwrap_or(Value::Null);
    let need = match reason.get("need").and_then(Value::as_str) {
        Some("libraries") => HostNeed::Libraries,
        _ => HostNeed::Sandbox,
    };
    let command = reason
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("sudo npx t3 browser setup")
        .to_owned();
    PreviewEvent::HostSetup { need, command }
}

/// A text message of the server; `None` for one this client has no use for.
fn parse(text: &str) -> Option<PreviewEvent> {
    let message: Value = serde_json::from_str(text).ok()?;
    let text = |key: &str| Some(message.get(key)?.as_str()?.to_owned());
    let number = |key: &str| message.get(key)?.as_f64();
    let flag = |key: &str| message.get(key)?.as_bool();
    Some(match message.get("type")?.as_str()? {
        "viewport" => PreviewEvent::Viewport {
            width: number("width")?,
            height: number("height")?,
        },
        "control" => {
            let controller = match message.get("controller")?.as_str()? {
                "agent" => Controller::Agent,
                "you" => Controller::You,
                "another-viewer" => Controller::AnotherViewer,
                "unclaimed" => Controller::Unclaimed,
                _ => return None,
            };
            let dialog = match message.get("dialog")? {
                Value::Null => None,
                dialog => Some(PageDialog {
                    message: dialog.get("message")?.as_str()?.to_owned(),
                    default_value: dialog.get("defaultValue")?.as_str()?.to_owned(),
                    prompts: dialog.get("type")?.as_str()? == "prompt",
                }),
            };
            PreviewEvent::Control(PreviewControl {
                can_operate: flag("canOperate")?,
                controller,
                dialog,
            })
        }
        "pointer" => PreviewEvent::Pointer {
            x: number("x")?,
            y: number("y")?,
        },
        "clipboard" => PreviewEvent::Clipboard(text("text")?),
        "download" => PreviewEvent::Download {
            id: text("id")?,
            file_name: text("fileName")?,
        },
        "fileChooser" => PreviewEvent::FileChooser {
            id: text("id")?,
            multiple: flag("multiple")?,
        },
        "fileChooserClosed" => PreviewEvent::FileChooserClosed(text("id")?),
        "popup" => PreviewEvent::Popup(text("tabId")?),
        _ => return None,
    })
}

async fn run(
    http: EnvironmentHttp,
    target: PreviewStreamTarget,
    mut input: mpsc::UnboundedReceiver<String>,
    events: mpsc::UnboundedSender<PreviewEvent>,
) {
    let mut retries = Retries::default();
    loop {
        if events.send(PreviewEvent::Connecting).is_err() {
            return;
        }
        let ended = connection(&http, &target, &mut input, &events).await;
        match retries.after(&ended) {
            Next::Retry(delay) => tokio::time::sleep(delay).await,
            Next::Stop(event) => {
                let _ = events.send(event);
                return;
            }
        }
    }
}

async fn connection(
    http: &EnvironmentHttp,
    target: &PreviewStreamTarget,
    input: &mut mpsc::UnboundedReceiver<String>,
    events: &mpsc::UnboundedSender<PreviewEvent>,
) -> Ended {
    let mut ended = Ended::default();
    let ticket = match http.media_ticket().await {
        Ok(ticket) => ticket,
        Err(error) => {
            ended.refused = matches!(
                error,
                HttpError::AuthInvalid { .. }
                    | HttpError::ScopeRequired { .. }
                    | HttpError::Forbidden { .. }
            );
            return ended;
        }
    };
    let mut url = http.socket_path(&PATH);
    url.query_pairs_mut()
        .append_pair("threadId", &target.thread_id)
        .append_pair("tabId", &target.tab_id)
        .append_pair("maxWidth", &target.max_width.to_string())
        .append_pair("maxHeight", &target.max_height.to_string())
        .append_pair("wsTicket", &ticket);
    // The URL holds the ticket, so no error that could name it is kept.
    let mut socket = match tokio_tungstenite::connect_async(url.as_str()).await {
        Ok((socket, _)) => socket,
        Err(error) => {
            ended.refused = matches!(
                error,
                SocketError::Http(response) if matches!(response.status().as_u16(), 401 | 403)
            );
            return ended;
        }
    };
    ended.opened = true;
    // Input typed at the last connection is not meant for this one.
    while input.try_recv().is_ok() {}
    let _ = events.send(PreviewEvent::Connected);
    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Binary(frame))) => {
                    ended.streamed = true;
                    let _ = events.send(PreviewEvent::Frame(frame.to_vec()));
                }
                Some(Ok(Message::Text(text))) => {
                    if let Some(event) = parse(&text) {
                        ended.streamed |= matches!(event, PreviewEvent::Viewport { .. });
                        let _ = events.send(event);
                    }
                }
                Some(Ok(Message::Close(close))) => {
                    if let Some(close) = close {
                        ended.code = Some(close.code.into());
                        ended.reason = close.reason.to_string();
                    }
                    return ended;
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return ended,
            },
            text = input.recv() => match text {
                Some(text) => {
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        return ended;
                    }
                }
                None => return ended,
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::super::endpoint::Endpoint;
    use super::super::token::AccessToken;
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    fn ended(code: Option<u16>, refused: bool, streamed: bool) -> Ended {
        Ended {
            code,
            refused,
            streamed,
            ..Ended::default()
        }
    }

    #[test]
    fn retries_back_off_until_a_frame_arrives() {
        let mut retries = Retries::default();
        let mut after = |ended: Ended| retries.after(&ended);
        for delay in [500, 1_000, 2_000, 4_000, 8_000, 10_000, 10_000] {
            let next = Next::Retry(Duration::from_millis(delay));
            assert_eq!(after(ended(Some(1012), false, false)), next);
        }
        let next = Next::Retry(Duration::from_millis(500));
        assert_eq!(after(ended(None, false, true)), next);
    }

    #[test]
    fn three_refusals_end_the_stream() {
        let mut retries = Retries::default();
        let mut after = || retries.after(&ended(None, true, false));
        assert_eq!(after(), Next::Retry(Duration::ZERO));
        assert_eq!(after(), Next::Retry(Duration::from_secs(2)));
        assert_eq!(after(), Next::Stop(PreviewEvent::Refused));
    }

    #[test]
    fn a_closed_tab_and_a_host_that_needs_setup_end_the_stream() {
        let mut retries = Retries::default();
        assert_eq!(
            retries.after(&ended(Some(4404), false, false)),
            Next::Stop(PreviewEvent::Gone)
        );
        let reason = json!({ "need": "libraries", "command": "sudo apt install x" });
        let setup = Ended {
            code: Some(4503),
            reason: reason.to_string(),
            ..Ended::default()
        };
        assert_eq!(
            retries.after(&setup),
            Next::Stop(PreviewEvent::HostSetup {
                need: HostNeed::Libraries,
                command: "sudo apt install x".to_owned(),
            })
        );
    }

    #[test]
    fn reads_the_servers_messages() {
        let control = json!({
            "type": "control",
            "canOperate": true,
            "controller": "another-viewer",
            "generation": 3,
            "dialog": { "type": "prompt", "message": "Name?", "defaultValue": "a" },
        });
        assert_eq!(
            parse(&control.to_string()),
            Some(PreviewEvent::Control(PreviewControl {
                can_operate: true,
                controller: Controller::AnotherViewer,
                dialog: Some(PageDialog {
                    message: "Name?".to_owned(),
                    default_value: "a".to_owned(),
                    prompts: true,
                }),
            }))
        );
        assert_eq!(
            parse(r#"{"type":"viewport","width":1280,"height":800.5}"#),
            Some(PreviewEvent::Viewport {
                width: 1280.0,
                height: 800.5
            })
        );
        assert_eq!(parse(r#"{"type":"probe","x":1,"y":2}"#), None);
        assert_eq!(parse("not json"), None);
    }

    /// A server that hands out a ticket, streams one frame and reports what the viewer says.
    async fn serve(listener: TcpListener, said: mpsc::UnboundedSender<Option<String>>) {
        let (mut ticket, _) = listener.accept().await.unwrap();
        let mut request = [0; 2048];
        let read = ticket.read(&mut request).await.unwrap();
        assert!(request[..read].starts_with(b"POST /api/auth/websocket-ticket/media "));
        let body = r#"{"ticket":"t"}"#;
        let answer = format!(
            "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        ticket.write_all(answer.as_bytes()).await.unwrap();
        drop(ticket);
        let (viewer, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(viewer).await.unwrap();
        let frame = Message::Binary(vec![1, 2, 3].into());
        socket.send(frame).await.unwrap();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            said.send(Some(text.to_string())).unwrap();
        }
        said.send(None).unwrap();
    }

    #[tokio::test]
    async fn acknowledges_a_frame_when_asked_and_closes_when_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (said, mut heard) = mpsc::unbounded_channel();
        tokio::spawn(serve(listener, said));
        let http = EnvironmentHttp::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            Endpoint::parse(&address).unwrap(),
            AccessToken::new("token"),
        );
        let target = PreviewStreamTarget {
            thread_id: "thread".to_owned(),
            tab_id: "tab".to_owned(),
            max_width: 800,
            max_height: 600,
        };
        let runtime = tokio::runtime::Handle::current();
        let (stream, mut events) = PreviewStream::start(http, target, &runtime);
        for expected in [
            PreviewEvent::Connecting,
            PreviewEvent::Connected,
            PreviewEvent::Frame(vec![1, 2, 3]),
        ] {
            assert_eq!(events.recv().await, Some(expected));
        }
        stream.ack();
        assert_eq!(heard.recv().await, Some(Some(ACK.to_owned())));
        drop(stream);
        assert_eq!(heard.recv().await, Some(None));
    }

    #[test]
    fn writes_a_form_of_files() {
        let files = [("a\"b.txt".to_owned(), b"hi".to_vec())];
        assert_eq!(
            String::from_utf8(multipart("x", &files)).unwrap(),
            "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a%22b.txt\"\r\n\
             Content-Type: application/octet-stream\r\n\r\nhi\r\n--x--\r\n"
        );
        assert_eq!(multipart("x", &[]), b"--x--\r\n");
    }

    #[test]
    fn only_the_controller_may_send_input() {
        let control = |can_operate, controller| PreviewControl {
            can_operate,
            controller,
            dialog: None,
        };
        assert!(control(true, Controller::Agent).accepts("takeControl"));
        assert!(!control(true, Controller::Agent).accepts("mouse"));
        assert!(control(true, Controller::You).accepts("mouse"));
        assert!(!control(false, Controller::You).accepts("takeControl"));
    }
}

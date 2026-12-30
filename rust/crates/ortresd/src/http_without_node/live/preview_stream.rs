//! `/api/preview-stream/*`: the picture, the downloads and the uploads of a preview tab whose
//! browser runs in this server (`apps/server/src/preview/ServerBrowserStream.ts`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket};
use axum::http::{Method, Response, StatusCode};
use futures::{SinkExt as _, StreamExt as _};
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::super::Request;
use super::super::guest::form::{Limits, read_files};
use super::{Answer, CLOSE_LIMIT, Doors, MAX_MESSAGE_BYTES, Rest, access, close, text};
use crate::assets::asset_response::{asset_response_headers, file_response};
use crate::assets::asset_route::send;
use crate::guest_share_service::GuestShareAccessError;
use crate::preview::preview_browser_host::PreviewBrowserHostError;
use crate::preview::server_browser::viewer_state::js_number;
use crate::preview::server_browser::{
    AnswerFileChooserInput, AttachViewerInput, ChooserFile, FrameAck, ServerBrowserError,
    ServerBrowserViewer, ServerBrowserViewerOutput, SharedError,
};
use crate::socket::direct::choose_protocol;

pub(super) const PREFIX: &str = "/api/preview-stream";
pub(super) const UPLOAD: &str = "/api/preview-stream/upload";
const READ: &str = "orchestration:read";
const OPERATE: &str = "preview:operate";
/// `TAB_GONE_CODE`.
const TAB_GONE: (u16, &str) = (4404, "tab closed");
/// `PREVIEW_STREAM_HOST_SETUP_CLOSE_CODE`.
const HOST_SETUP: u16 = 4503;
const MAX_SOCKET_BUFFER_BYTES: usize = 8 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 20;
const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

/// `URLSearchParams.get`, with `""` for a missing one.
fn parameter(url: &Url, name: &str) -> String {
    let found = url.query_pairs().find(|(key, _)| key == name);
    found.map_or_else(String::new, |(_, value)| value.into_owned())
}

/// `intParam`.
fn size(url: &Url, name: &str, fallback: f64, max: f64) -> f64 {
    let value = js_trim(&parameter(url, name)).parse::<f64>();
    let value = value.ok().filter(|value| value.is_finite() && *value > 0.0);
    value.map_or(fallback, |value| (value + 0.5).floor().min(max))
}

fn not_found() -> Response<Body> {
    text(StatusCode::NOT_FOUND, "Not Found")
}

pub(super) async fn answer(doors: &Doors, request: &Request, rest: Rest) -> Answer {
    match (request.url.path(), rest) {
        ("/api/preview-stream/download", _) => download(doors, request).await,
        (UPLOAD, Rest::Body(body)) if request.parts.method == Method::POST => {
            upload(doors, request, body).await
        }
        (UPLOAD, _) => Ok(text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")),
        ("/api/preview-stream/ws", Rest::Socket(upgrade)) => {
            let signed = access::admit(&doors.sign_in, &request.read, READ).await?;
            let url = &request.url;
            let (thread_id, tab_id) = (parameter(url, "threadId"), parameter(url, "tabId"));
            if thread_id.is_empty() || tab_id.is_empty() {
                return Ok(not_found());
            }
            let can_operate = signed.may(OPERATE) && parameter(url, "interactive") != "false";
            let attached = match &doors.browser {
                Some(browser) => {
                    let input = AttachViewerInput {
                        thread_id,
                        tab_id,
                        max_width: size(url, "maxWidth", 1280.0, 7680.0),
                        max_height: size(url, "maxHeight", 800.0, 4320.0),
                        quality: size(url, "quality", 70.0, 100.0),
                        can_operate,
                    };
                    match browser.attach_viewer(input).await {
                        Ok(viewer) => Ok(viewer),
                        Err(ServerBrowserError::TabNotFound(_)) => {
                            Err((TAB_GONE.0, TAB_GONE.1.to_owned()))
                        }
                        Err(ServerBrowserError::Launch(error)) => {
                            let Some(reason) = host_setup(&error.cause) else {
                                tracing::warn!(cause = %error.cause, "server preview browser failed to start");
                                let message = "Service Unavailable";
                                return Ok(text(StatusCode::SERVICE_UNAVAILABLE, message));
                            };
                            Err((HOST_SETUP, reason))
                        }
                    }
                }
                None => Err((TAB_GONE.0, TAB_GONE.1.to_owned())),
            };
            let ended = signed.ended(false);
            // A refused upgrade reads as a failed sign-in to clients, so it is a close code.
            Ok(choose_protocol(&request.parts.headers, *upgrade)
                .max_message_size(MAX_MESSAGE_BYTES)
                .max_frame_size(MAX_MESSAGE_BYTES)
                .on_upgrade(move |client| async move {
                    let shown = async {
                        match attached {
                            Ok(viewer) => show(client, viewer, can_operate).await,
                            Err((code, reason)) => close(client, code, reason).await,
                        }
                    };
                    tokio::select! {
                        biased;
                        () = ended => {}
                        () = shown => {}
                    }
                }))
        }
        _ => Ok(not_found()),
    }
}

/// `encodeHostSetup`, for a host that Chrome cannot start on yet.
fn host_setup(cause: &SharedError) -> Option<String> {
    let (need, command) = match cause.downcast_ref::<PreviewBrowserHostError>()? {
        PreviewBrowserHostError::Sandbox(error) => ("sandbox", &error.setup_command),
        PreviewBrowserHostError::Libraries(error) => ("libraries", &error.setup_command),
        PreviewBrowserHostError::Root(_) => return None,
    };
    Some(json!({ "need": need, "command": command }).to_string())
}

/// `{ type, ...data }`. `None` for what is no message of its own.
fn message_of(output: &ServerBrowserViewerOutput) -> Option<Value> {
    use ServerBrowserViewerOutput as Output;
    let kind = output.tag();
    Some(match output {
        Output::Frame { .. } | Output::Gone | Output::Reconnect => return None,
        Output::Viewport { width, height } => {
            json!({ "type": kind, "width": js_number(*width), "height": js_number(*height) })
        }
        Output::Control {
            can_operate,
            controller,
            generation,
            dialog,
        } => json!({
            "type": kind,
            "canOperate": can_operate,
            "controller": controller,
            "generation": generation,
            "dialog": dialog.as_ref().map(|dialog| json!({
                "type": dialog.kind,
                "message": dialog.message,
                "defaultValue": dialog.default_value,
            })),
        }),
        Output::Probe { x, y, editable } => {
            json!({ "type": kind, "x": js_number(*x), "y": js_number(*y), "editable": editable })
        }
        Output::Clipboard { text } => json!({ "type": kind, "text": text }),
        Output::Pointer {
            phase,
            x,
            y,
            sequence,
        } => json!({
            "type": kind,
            "phase": phase,
            "x": js_number(*x),
            "y": js_number(*y),
            "sequence": sequence,
        }),
        Output::FileChooser {
            id,
            multiple,
            accept,
        } => json!({ "type": kind, "id": id, "multiple": multiple, "accept": accept }),
        Output::FileChooserClosed { id } => json!({ "type": kind, "id": id }),
        Output::Popup { tab_id } => json!({ "type": kind, "tabId": tab_id }),
        Output::Download {
            id,
            file_name,
            size_bytes,
        } => json!({ "type": kind, "id": id, "fileName": file_name, "sizeBytes": size_bytes }),
    })
}

/// The viewer reads too slowly, so its connection is cut.
struct TooSlow;

/// Chromium's ack for a frame waits for the viewer's `ack` message. Only one frame is on the wire
/// and only the newest waits behind it, so replies never queue behind stale images on a slow link.
struct Wire {
    messages: mpsc::UnboundedSender<Message>,
    unsent_bytes: Arc<AtomicUsize>,
    in_flight: Option<FrameAck>,
    pending: Option<(Vec<u8>, FrameAck)>,
    /// Acks and input that still run. They end with the viewer.
    work: JoinSet<()>,
}

impl Wire {
    fn write(&self, message: Message) -> Result<(), TooSlow> {
        let bytes = length(&message);
        if self.unsent_bytes.load(Ordering::Relaxed) + bytes > MAX_SOCKET_BUFFER_BYTES {
            return Err(TooSlow);
        }
        self.unsent_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.messages.send(message).map_err(|_| TooSlow)
    }

    fn send_frame(&mut self, data: Vec<u8>, ack: FrameAck) -> Result<(), TooSlow> {
        self.in_flight = Some(ack);
        self.write(Message::Binary(data.into()))
    }

    fn run(&mut self, work: impl Future<Output = ()> + Send + 'static) {
        while self.work.try_join_next().is_some() {}
        self.work.spawn(work);
    }

    /// `Some` with the close code that ends the picture.
    fn show(
        &mut self,
        output: ServerBrowserViewerOutput,
    ) -> Result<Option<(u16, &'static str)>, TooSlow> {
        match output {
            ServerBrowserViewerOutput::Gone => return Ok(Some(TAB_GONE)),
            ServerBrowserViewerOutput::Reconnect => return Ok(Some((1012, "reconnect"))),
            ServerBrowserViewerOutput::Frame { data, ack } => {
                if self.in_flight.is_none() {
                    self.send_frame(data, ack)?;
                } else if let Some((_, superseded)) = self.pending.replace((data, ack)) {
                    // Never sent, but Chromium still waits for its ack.
                    self.run(superseded());
                }
            }
            output => {
                if let Some(message) = message_of(&output) {
                    self.write(Message::Text(message.to_string().into()))?;
                }
            }
        }
        Ok(None)
    }

    fn acknowledged(&mut self) -> Result<(), TooSlow> {
        if let Some(ack) = self.in_flight.take() {
            self.run(ack());
        }
        match self.pending.take() {
            Some((data, ack)) => self.send_frame(data, ack),
            None => Ok(()),
        }
    }
}

fn length(message: &Message) -> usize {
    match message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) => bytes.len(),
        Message::Ping(_) | Message::Pong(_) | Message::Close(_) => 0,
    }
}

async fn show(client: WebSocket, viewer: ServerBrowserViewer, can_operate: bool) {
    let (mut to_client, mut from_client) = client.split();
    let (messages, mut to_send) = mpsc::unbounded_channel();
    let unsent_bytes = Arc::new(AtomicUsize::new(0));
    let mut wire = Wire {
        messages,
        unsent_bytes: Arc::clone(&unsent_bytes),
        in_flight: None,
        pending: None,
        work: JoinSet::new(),
    };
    // Apart from the rest, so that input still arrives while a message leaves slowly.
    let mut writing = std::pin::pin!(async move {
        while let Some(message) = to_send.recv().await {
            let bytes = length(&message);
            if to_client.send(message).await.is_err() {
                return None;
            }
            unsent_bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
        Some(to_client)
    });
    let (code, reason) = loop {
        let kept = tokio::select! {
            _ = &mut writing => return,
            output = viewer.output.take() => match wire.show(output) {
                Ok(Some(end)) => break end,
                Ok(None) => Ok(()),
                Err(slow) => Err(slow),
            },
            message = from_client.next() => {
                let message: Value = match message {
                    Some(Ok(Message::Text(text))) => serde_json::from_str(&text),
                    Some(Ok(Message::Binary(bytes))) => serde_json::from_slice(&bytes),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                }
                .unwrap_or_default();
                if message["type"] == "ack" {
                    wire.acknowledged()
                } else {
                    // Ownership serializes actions in the browser. Reading goes on, so that dialog
                    // replies and takeover can unblock an action already waiting on the page.
                    if can_operate {
                        wire.run(viewer.input(message));
                    }
                    Ok(())
                }
            }
        };
        if kept.is_err() {
            return;
        }
    };
    drop(wire);
    drop(viewer);
    let written = tokio::time::timeout(CLOSE_LIMIT, &mut writing).await;
    if let Ok(Some(to_client)) = written
        && let Ok(client) = to_client.reunite(from_client)
    {
        close(client, code, reason).await;
    }
}

async fn download(doors: &Doors, request: &Request) -> Answer {
    access::admit(&doors.sign_in, &request.read, READ).await?;
    let url = &request.url;
    let opened = doors.browser.as_ref().and_then(|browser| {
        browser.open_download(
            &parameter(url, "threadId"),
            &parameter(url, "tabId"),
            &parameter(url, "id"),
        )
    });
    let Some(opened) = opened else {
        return Ok(not_found());
    };
    let path = opened.path.to_string_lossy();
    let headers = asset_response_headers(&path, true, Some(&opened.file_name), None);
    let Some(response) = file_response(&path, headers).await else {
        let message = "Internal Server Error";
        return Ok(text(StatusCode::INTERNAL_SERVER_ERROR, message));
    };
    Ok(send(response, request.parts.method == Method::HEAD, None))
}

async fn upload(doors: &Doors, request: &Request, body: Body) -> Answer {
    access::admit(&doors.sign_in, &request.read, OPERATE).await?;
    let limits = Limits {
        parts: MAX_UPLOAD_FILES,
        part_bytes: MAX_UPLOAD_BYTES,
        total_bytes: MAX_UPLOAD_BYTES,
    };
    let kind = request.parts.headers.get("content-type");
    let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
    let files = match read_files(kind, &mut body.into_data_stream(), limits).await {
        Ok(files) => files,
        Err(GuestShareAccessError::Rejected) => return Ok(text(StatusCode::BAD_REQUEST, "")),
        Err(_) => return Ok(text(StatusCode::PAYLOAD_TOO_LARGE, "")),
    };
    let files = files.into_iter().map(|file| ChooserFile {
        name: file.name,
        mime_type: file.content_type,
        buffer: file.bytes,
    });
    let url = &request.url;
    let input = AnswerFileChooserInput {
        thread_id: parameter(url, "threadId"),
        tab_id: parameter(url, "tabId"),
        chooser_id: parameter(url, "chooser"),
        files: files.collect(),
    };
    let is_answered = match &doors.browser {
        Some(browser) => browser.answer_file_chooser(input).await,
        None => false,
    };
    if !is_answered {
        let message = "The page's file picker is no longer open.";
        return Ok(text(StatusCode::CONFLICT, message));
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::FutureExt as _;

    use super::*;

    #[test]
    fn keeps_one_frame_on_the_wire_and_the_newest_behind_it() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (messages, mut sent) = mpsc::unbounded_channel();
            let mut wire = Wire {
                messages,
                unsent_bytes: Arc::default(),
                in_flight: None,
                pending: None,
                work: JoinSet::new(),
            };
            let acked = Arc::new(Mutex::new(Vec::new()));
            let frame = |id: u8| {
                let acked = Arc::clone(&acked);
                let ack = move || {
                    let acked = Arc::clone(&acked);
                    async move { acked.lock().unwrap().push(id) }.boxed()
                };
                ServerBrowserViewerOutput::Frame {
                    data: vec![id],
                    ack: Arc::new(ack),
                }
            };
            for id in 1..=3 {
                assert!(matches!(wire.show(frame(id)), Ok(None)));
            }
            assert!(wire.acknowledged().is_ok());
            while wire.work.join_next().await.is_some() {}
            assert_eq!(*acked.lock().unwrap(), [2, 1]);
            let mut frames = Vec::new();
            while let Ok(Message::Binary(bytes)) = sent.try_recv() {
                frames.extend(bytes);
            }
            assert_eq!(frames, [1, 3]);
            let large = ServerBrowserViewerOutput::Clipboard {
                text: "x".repeat(MAX_SOCKET_BUFFER_BYTES),
            };
            assert!(wire.show(large).is_err());
        });
    }

    #[test]
    fn words_an_output_as_the_clients_read_it() {
        let download = ServerBrowserViewerOutput::Download {
            id: "d".to_owned(),
            file_name: "a.txt".to_owned(),
            size_bytes: 3,
        };
        let expected =
            json!({ "type": "download", "id": "d", "fileName": "a.txt", "sizeBytes": 3 });
        assert_eq!(message_of(&download), Some(expected));
        let viewport = ServerBrowserViewerOutput::Viewport {
            width: 1280.0,
            height: 800.5,
        };
        let text = message_of(&viewport).unwrap().to_string();
        assert_eq!(text, r#"{"type":"viewport","width":1280,"height":800.5}"#);
    }

    #[test]
    fn reads_a_size_as_node_does() {
        let url = Url::parse("http://a/?a=640.4&b=0&c=x&d=99999").unwrap();
        let sizes = ["a", "b", "c", "d", "e"].map(|name| size(&url, name, 800.0, 4320.0));
        assert_eq!(sizes, [640.0, 800.0, 800.0, 4320.0, 800.0]);
    }
}

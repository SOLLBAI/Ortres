//! `/ws/voice`: `apps/server/src/speech/stream.ts`. One socket owns one recording, which is written
//! down while it goes on.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use axum::http::StatusCode;
use futures::future::BoxFuture;
use futures::stream::SplitSink;
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::time::{sleep, timeout};

use super::super::Request;
use super::{Answer, Doors, MAX_MESSAGE_BYTES, Rest};
use crate::auth::owner::Answering;
use crate::auth::session_store::AuthWebSocketTicketUse;
use crate::proxy::status;
use crate::socket::direct::choose_protocol;
use crate::speech::local_speech::{LocalSpeech, MAX_CHUNK_BYTES, SpeechError, SpeechStream};
use crate::speech::request::{MAX_OPTIONS_BYTES, TranscriptionOptions};

/// `SPEECH_STREAM_PATH`.
pub(super) const PATH: &str = "/ws/voice";
const OPERATE: &str = "orchestration:operate";
const FAILED: &str = "Live transcription failed. Please try recording again.";

#[derive(Clone, Copy)]
struct Limits {
    /// A client that records sends all the time. Behind a proxy one that vanished never closes the
    /// server's side, so silence is the only sign of it.
    idle: Duration,
    whole: Duration,
}

const LIMITS: Limits = Limits {
    idle: Duration::from_secs(15),
    whole: Duration::from_secs(10 * 60),
};

/// What writes recordings down as they arrive. Its errors are logged and not sent.
trait Engine: Send + Sync {
    /// `SpeechService.startStream`.
    fn start(
        &self,
        options: TranscriptionOptions,
    ) -> BoxFuture<'_, Result<Box<dyn Recording>, String>>;
}

/// `SpeechStream`. What it holds is released when it is dropped, also in the middle of a call.
trait Recording: Send {
    /// The `revision` and the `text` of the update that answers these samples.
    fn feed(&mut self, samples: Bytes) -> BoxFuture<'_, Result<(u64, Value), String>>;
    fn finish(&mut self) -> BoxFuture<'_, Result<String, String>>;
}

fn in_words(error: SpeechError) -> String {
    format!("{error:?}")
}

impl Engine for LocalSpeech {
    fn start(
        &self,
        options: TranscriptionOptions,
    ) -> BoxFuture<'_, Result<Box<dyn Recording>, String>> {
        async move {
            let stream = self.start_stream(options).await.map_err(in_words)?;
            Ok(Box::new(stream) as Box<dyn Recording>)
        }
        .boxed()
    }
}

impl Recording for SpeechStream {
    fn feed(&mut self, samples: Bytes) -> BoxFuture<'_, Result<(u64, Value), String>> {
        async move { Self::feed(self, samples).await.map_err(in_words) }.boxed()
    }

    fn finish(&mut self) -> BoxFuture<'_, Result<String, String>> {
        async move { Self::finish(self).await.map_err(in_words) }.boxed()
    }
}

enum Command {
    Start(TranscriptionOptions),
    Finish,
}

/// `SpeechStreamCommand`.
fn command_of(text: &str) -> Option<Command> {
    let command: Value = serde_json::from_str(text).ok()?;
    match command.get("type")?.as_str()? {
        "start" => TranscriptionOptions::decode(command.get("options")?).map(Command::Start),
        "finish" => Some(Command::Finish),
        _ => None,
    }
}

struct Session {
    engine: Arc<dyn Engine>,
    client: SplitSink<WebSocket, Message>,
    recording: Option<Box<dyn Recording>>,
    ended: bool,
}

impl Session {
    /// A client that left is noticed by whoever reads from it.
    async fn send(&mut self, event: Value) {
        let event = Message::Text(event.to_string().into());
        let _ = self.client.send(event).await;
    }

    async fn end(&mut self, last: Value, code: u16, reason: &'static str) {
        self.ended = true;
        self.recording = None;
        self.send(last).await;
        let frame = CloseFrame {
            code,
            reason: Utf8Bytes::from_static(reason),
        };
        let _ = self.client.send(Message::Close(Some(frame))).await;
    }

    async fn receive(&mut self, frame: Message) {
        if self.ended {
            return;
        }
        let answered = match frame {
            Message::Text(text) => self.command(&text).await,
            Message::Binary(samples) => self.audio(samples).await,
            Message::Ping(_) | Message::Pong(_) | Message::Close(_) => Ok(()),
        };
        if let Err(message) = answered {
            let event = json!({ "type": "error", "message": message });
            self.end(event, 1008, "Speech stream ended").await;
        }
    }

    async fn command(&mut self, text: &str) -> Result<(), &'static str> {
        if text.len() > MAX_OPTIONS_BYTES {
            return Err("Invalid speech stream command.");
        }
        match command_of(text).ok_or(FAILED)? {
            Command::Start(_) if self.recording.is_some() => Err("Speech stream already started."),
            Command::Start(options) => {
                let recording = self.engine.start(options).await.map_err(failed)?;
                self.recording = Some(recording);
                self.send(json!({ "type": "ready" })).await;
                Ok(())
            }
            Command::Finish => {
                let recording = self.recording.as_mut();
                let recording = recording.ok_or("Start speech transcription before finishing.")?;
                let text = recording.finish().await.map_err(failed)?;
                let event = json!({ "type": "finished", "text": text });
                self.end(event, 1000, "").await;
                Ok(())
            }
        }
    }

    async fn audio(&mut self, samples: Bytes) -> Result<(), &'static str> {
        if samples.len() > MAX_CHUNK_BYTES {
            return Err("Speech audio chunk is too large.");
        }
        let recording = self.recording.as_mut();
        let recording = recording.ok_or("Start speech transcription before sending audio.")?;
        let (revision, text) = recording.feed(samples).await.map_err(failed)?;
        let event = json!({ "type": "update", "revision": revision, "text": text });
        self.send(event).await;
        Ok(())
    }
}

fn failed(cause: String) -> &'static str {
    tracing::error!(cause, "live transcription operation failed");
    FAILED
}

/// `runSpeechSocket`: takes the frames in the order they arrive, until a side ends.
async fn run(socket: WebSocket, engine: Arc<dyn Engine>, limits: Limits) {
    let (client, mut frames) = socket.split();
    let mut session = Session {
        engine,
        client,
        recording: None,
        ended: false,
    };
    let (queue, mut pending) = mpsc::channel(2);
    // Silence only counts while every frame that came has been answered.
    let unanswered = AtomicUsize::new(0);
    let activity = Notify::new();
    let work = async {
        while let Some(frame) = pending.recv().await {
            session.receive(frame).await;
            unanswered.fetch_sub(1, Ordering::Relaxed);
            activity.notify_one();
        }
    };
    let read = async {
        while let Some(Ok(frame)) = frames.next().await {
            if !matches!(frame, Message::Text(_) | Message::Binary(_)) {
                continue;
            }
            unanswered.fetch_add(1, Ordering::Relaxed);
            activity.notify_one();
            if queue.send(frame).await.is_err() {
                return;
            }
        }
    };
    let silence = async {
        loop {
            let heard = timeout(limits.idle, activity.notified()).await;
            if heard.is_err() && unanswered.load(Ordering::Relaxed) == 0 {
                return;
            }
        }
    };
    tokio::select! {
        () = work => {}
        () = read => {}
        () = silence => {}
        () = sleep(limits.whole) => {}
    }
}

pub(super) async fn answer(doors: &Doors, request: &Request, rest: Rest) -> Answer {
    let Some(voice) = super::super::voice::opened() else {
        return Ok(status(StatusCode::SERVICE_UNAVAILABLE));
    };
    let engine = Arc::new(voice.local.clone());
    answer_with(&doors.sign_in, request, rest, engine, LIMITS).await
}

async fn answer_with(
    sign_in: &Answering,
    request: &Request,
    rest: Rest,
    engine: Arc<dyn Engine>,
    limits: Limits,
) -> Answer {
    let Answering::Ortresd(routes) = sign_in else {
        return Ok(status(StatusCode::SERVICE_UNAVAILABLE));
    };
    let auth = routes.auth();
    let session =
        auth.authenticate_web_socket_upgrade(&request.read, AuthWebSocketTicketUse::Media);
    // Unlike the other routes here, Node says nothing beside the status.
    let Ok(session) = session.await else {
        return Ok(status(StatusCode::UNAUTHORIZED));
    };
    if !session.scopes.iter().any(|scope| scope == OPERATE) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let Rest::Socket(upgrade) = rest else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    Ok(choose_protocol(&request.parts.headers, *upgrade)
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| run(socket, engine, limits)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "voice_tests.rs"]
mod tests;

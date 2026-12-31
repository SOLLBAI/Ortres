//! `/ws/voice`: one recording that is written down while it goes on (`openSpeechStream`).

use std::collections::VecDeque;
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use tokio_tungstenite::tungstenite::Message;

use super::http::EnvironmentHttp;

/// `SPEECH_STREAM_MAX_CHUNK_BYTES`: one second of samples.
const MAX_CHUNK_BYTES: usize = 64_000;
/// How many chunks may wait for their update.
const WINDOW: usize = 2;
const SILENCE: Duration = Duration::from_secs(120);

/// What the recording sends.
#[derive(Debug)]
pub enum SpeechInput {
    Audio(Vec<u8>),
    Finish,
}

/// What the environment answers. `Finished` and `Failed` are the last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechEvent {
    Text {
        committed: String,
        tentative: String,
    },
    Finished(String),
    Failed(String),
}

const NO_CONNECTION: &str = "Could not connect to live transcription.";
const CLOSED: &str = "The voice connection closed. Please record again.";
const STOPPED: &str = "Live transcription stopped responding.";
const UNEXPECTED: &str = "Unexpected speech stream response.";
const NOT_SENT: &str = "Could not send microphone audio.";

/// The send window: audio waits until the chunks before it are answered.
#[derive(Default)]
struct Window {
    ready: bool,
    waiting: VecDeque<u8>,
    in_flight: usize,
    finishing: bool,
    finish_sent: bool,
}

enum Step {
    Go,
    Text(SpeechEvent),
    Done(String),
}

impl Window {
    /// The next frame that may be sent now.
    fn next(&mut self) -> Option<Message> {
        if !self.ready || self.finish_sent {
            return None;
        }
        if self.in_flight < WINDOW && !self.waiting.is_empty() {
            let length = self.waiting.len().min(MAX_CHUNK_BYTES);
            let chunk: Vec<u8> = self.waiting.drain(..length).collect();
            self.in_flight += 1;
            return Some(Message::Binary(chunk.into()));
        }
        if self.finishing && self.in_flight == 0 && self.waiting.is_empty() {
            self.finish_sent = true;
            return Some(Message::Text(
                json!({ "type": "finish" }).to_string().into(),
            ));
        }
        None
    }

    fn answer(&mut self, text: &str) -> Result<Step, String> {
        let unexpected = || UNEXPECTED.to_owned();
        let event: Value = serde_json::from_str(text).map_err(|_| unexpected())?;
        match event["type"].as_str() {
            Some("ready") if !self.ready => {
                self.ready = true;
                Ok(Step::Go)
            }
            Some("update") if self.in_flight > 0 => {
                self.in_flight -= 1;
                let text = &event["text"];
                let part = |key: &str| text[key].as_str().unwrap_or_default().to_owned();
                Ok(if text.is_object() {
                    Step::Text(SpeechEvent::Text {
                        committed: part("committed"),
                        tentative: part("tentative"),
                    })
                } else {
                    Step::Go
                })
            }
            Some("finished") if self.finish_sent => {
                let text = event["text"].as_str().ok_or_else(unexpected)?;
                Ok(Step::Done(text.to_owned()))
            }
            Some("error") => Err(event["message"].as_str().unwrap_or(UNEXPECTED).to_owned()),
            _ => Err(unexpected()),
        }
    }

    /// Whether an answer is owed, so that silence means something.
    fn is_waiting(&self) -> bool {
        !self.ready || self.in_flight > 0 || self.finish_sent
    }
}

impl EnvironmentHttp {
    /// Runs one live transcription until the environment has the text or something fails.
    /// Dropping the sender of `input` cancels it.
    pub async fn speech_stream(
        &self,
        options: Value,
        mut input: mpsc::UnboundedReceiver<SpeechInput>,
        events: mpsc::UnboundedSender<SpeechEvent>,
    ) {
        let last = match self.speech_session(options, &mut input, &events).await {
            Ok(Some(text)) => SpeechEvent::Finished(text),
            Ok(None) => return,
            Err(message) => SpeechEvent::Failed(message),
        };
        let _ = events.send(last);
    }

    async fn speech_session(
        &self,
        options: Value,
        input: &mut mpsc::UnboundedReceiver<SpeechInput>,
        events: &mpsc::UnboundedSender<SpeechEvent>,
    ) -> Result<Option<String>, String> {
        let ticket = self
            .media_ticket()
            .await
            .map_err(|_| NO_CONNECTION.to_owned())?;
        let mut url = self.socket_path(&["ws", "voice"]);
        url.query_pairs_mut().append_pair("wsTicket", &ticket);
        // The URL holds the ticket, so no error that could name it is kept.
        let mut socket = super::tls::open_socket(&url, None, false)
            .await
            .map_err(|_| NO_CONNECTION.to_owned())?;
        let start = json!({ "type": "start", "options": options }).to_string();
        socket
            .send(Message::Text(start.into()))
            .await
            .map_err(|_| CLOSED.to_owned())?;
        let mut window = Window::default();
        let mut deadline = Instant::now() + SILENCE;
        loop {
            while let Some(frame) = window.next() {
                socket.send(frame).await.map_err(|_| NOT_SENT.to_owned())?;
                deadline = Instant::now() + SILENCE;
            }
            tokio::select! {
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        deadline = Instant::now() + SILENCE;
                        match window.answer(&text)? {
                            Step::Go => {}
                            Step::Text(event) => { let _ = events.send(event); }
                            Step::Done(text) => return Ok(Some(text)),
                        }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    _ => return Err(CLOSED.to_owned()),
                },
                sent = input.recv(), if !window.finishing => match sent {
                    Some(SpeechInput::Audio(samples)) => window.waiting.extend(samples),
                    Some(SpeechInput::Finish) => window.finishing = true,
                    None => return Ok(None),
                },
                () = sleep_until(deadline), if window.is_waiting() => {
                    return Err(STOPPED.to_owned());
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn kind(frame: Option<Message>) -> (bool, usize) {
        match frame {
            Some(Message::Binary(bytes)) => (false, bytes.len()),
            Some(Message::Text(_)) => (true, 0),
            _ => panic!("no frame"),
        }
    }

    #[test]
    fn keeps_two_chunks_in_flight_and_finishes_after_the_last_answer() {
        let mut window = Window::default();
        window.waiting.extend(vec![0; MAX_CHUNK_BYTES * 2 + 4]);
        assert!(
            window.next().is_none(),
            "nothing before the server is ready"
        );
        assert!(matches!(window.answer(r#"{"type":"ready"}"#), Ok(Step::Go)));
        assert_eq!(kind(window.next()), (false, MAX_CHUNK_BYTES));
        assert_eq!(kind(window.next()), (false, MAX_CHUNK_BYTES));
        assert!(window.next().is_none());
        window.finishing = true;
        let update = r#"{"type":"update","revision":1,"text":{"committed":"a","tentative":"b"}}"#;
        assert!(matches!(window.answer(update), Ok(Step::Text(_))));
        assert_eq!(kind(window.next()), (false, 4));
        assert!(window.next().is_none());
        let quiet = r#"{"type":"update","revision":2,"text":null}"#;
        assert!(matches!(window.answer(quiet), Ok(Step::Go)));
        assert!(matches!(window.answer(quiet), Ok(Step::Go)));
        assert_eq!(kind(window.next()), (true, 0));
        let done = r#"{"type":"finished","text":"ab"}"#;
        assert!(matches!(window.answer(done), Ok(Step::Done(text)) if text == "ab"));
    }
}

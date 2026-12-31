//! One recording of the message box, from the press to the text. Follows the states of
//! `VoiceInputController`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::*;
use serde_json::Value;

use super::super::composer::state::{Composer, preference};
use super::mic::{self, Open, OpenError, Recording, Sink};
use super::pcm::{self, Capture, Fault};
use super::{DESTINATION, api, setup, strings as copy};
use crate::data::DataError;
use crate::live::{self, Live};

/// How often the meter and the clock are drawn while recording.
const TICK: Duration = Duration::from_millis(50);
pub(super) const BARS: usize = 24;
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The one microphone: held while any message box records.
struct Busy;

impl Global for Busy {}

/// What the pill says when something failed, and what its button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub label: &'static str,
    pub detail: String,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Record once more.
    Again,
    /// Send the same recording once more.
    Retry,
    Settings,
}

impl Failure {
    fn new(label: &'static str, detail: impl Into<String>, action: Action) -> Self {
        Self {
            label,
            detail: detail.into(),
            action,
        }
    }
}

#[derive(Default)]
pub enum Phase {
    #[default]
    Idle,
    /// Asking the server whether it can transcribe; the microphone is still closed.
    Starting,
    Recording {
        since: Instant,
        sink: Sink,
        /// Dropped to release the microphone.
        microphone: Recording,
        levels: [f32; BARS],
    },
    Transcribing,
    Failed(Failure),
}

pub struct Voice {
    pub(super) phase: Phase,
    /// Counts presses, so that a late answer of a cancelled one changes nothing.
    attempt: u64,
    /// What the last failed request sent, for Retry.
    kept: Option<Vec<u8>>,
    /// The language the text is spaced for.
    language: String,
    pub(super) open: Open,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            attempt: 0,
            kept: None,
            language: "auto".to_owned(),
            open: mic::open,
        }
    }
}

impl Voice {
    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::Recording { .. } | Phase::Transcribing
        )
    }
}

/// Why the server cannot transcribe now, from the answer of `/api/voice/status`.
pub(super) fn refusal(status: &Value) -> Option<Failure> {
    if status["supported"] != true {
        let reason = status["reason"].as_str().unwrap_or(copy::PREPARE_DETAIL);
        return Some(Failure::new(copy::UNAVAILABLE, reason, Action::Settings));
    }
    (status["state"] == "missing-model").then(|| {
        Failure::new(
            copy::COULD_NOT_START,
            copy::PREPARE_DETAIL,
            Action::Settings,
        )
    })
}

/// Sends one recording to the chosen environment.
async fn transcribe(
    data: Arc<crate::data::Data>,
    environment: String,
    body: Vec<u8>,
) -> Result<Value, DataError> {
    let session = data.environment(Some(&environment))?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let route = ["api", "voice", "transcribe"];
    let answer = session.http().post_bytes(&route, body, TRANSCRIBE_TIMEOUT);
    answer
        .await
        .map_err(|error| DataError::Failed(error.to_string()))
}

impl Composer {
    /// Whether the page this box belongs to is still there.
    fn context_is_open(&self) -> bool {
        self.context().is_some()
    }

    /// Where speech goes, if the person chose it: `None` while nothing was chosen.
    pub(super) fn voice_destination(cx: &App) -> Option<String> {
        preference(cx, DESTINATION)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// The microphone was pressed.
    pub(crate) fn start_voice(&mut self, cx: &mut Context<Self>) {
        if self.voice.is_busy() {
            return;
        }
        let Some(environment) = Self::voice_destination(cx) else {
            crate::shell::navigate("/settings/voice", cx);
            return;
        };
        if environment == "off" {
            return;
        }
        if cx.has_global::<Busy>() {
            self.fail_voice(
                Failure::new(copy::ALREADY_RECORDING, copy::ALREADY_DETAIL, Action::Again),
                cx,
            );
            return;
        }
        self.voice.attempt += 1;
        let attempt = self.voice.attempt;
        self.voice.kept = None;
        self.voice.phase = Phase::Starting;
        cx.set_global(Busy);
        cx.notify();
        let asked = environment.clone();
        live::run(
            cx,
            move |data| api::ask(data, asked, &["status"], None, None),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                if this.voice.attempt != attempt {
                    return;
                }
                match answer {
                    Ok(status)
                        if status["supported"] == true && status["state"] == "missing-model" =>
                    {
                        let selected = status["modelId"].as_str().unwrap_or_default().to_owned();
                        this.cancel_voice(cx);
                        this.in_window(cx, move |_, window, cx| {
                            let composer = cx.weak_entity();
                            setup::open(composer, environment, selected, window, cx);
                        });
                    }
                    Ok(status) => match refusal(&status) {
                        Some(failure) => this.fail_voice(failure, cx),
                        None => this.record_voice(cx),
                    },
                    Err(error) => this.fail_voice(
                        Failure::new(copy::COULD_NOT_START, error.to_string(), Action::Again),
                        cx,
                    ),
                }
            },
        );
    }

    /// Opens the microphone and draws the meter until the recording ends.
    pub(super) fn record_voice(&mut self, cx: &mut Context<Self>) {
        let sink: Sink = Arc::new(Mutex::new(Capture::default()));
        let microphone = match (self.voice.open)(&sink) {
            Ok(microphone) => microphone,
            Err(OpenError::Blocked) => {
                let failure = Failure::new(copy::MIC_BLOCKED, copy::BLOCKED_DETAIL, Action::Again);
                return self.fail_voice(failure, cx);
            }
            Err(OpenError::Failed) => {
                let failure =
                    Failure::new(copy::COULD_NOT_START, copy::START_DETAIL, Action::Again);
                return self.fail_voice(failure, cx);
            }
        };
        if !cx.has_global::<Busy>() {
            cx.set_global(Busy);
        }
        self.voice.phase = Phase::Recording {
            since: Instant::now(),
            sink,
            microphone,
            levels: [0.0; BARS],
        };
        cx.notify();
        let attempt = self.voice.attempt;
        // A recording does not go on behind a page that was left.
        let had_page = self.context_is_open();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| {
                    if this.voice.attempt != attempt {
                        return false;
                    }
                    if had_page && !this.context_is_open() {
                        this.cancel_voice(cx);
                        return false;
                    }
                    this.tick_voice(cx)
                });
                if !matches!(goes_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Takes the newest level; ends the recording at its limit or when the microphone failed.
    fn tick_voice(&mut self, cx: &mut Context<Self>) -> bool {
        let Phase::Recording { sink, levels, .. } = &mut self.voice.phase else {
            return false;
        };
        let (level, full, fault) = {
            let capture = sink.lock().unwrap_or_else(PoisonError::into_inner);
            (capture.level, capture.is_full(), capture.fault)
        };
        levels.rotate_left(1);
        if let Some(newest) = levels.last_mut() {
            *newest = level;
        }
        cx.notify();
        if let Some(fault) = fault {
            let label = match fault {
                Fault::Disconnected => copy::MIC_DISCONNECTED,
                Fault::Failed => copy::MIC_FAILED,
            };
            self.fail_voice(
                Failure::new(label, copy::INTERRUPTED_DETAIL, Action::Again),
                cx,
            );
            return false;
        }
        if full {
            self.finish_voice(cx);
            return false;
        }
        true
    }

    /// Releases the microphone and sends what it heard.
    pub(crate) fn finish_voice(&mut self, cx: &mut Context<Self>) {
        let Phase::Recording {
            sink, microphone, ..
        } = std::mem::take(&mut self.voice.phase)
        else {
            return;
        };
        drop(microphone);
        let pcm = sink.lock().unwrap_or_else(PoisonError::into_inner).take();
        if pcm.is_empty() {
            let failure = Failure::new(copy::NO_SPEECH, copy::NO_SPEECH_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        let preferences = Live::get(cx)
            .map(|live| live.preferences().values().clone())
            .unwrap_or_default();
        let preferences = Value::Object(preferences.into_iter().collect());
        let settings = crate::screens::settings::connected::ready_config(cx)
            .map(|config| config["settings"].clone())
            .unwrap_or_default();
        let project = self
            .project
            .as_ref()
            .and_then(|row| row.json()["title"].as_str());
        let options = pcm::options(&preferences, &settings, project);
        self.voice.language = if options["speechTranslateToEnglish"] == true {
            "en".to_owned()
        } else {
            options["speechLanguage"]
                .as_str()
                .unwrap_or("auto")
                .to_owned()
        };
        self.send_voice(pcm::request(&options, &pcm), cx);
    }

    fn send_voice(&mut self, body: Vec<u8>, cx: &mut Context<Self>) {
        // The choice can change while recording; audio goes only where it says now.
        let Some(environment) = Self::voice_destination(cx).filter(|it| it != "off") else {
            return self.cancel_voice(cx);
        };
        self.voice.phase = Phase::Transcribing;
        let attempt = self.voice.attempt;
        cx.notify();
        let sent = body.clone();
        live::run(
            cx,
            move |data| transcribe(data, environment, sent),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                if this.voice.attempt != attempt {
                    return;
                }
                match answer {
                    Ok(answer) => {
                        let text = answer["text"].as_str().unwrap_or_default().to_owned();
                        this.take_transcript(text, cx);
                    }
                    Err(_) => {
                        this.voice.kept = Some(body);
                        let failure = Failure::new(
                            copy::TRANSCRIPTION_FAILED,
                            copy::TRANSCRIPTION_DETAIL,
                            Action::Retry,
                        );
                        this.fail_voice(failure, cx);
                    }
                }
            },
        );
    }

    /// Writes the transcript at the caret of the box.
    fn take_transcript(&mut self, text: String, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            let failure = Failure::new(copy::NO_SPEECH, copy::NO_SPEECH_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        self.voice.phase = Phase::Idle;
        cx.remove_global::<Busy>();
        cx.notify();
        let language = self.voice.language.clone();
        self.in_window(cx, move |this, window, cx| {
            let Some(draft) = this.active_draft() else {
                return;
            };
            let input = draft.input.read(cx);
            let (value, range) = (input.value(), input.selected_range());
            let before = value.get(..range.start).unwrap_or_default();
            let after = value.get(range.end..).unwrap_or_default();
            let text = pcm::spaced(before, after, &text, &language);
            this.insert(&text, window, cx);
        });
    }

    fn fail_voice(&mut self, failure: Failure, cx: &mut Context<Self>) {
        self.voice.attempt += 1;
        // Replacing the phase drops an open microphone.
        self.voice.phase = Phase::Failed(failure);
        self.release_busy(cx);
        cx.notify();
    }

    fn release_busy(&self, cx: &mut Context<Self>) {
        if cx.has_global::<Busy>() {
            cx.remove_global::<Busy>();
        }
    }

    /// Stops whatever voice input does and releases the microphone.
    pub(crate) fn cancel_voice(&mut self, cx: &mut Context<Self>) {
        let was_busy = self.voice.is_busy();
        self.voice.attempt += 1;
        self.voice.kept = None;
        self.voice.phase = Phase::Idle;
        if was_busy {
            self.release_busy(cx);
        }
        cx.notify();
    }

    /// The button of the error pill.
    pub(super) fn retry_voice(&mut self, action: Action, cx: &mut Context<Self>) {
        match (action, self.voice.kept.take()) {
            (Action::Settings, _) => {
                self.cancel_voice(cx);
                crate::shell::navigate("/settings/voice", cx);
            }
            (Action::Retry, Some(body)) => {
                cx.set_global(Busy);
                self.send_voice(body, cx);
            }
            _ => {
                self.voice.phase = Phase::Idle;
                self.start_voice(cx);
            }
        }
    }

    /// The shortcut: starts, or finishes what is being recorded.
    pub(crate) fn toggle_voice(&mut self, cx: &mut Context<Self>) {
        if matches!(self.voice.phase, Phase::Recording { .. }) {
            self.finish_voice(cx);
        } else {
            self.start_voice(cx);
        }
    }
}

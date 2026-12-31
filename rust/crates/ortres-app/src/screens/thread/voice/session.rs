//! One recording of the message box, from the press to the text. Follows the states of
//! `VoiceInputController`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::connection::{SpeechEvent, SpeechInput};
use ortres_shared::project_settings::resolve_project_settings;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use super::super::composer::state::{Composer, preference};
use super::destination::{self, Destination, Provider};
use super::mic::{self, Open, OpenError, Recording, Sink};
use super::owner::{self, Voiced};
use super::pcm::{self, Capture, Fault};
use super::{api, cleanup, order, setup, strings as copy};
use crate::data::{Data, DataError};
use crate::live::{self, Live};

/// How often the meter and the clock are drawn while recording.
const TICK: Duration = Duration::from_millis(50);
pub(super) const BARS: usize = 24;
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CLOUD_TIMEOUT: Duration = Duration::from_secs(130);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30 * 60);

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

/// A live transcription that runs beside the recording.
pub struct Streaming {
    input: mpsc::UnboundedSender<SpeechInput>,
    /// How many samples were handed over.
    sent: usize,
}

#[derive(Clone, Copy)]
struct SendAfter {
    /// The other way of sending.
    alternate: bool,
    then_new: bool,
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
    /// The transcript is being cleaned up; Skip adds it as it is.
    Cleaning(String),
    Failed(Failure),
}

/// What was decided when the recording started.
#[derive(Clone)]
struct Plan {
    destination: Destination,
    options: Value,
    /// `SpeechPostProcessingOptions`, when the transcript is to be cleaned up.
    cleanup: Option<Value>,
    stream: bool,
}

pub struct Voice {
    pub(super) phase: Phase,
    /// Counts presses, so that a late answer of a cancelled one changes nothing.
    attempt: u64,
    /// What the last failed request sent, for Retry.
    kept: Option<Vec<u8>>,
    plan: Option<Plan>,
    pub(super) stream: Option<Streaming>,
    /// What the live transcription has heard: the settled words and the rest.
    pub(super) preview: (String, String),
    /// Send was pressed while the words were on their way.
    send_after: Option<SendAfter>,
    /// The shortcut was let go before the microphone was open.
    finish_when_open: bool,
    /// Set by the box each time it draws the capsule, taken by the window's indicator.
    pub(in crate::screens::thread) drawn: bool,
    /// A sheet lies over the page.
    pub(super) covered: bool,
    pub(super) open: Open,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            attempt: 0,
            kept: None,
            plan: None,
            stream: None,
            preview: Default::default(),
            send_after: None,
            finish_when_open: false,
            drawn: false,
            covered: false,
            open: mic::open,
        }
    }
}

impl Voice {
    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::Recording { .. } | Phase::Transcribing | Phase::Cleaning(_)
        )
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    /// Whether Send can be pressed now, to send once the words are there.
    pub fn takes_send(&self) -> bool {
        self.is_busy() && !matches!(self.phase, Phase::Starting)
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

/// Whether the environment writes this recording down while it goes on.
pub(super) fn streams(status: &Value, preferences: &Value) -> bool {
    if status["supportsStreaming"] == true {
        preferences["speechStreaming"] != false
    } else {
        status["supportsBufferedStreaming"] == true
    }
}

/// Sends one recording to the chosen destination. A failure holds what the server said about a
/// cloud provider, or nothing.
async fn transcribe(
    data: Arc<Data>,
    destination: Destination,
    body: Vec<u8>,
) -> Result<Result<String, Option<String>>, DataError> {
    let environment = destination.environment().ok_or(DataError::NotConnected)?;
    let session = data.environment(Some(environment))?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let http = session.http();
    let answer = match &destination {
        Destination::Cloud {
            provider, model, ..
        } => {
            let route = ["api", "voice", "cloud", provider.name(), "transcribe"];
            let query: Vec<(&str, &str)> = model
                .as_deref()
                .map(|model| ("model", model))
                .into_iter()
                .collect();
            http.post_bytes(&route, &query, body, CLOUD_TIMEOUT).await
        }
        _ => {
            let route = ["api", "voice", "transcribe"];
            http.post_bytes(&route, &[], body, TRANSCRIBE_TIMEOUT).await
        }
    };
    Ok(match answer {
        Ok(answer) => Ok(answer["text"].as_str().unwrap_or_default().to_owned()),
        Err(error @ ortres_client::connection::HttpError::CloudSpeech { .. }) => {
            Err(Some(error.to_string()))
        }
        Err(_) => Err(None),
    })
}

impl Composer {
    /// The microphone was pressed.
    pub(crate) fn start_voice(&mut self, cx: &mut Context<Self>) {
        if self.voice.is_busy() {
            return;
        }
        let Some(destination) = destination::chosen(cx) else {
            crate::shell::navigate("/settings/voice", cx);
            return;
        };
        let Some(environment) = destination.environment().map(str::to_owned) else {
            return;
        };
        if !self.hold_voice(cx) {
            let failure =
                Failure::new(copy::ALREADY_RECORDING, copy::ALREADY_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        self.voice.attempt += 1;
        let attempt = self.voice.attempt;
        self.voice.kept = None;
        self.voice.send_after = None;
        self.voice.finish_when_open = false;
        self.voice.preview = Default::default();
        self.voice.plan = Some(self.plan_voice(destination.clone(), cx));
        self.voice.phase = Phase::Starting;
        cx.notify();
        let route: &'static [&'static str] = match destination {
            Destination::Cloud { .. } => &["cloud", "keys"],
            _ => &["status"],
        };
        let asked = environment.clone();
        live::run(
            cx,
            move |data| api::ask(data, asked, route, None, None),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                if this.voice.attempt != attempt {
                    return;
                }
                let answer = match answer {
                    Ok(answer) => answer,
                    Err(error) => {
                        let failure =
                            Failure::new(copy::COULD_NOT_START, error.to_string(), Action::Again);
                        return this.fail_voice(failure, cx);
                    }
                };
                match destination {
                    Destination::Cloud {
                        provider, model, ..
                    } => this.start_cloud(provider, model, &answer, cx),
                    _ => this.start_local(environment, &answer, cx),
                }
            },
        );
    }

    fn start_cloud(
        &mut self,
        provider: Provider,
        model: Option<String>,
        keys: &Value,
        cx: &mut Context<Self>,
    ) {
        let detail = if provider == Provider::OpenRouter && model.is_none() {
            copy::CHOOSE_OPENROUTER_MODEL.to_owned()
        } else if keys[provider.name()] != true {
            copy::MISSING_KEY.replace("{name}", provider.company())
        } else {
            return self.record_voice(cx);
        };
        let failure = Failure::new(copy::UNAVAILABLE, detail, Action::Settings);
        self.fail_voice(failure, cx);
    }

    fn start_local(&mut self, environment: String, status: &Value, cx: &mut Context<Self>) {
        if status["supported"] == true && status["state"] == "missing-model" {
            let selected = status["modelId"].as_str().unwrap_or_default().to_owned();
            self.cancel_voice(cx);
            self.in_window(cx, move |_, window, cx| {
                let composer = cx.weak_entity();
                setup::open(composer, environment, selected, window, cx);
            });
            return;
        }
        if let Some(failure) = refusal(status) {
            return self.fail_voice(failure, cx);
        }
        let preferences = preferences(cx);
        if let Some(plan) = &mut self.voice.plan {
            plan.stream = streams(status, &preferences);
        }
        self.record_voice(cx);
    }

    /// The words and the cleanup of a recording that starts now.
    fn plan_voice(&self, destination: Destination, cx: &App) -> Plan {
        let mut preferences = preferences(cx);
        let cleans = preferences[cleanup::GRANT] == true && self.can_clean_up(cx);
        // The cue matters only to a cleanup, which needs it kept in the text.
        if !cleans && let Some(preferences) = preferences.as_object_mut() {
            preferences.remove("speechCorrectionWord");
        }
        let settings = self.project_words(cx);
        let project = self.project.as_ref().and_then(|row| row.str("title"));
        let options = pcm::options(&preferences, &settings, project);
        let cleanup = cleans.then(|| cleanup::options(&preferences, &options["speechCustomWords"]));
        Plan {
            destination,
            options,
            cleanup,
            stream: false,
        }
    }

    /// The dictionary of the draft's project, as its own environment has it.
    fn project_words(&self, cx: &App) -> Value {
        let id = self.environment_id();
        let config = Live::get(cx).and_then(|live| {
            if id.is_empty() {
                return live.server_config();
            }
            let mut environments = live.environments().into_iter();
            environments.find(|it| it.id == id).and_then(|it| it.config)
        });
        let project = self.project.as_ref().map(|row| row.id());
        config.map_or(Value::Null, |config| project_words(&config, project))
    }

    fn can_clean_up(&self, cx: &App) -> bool {
        let environment = self.environment_id();
        self.can_operate(cx)
            && (destination::capability(cx, environment, "voiceTranscription")
                || destination::capability(cx, environment, "cloudVoiceTranscription"))
    }

    /// Opens the microphone and draws the meter until the recording ends.
    pub(super) fn record_voice(&mut self, cx: &mut Context<Self>) {
        let sink: Sink = Arc::new(Mutex::new(Capture::default()));
        let order = order::read(&preferences(cx));
        let device = if order.len() > 1 {
            order::preferred(&order, &mic::list())
        } else {
            String::new()
        };
        let microphone = match (self.voice.open)(&sink, &device) {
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
        if !self.hold_voice(cx) {
            let failure =
                Failure::new(copy::ALREADY_RECORDING, copy::ALREADY_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        self.voice.phase = Phase::Recording {
            since: Instant::now(),
            sink,
            microphone,
            levels: [0.0; BARS],
        };
        self.stream_voice(cx);
        cx.notify();
        let attempt = self.voice.attempt;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| {
                    if this.voice.attempt != attempt {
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
        if std::mem::take(&mut self.voice.finish_when_open) {
            self.finish_voice(cx);
        }
    }

    /// Opens the live transcription beside the recording, if this one has it.
    fn stream_voice(&mut self, cx: &mut Context<Self>) {
        self.voice.stream = None;
        let Some(plan) = self.voice.plan.clone().filter(|plan| plan.stream) else {
            return;
        };
        let Some(environment) = plan.destination.environment().map(str::to_owned) else {
            return;
        };
        let (input, inputs) = mpsc::unbounded_channel();
        let (events, mut answers) = mpsc::unbounded_channel();
        let options = plan.options;
        live::run(
            cx,
            move |data| async move {
                let session = data.environment(Some(&environment))?.session();
                let session = session.ok_or(DataError::NotConnected)?;
                session.http().speech_stream(options, inputs, events).await;
                Ok(())
            },
            move |this: &mut Self, result: Result<(), DataError>, cx| {
                // Without a connection the recording is sent as a whole at its end.
                if result.is_err() {
                    this.voice.stream = None;
                    cx.notify();
                }
            },
        );
        self.voice.stream = Some(Streaming { input, sent: 0 });
        let attempt = self.voice.attempt;
        cx.spawn(async move |this, cx| {
            while let Some(event) = answers.recv().await {
                let goes_on = this.update(cx, |this, cx| {
                    if this.voice.attempt != attempt {
                        return false;
                    }
                    this.take_speech(event, cx);
                    true
                });
                if !matches!(goes_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn take_speech(&mut self, event: SpeechEvent, cx: &mut Context<Self>) {
        match event {
            SpeechEvent::Text {
                committed,
                tentative,
            } => self.voice.preview = (committed, tentative),
            SpeechEvent::Finished(text) => {
                if matches!(self.voice.phase, Phase::Transcribing) {
                    self.voice.kept = None;
                    self.clean_up(text, cx);
                }
            }
            SpeechEvent::Failed(message) => {
                // The recording is kept, so that Retry sends it as a whole.
                if matches!(self.voice.phase, Phase::Recording { .. }) {
                    self.voice.stream = None;
                    self.finish_capture(cx);
                }
                let action = if self.voice.kept.is_some() {
                    Action::Retry
                } else {
                    Action::Again
                };
                let failure = Failure::new(copy::TRANSCRIPTION_FAILED, message, action);
                self.fail_voice(failure, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Takes the newest level; ends the recording at its limit or when the microphone failed.
    fn tick_voice(&mut self, cx: &mut Context<Self>) -> bool {
        // The choice can change while recording; audio goes only where it says now.
        let chosen = destination::chosen(cx);
        if self.voice.plan.as_ref().map(|plan| &plan.destination) != chosen.as_ref() {
            self.cancel_voice(cx);
            return false;
        }
        let stream = &mut self.voice.stream;
        let Phase::Recording { sink, levels, .. } = &mut self.voice.phase else {
            return false;
        };
        let (level, full, fault) = {
            let capture = sink.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(stream) = stream {
                let (samples, sent) = capture.since(stream.sent);
                stream.sent = sent;
                if !samples.is_empty() {
                    // A closed stream has said why.
                    let _ = stream.input.send(SpeechInput::Audio(samples));
                }
            }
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

    /// Releases the microphone and keeps what it heard. `false` when it heard nothing.
    fn finish_capture(&mut self, cx: &mut Context<Self>) -> bool {
        let Phase::Recording {
            sink, microphone, ..
        } = std::mem::replace(&mut self.voice.phase, Phase::Transcribing)
        else {
            return false;
        };
        drop(microphone);
        let mut capture = sink.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stream) = &mut self.voice.stream {
            let (samples, sent) = capture.since(stream.sent);
            stream.sent = sent;
            let _ = stream.input.send(SpeechInput::Audio(samples));
        }
        let pcm = capture.take();
        drop(capture);
        cx.notify();
        let Some(plan) = self.voice.plan.as_ref().filter(|_| !pcm.is_empty()) else {
            return false;
        };
        self.voice.kept = Some(pcm::request(&plan.options, &pcm));
        true
    }

    /// Releases the microphone and has what it heard written down.
    pub(crate) fn finish_voice(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.voice.phase, Phase::Recording { .. }) {
            return;
        }
        if !self.finish_capture(cx) {
            let failure = Failure::new(copy::NO_SPEECH, copy::NO_SPEECH_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        match &self.voice.stream {
            Some(stream) => {
                if stream.input.send(SpeechInput::Finish).is_err() {
                    self.send_voice(cx);
                }
            }
            None => self.send_voice(cx),
        }
    }

    /// Sends the kept recording as a whole.
    fn send_voice(&mut self, cx: &mut Context<Self>) {
        let chosen = destination::chosen(cx);
        let allowed = self
            .voice
            .plan
            .as_ref()
            .is_some_and(|plan| chosen.as_ref() == Some(&plan.destination));
        let (Some(destination), Some(body), true) = (chosen, self.voice.kept.clone(), allowed)
        else {
            return self.cancel_voice(cx);
        };
        self.voice.stream = None;
        self.voice.phase = Phase::Transcribing;
        let attempt = self.voice.attempt;
        cx.notify();
        live::run(
            cx,
            move |data| transcribe(data, destination, body),
            move |this: &mut Self,
                  answer: Result<Result<String, Option<String>>, DataError>,
                  cx| {
                if this.voice.attempt != attempt {
                    return;
                }
                match answer {
                    Ok(Ok(text)) => {
                        this.voice.kept = None;
                        this.clean_up(text, cx);
                    }
                    failed => {
                        let said = failed.ok().and_then(Result::err).flatten();
                        let detail = said.as_deref().unwrap_or(copy::TRANSCRIPTION_DETAIL);
                        let failure =
                            Failure::new(copy::TRANSCRIPTION_FAILED, detail, Action::Retry);
                        this.fail_voice(failure, cx);
                    }
                }
            },
        );
    }

    /// Has the transcript cleaned up on the draft's environment where that was consented to.
    fn clean_up(&mut self, text: String, cx: &mut Context<Self>) {
        self.voice.stream = None;
        let options = self.voice.plan.as_ref().and_then(|p| p.cleanup.clone());
        let consented = preference(cx, cleanup::GRANT) == Some(&Value::Bool(true));
        let Some(options) = options.filter(|_| consented && !text.trim().is_empty()) else {
            return self.take_transcript(text, cx);
        };
        let draft = self.active_draft().map(|draft| {
            let input = draft.input.read(cx);
            let (value, range) = (input.value(), input.selected_range());
            cleanup::context(
                value.get(..range.start).unwrap_or_default(),
                value.get(range.clone()).unwrap_or_default(),
                value.get(range.end..).unwrap_or_default(),
            )
        });
        let Some(draft) = draft else {
            return self.take_transcript(text, cx);
        };
        let environment = self.environment_id().to_owned();
        let body = json!({ "transcript": text, "draft": draft, "options": options });
        self.voice.phase = Phase::Cleaning(text);
        let attempt = self.voice.attempt;
        cx.notify();
        live::run(
            cx,
            move |data| {
                let timeout = Some(CLEANUP_TIMEOUT);
                api::ask(data, environment, &["post-process"], Some(body), timeout)
            },
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                // Skipped or cancelled meanwhile.
                if this.voice.attempt != attempt {
                    return;
                }
                let Phase::Cleaning(raw) = &this.voice.phase else {
                    return;
                };
                let raw = raw.clone();
                match answer
                    .ok()
                    .and_then(|a| a["text"].as_str().map(str::to_owned))
                {
                    Some(text) => this.take_transcript(text, cx),
                    None => {
                        let note =
                            Notification::warning(copy::ORIGINAL_ADDED).title(copy::CLEANUP_FAILED);
                        this.in_window(cx, move |_, window, cx| {
                            use gpui_kit::component::WindowExt as _;
                            window.push_notification(note, cx);
                        });
                        this.take_transcript(raw, cx);
                    }
                }
            },
        );
    }

    /// Adds the transcript as it is instead of waiting for the cleanup.
    pub(super) fn skip_cleanup(&mut self, cx: &mut Context<Self>) {
        if let Phase::Cleaning(raw) = &self.voice.phase {
            let raw = raw.clone();
            self.voice.attempt += 1;
            self.take_transcript(raw, cx);
        }
    }

    /// Writes the transcript at the caret of the box, and sends it where Send was pressed.
    fn take_transcript(&mut self, text: String, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            let failure = Failure::new(copy::NO_SPEECH, copy::NO_SPEECH_DETAIL, Action::Again);
            return self.fail_voice(failure, cx);
        }
        self.voice.phase = Phase::Idle;
        self.voice.preview = Default::default();
        let send = self.voice.send_after.take();
        let language = self.voice.plan.take().map_or_else(
            || "auto".to_owned(),
            |plan| {
                if plan.options["speechTranslateToEnglish"] == true {
                    return "en".to_owned();
                }
                let language = plan.options["speechLanguage"].as_str();
                language.unwrap_or("auto").to_owned()
            },
        );
        cx.notify();
        self.in_window(cx, move |this, window, cx| {
            // Held until here, so that the box and its page are still there for the words.
            this.release_voiced(cx);
            let Some(draft) = this.active_draft() else {
                return;
            };
            let input = draft.input.read(cx);
            let (value, range) = (input.value(), input.selected_range());
            let before = value.get(..range.start).unwrap_or_default();
            let after = value.get(range.end..).unwrap_or_default();
            let text = pcm::spaced(before, after, &text, &language);
            this.insert(&text, window, cx);
            if let Some(send) = send {
                if send.then_new {
                    this.send_and_start_new(window, cx);
                } else {
                    this.submit(send.alternate, window, cx);
                }
            }
        });
    }

    /// Send pressed while voice input runs: ends the recording and sends once the words are in.
    /// `true` when the message has to wait.
    pub(crate) fn send_after_voice(&mut self, alternate: bool, cx: &mut Context<Self>) -> bool {
        self.wait_for_words(alternate, false, cx)
    }

    /// The same for Send and start new, which opens the new thread once the words are sent.
    pub(crate) fn send_and_new_after_voice(&mut self, cx: &mut Context<Self>) -> bool {
        self.wait_for_words(false, true, cx)
    }

    fn wait_for_words(&mut self, alternate: bool, then_new: bool, cx: &mut Context<Self>) -> bool {
        if !self.voice.is_busy() {
            return false;
        }
        if self.voice.takes_send() {
            self.voice.send_after = Some(SendAfter {
                alternate,
                then_new,
            });
            self.finish_voice(cx);
        }
        true
    }

    /// The held shortcut was let go.
    pub(super) fn release_voice(&mut self, cx: &mut Context<Self>) {
        match self.voice.phase {
            Phase::Starting => self.voice.finish_when_open = true,
            _ => self.finish_voice(cx),
        }
    }

    fn fail_voice(&mut self, failure: Failure, cx: &mut Context<Self>) {
        self.voice.attempt += 1;
        self.voice.send_after = None;
        self.voice.stream = None;
        self.voice.preview = Default::default();
        // Replacing the phase drops an open microphone.
        self.voice.phase = Phase::Failed(failure);
        cx.notify();
    }

    /// Makes this box the one whose voice input runs; `false` while another's does.
    fn hold_voice(&mut self, cx: &mut Context<Self>) -> bool {
        let this = cx.entity();
        let other = owner::owner(cx).filter(|owner| *owner != this);
        if other.is_some_and(|owner| owner.read(cx).voice.is_busy()) {
            return false;
        }
        cx.set_global(Voiced {
            owner: this,
            _page: self.context(),
        });
        true
    }

    /// Lets go of the box once it is idle.
    fn release_voiced(&mut self, cx: &mut Context<Self>) {
        let own = owner::owner(cx).is_some_and(|owner| owner == cx.entity());
        if own && self.voice.is_idle() {
            cx.remove_global::<Voiced>();
        }
    }

    /// Stops whatever voice input does and releases the microphone.
    pub(crate) fn cancel_voice(&mut self, cx: &mut Context<Self>) {
        self.voice.attempt += 1;
        self.voice.kept = None;
        self.voice.send_after = None;
        self.voice.stream = None;
        self.voice.preview = Default::default();
        self.voice.phase = Phase::Idle;
        owner::forget_press(cx);
        self.release_voiced(cx);
        cx.notify();
    }

    /// The button of the error pill.
    pub(super) fn retry_voice(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Settings => {
                self.cancel_voice(cx);
                crate::shell::navigate("/settings/voice", cx);
            }
            Action::Retry if self.voice.kept.is_some() => {
                if !self.hold_voice(cx) {
                    let detail = copy::ALREADY_DETAIL;
                    let failure = Failure::new(copy::ALREADY_RECORDING, detail, Action::Retry);
                    return self.fail_voice(failure, cx);
                }
                self.send_voice(cx);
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

pub(super) fn project_words(config: &Value, project: Option<&str>) -> Value {
    let none = Map::new();
    let settings = config["settings"].as_object().unwrap_or(&none);
    let resolved = resolve_project_settings(settings, project, None, None).settings;
    json!({ "speechProjectCustomWords": resolved.get("speechProjectCustomWords") })
}

fn preferences(cx: &App) -> Value {
    Live::get(cx)
        .map(|live| live.preferences().values().clone())
        .unwrap_or_default()
}

//! "Test microphone" (`MicrophoneTest.tsx`): record ten seconds and play them back. The sound
//! stays in this device's memory.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::*;

use super::copy;
use crate::live::Live;
use crate::screens::thread::voice::mic::{self, OpenError, Playback, Recording, Sink};
use crate::screens::thread::voice::order;
use crate::screens::thread::voice::pcm::{Capture, RATE};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, SettingsRow};

const LENGTH: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(50);

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Recording {
        since: Instant,
        sink: Sink,
        _microphone: Recording,
    },
    Ready {
        samples: Arc<Vec<f32>>,
        at: usize,
        playing: Option<Playback>,
    },
}

#[derive(Default)]
pub struct MicrophoneTest {
    state: State,
    error: Option<&'static str>,
    /// Counts recordings and playbacks, so that an old timer changes nothing.
    attempt: u64,
}

fn clock(seconds: usize) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl MicrophoneTest {
    fn record(&mut self, cx: &mut Context<Self>) {
        self.attempt += 1;
        self.error = None;
        self.state = State::Idle;
        let preferences = Live::get(cx).map(|live| live.preferences().values().clone());
        let order = order::read(&preferences.unwrap_or_default());
        let device = order::preferred(&order, &mic::list());
        let sink: Sink = Arc::new(Mutex::new(Capture::default()));
        match mic::open(&sink, &device) {
            Ok(microphone) => {
                self.state = State::Recording {
                    since: Instant::now(),
                    sink,
                    _microphone: microphone,
                };
                self.follow(cx);
            }
            Err(OpenError::Blocked) => self.error = Some(copy::TEST_BLOCKED),
            Err(OpenError::Failed) => self.error = Some(copy::TEST_NO_MICROPHONE),
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let State::Recording { sink, .. } = &self.state else {
            return;
        };
        let samples = sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_samples();
        // Replacing the state releases the microphone.
        self.state = if samples.is_empty() {
            self.error = Some(copy::TEST_NOTHING);
            State::Idle
        } else {
            State::Ready {
                samples: Arc::new(samples),
                at: 0,
                playing: None,
            }
        };
        cx.notify();
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        let State::Ready {
            samples,
            at,
            playing,
        } = &mut self.state
        else {
            return;
        };
        self.attempt += 1;
        self.error = None;
        if playing.take().is_none() {
            let from = if *at >= samples.len() { 0 } else { *at };
            *playing = mic::play(Arc::clone(samples), from);
            if playing.is_none() {
                self.error = Some(copy::TEST_PLAY_FAILED);
            } else {
                self.follow(cx);
            }
        }
        cx.notify();
    }

    /// Draws the clock while sound goes in or out, and ends both.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let attempt = self.attempt;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| this.attempt == attempt && this.tick(cx));
                if !matches!(goes_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        match &mut self.state {
            State::Idle => false,
            State::Recording { since, sink, .. } => {
                let fault = sink.lock().unwrap_or_else(PoisonError::into_inner).fault;
                if fault.is_some() {
                    self.error = Some(copy::TEST_DISCONNECTED);
                }
                if fault.is_some() || since.elapsed() >= LENGTH {
                    self.stop(cx);
                    return false;
                }
                true
            }
            State::Ready {
                samples,
                at,
                playing,
            } => {
                let Some(playback) = playing else {
                    return false;
                };
                *at = playback.at.load(Ordering::Relaxed);
                if playback.failed.load(Ordering::Relaxed) {
                    self.error = Some(copy::TEST_PLAY_FAILED);
                }
                if *at >= samples.len() || self.error.is_some() {
                    *playing = None;
                    return false;
                }
                true
            }
        }
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        self.attempt += 1;
        self.state = State::Idle;
        self.error = None;
        cx.notify();
    }
}

impl Render for MicrophoneTest {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Theme::installed(cx).colors;
        let recording = matches!(self.state, State::Recording { .. });
        let ready = matches!(self.state, State::Ready { .. });
        let (words, icon) = if recording {
            (copy::TEST_STOP, IconName::Square)
        } else if ready {
            (copy::TEST_AGAIN, IconName::RotateCcw)
        } else {
            (copy::TEST_RECORD, IconName::Mic)
        };
        let control = Button::new("voice-test-record")
            .label(words)
            .icon(icon)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Outline)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if matches!(this.state, State::Recording { .. }) {
                    this.stop(cx);
                } else {
                    this.record(cx);
                }
            }));
        let mut row = SettingsRow::new("voice-test-row", copy::TEST_MICROPHONE)
            .description(copy::TEST_DESCRIPTION)
            .control(control);
        let panel = || h_flex().mt_3().mb_2().gap_3().text_xs();
        let dismiss = |label: &'static str, cx: &mut Context<Self>| {
            IconButton::new("voice-test-discard", IconName::X)
                .label(label)
                .tooltip(label)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Ghost)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.discard(cx)))
        };
        if let Some(error) = self.error {
            row = row.child(
                panel()
                    .child(div().flex_1().text_color(colors.destructive).child(error))
                    .child(dismiss(copy::TEST_CANCEL, cx)),
            );
        } else {
            match &self.state {
                State::Idle => {}
                State::Recording { since, sink, .. } => {
                    let level = sink.lock().unwrap_or_else(PoisonError::into_inner).level;
                    let time = format!(
                        "{} / {}",
                        clock(since.elapsed().min(LENGTH).as_secs() as usize),
                        clock(LENGTH.as_secs() as usize)
                    );
                    row = row.child(
                        panel()
                            .child(div().size_2().rounded_full().bg(colors.destructive))
                            .child(
                                div()
                                    .w(px(96.))
                                    .h_1()
                                    .rounded_full()
                                    .bg(colors.muted)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(level.min(1.0)))
                                            .bg(colors.primary),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(colors.muted_foreground)
                                    .child(time),
                            )
                            .child(dismiss(copy::TEST_CANCEL, cx)),
                    );
                }
                State::Ready {
                    samples,
                    at,
                    playing,
                } => {
                    let time = format!(
                        "{} / {}",
                        clock(*at / RATE as usize),
                        clock(samples.len() / RATE as usize)
                    );
                    let (label, icon) = if playing.is_some() {
                        (copy::TEST_PAUSE, IconName::Pause)
                    } else {
                        (copy::TEST_PLAY, IconName::Play)
                    };
                    let done = *at as f32 / samples.len().max(1) as f32;
                    row = row.child(
                        panel()
                            .child(
                                IconButton::new("voice-test-play", icon)
                                    .label(label)
                                    .tooltip(label)
                                    .size(ButtonSize::Sm)
                                    .variant(ButtonVariant::Outline)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.toggle_playback(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h_1()
                                    .rounded_full()
                                    .bg(colors.muted)
                                    .child(div().h_full().w(relative(done)).bg(colors.primary)),
                            )
                            .child(div().text_color(colors.muted_foreground).child(time))
                            .child(dismiss(copy::TEST_DISCARD, cx)),
                    );
                }
            }
        }
        row
    }
}

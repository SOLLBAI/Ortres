//! The microphone button and the capsule that takes its place while voice input runs.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::super::composer::state::{BoxId, Composer};
use super::destination;
use super::session::{Action, Failure, Phase};
use super::strings as copy;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, Tooltip};

fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn capsule(fill: Hsla, ring: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .h_8()
        .p_0p5()
        .rounded_full()
        .border_1()
        .border_color(ring)
        .bg(fill)
}

impl Composer {
    /// Before a destination is chosen the button leads to the settings. After that it is there
    /// while the chosen environment can transcribe.
    fn voice_is_offered(cx: &App) -> bool {
        destination::chosen(cx).is_none_or(|destination| destination.is_supported(cx))
    }

    /// The microphone, or the capsule of the state it is in; nothing where voice input is off.
    pub(in crate::screens::thread) fn draw_voice(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = Theme::installed(cx).colors;
        let dismiss = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            IconButton::new(id, IconName::X)
                .label(label)
                .tooltip(label)
                .size(ButtonSize::IconSmPill)
                .variant(ButtonVariant::Ghost)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_voice(cx)))
        };
        let status = |words: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .pr_2p5()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(Spinner::new("voice-busy").size(SpinnerSize::Sm))
                .child(words)
        };
        let normal = || capsule(colors.muted.opacity(0.48), colors.border);
        Some(match &self.voice.phase {
            Phase::Idle => {
                if !Self::voice_is_offered(cx) {
                    return None;
                }
                IconButton::new("composer-voice", IconName::Mic)
                    .label(copy::START)
                    .tooltip(copy::START)
                    .size(ButtonSize::IconSm)
                    .variant(ButtonVariant::Ghost)
                    .disabled(self.box_is_disabled())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_voice(cx)))
                    .into_any_element()
            }
            Phase::Starting => normal()
                .child(dismiss("voice-cancel", copy::CANCEL, cx))
                .child(status(copy::STARTING))
                .into_any_element(),
            Phase::Transcribing => normal()
                .child(dismiss("voice-cancel", copy::CANCEL, cx))
                .children(self.voice_preview(cx))
                .child(status(copy::TRANSCRIBING))
                .into_any_element(),
            Phase::Cleaning(_) => normal()
                .child(dismiss("voice-cancel", copy::CANCEL, cx))
                .child(status(copy::CLEANING_UP))
                .child(
                    Button::new("voice-skip")
                        .label(copy::SKIP)
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Ghost)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.skip_cleanup(cx))),
                )
                .into_any_element(),
            Phase::Recording { since, levels, .. } => normal()
                .child(dismiss("voice-cancel", copy::CANCEL, cx))
                .children(self.voice_preview(cx))
                .child(div().size_2().rounded_full().bg(colors.destructive))
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(clock(since.elapsed().as_secs())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_0p5()
                        .h_4()
                        .w_16()
                        .mr_1p5()
                        .overflow_hidden()
                        .children(levels.iter().map(|level| {
                            div()
                                .flex_none()
                                .w_0p5()
                                .h(px(16. * level.max(0.2)))
                                .rounded_full()
                                .bg(colors.foreground.opacity(0.3 + level * 0.55))
                        })),
                )
                .child(
                    IconButton::new("voice-finish", IconName::Check)
                        .label(copy::FINISH)
                        .tooltip(copy::FINISH)
                        .size(ButtonSize::IconSmPill)
                        .variant(ButtonVariant::Default)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.finish_voice(cx))),
                )
                .into_any_element(),
            Phase::Failed(failure) => self.voice_failure(failure, dismiss, cx),
        })
    }

    /// The window's own capsule, with the thread it records into, while the box is not on
    /// screen. Follows `GlobalVoiceInputIndicator.tsx`.
    pub(super) fn draw_voice_indicator(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let presented = std::mem::take(&mut self.voice.drawn) && !self.voice.covered;
        let Some(capsule) = (!presented && !self.voice.is_idle())
            .then(|| self.draw_voice(cx))
            .flatten()
        else {
            return Empty.into_any_element();
        };
        let theme = Theme::installed(cx);
        let title = self.info.title.clone();
        let label = if title.is_empty() {
            copy::UNTITLED_THREAD.to_owned()
        } else {
            title
        };
        // A new thread's box is at home; an answer to a question is only in its own box.
        let path = match self.thread_id() {
            Some(thread) => format!("/{}/{thread}", self.environment_id()),
            None => "/".to_owned(),
        };
        let has_route = matches!(self.active_box(), BoxId::Thread);
        div()
            .absolute()
            .top_3()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .px_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .max_w_full()
                    .p_0p5()
                    .rounded_full()
                    .bg(theme.colors.popover)
                    .shadow_lg()
                    .occlude()
                    .child(
                        Button::new("voice-owner")
                            .label(label)
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Ghost)
                            .disabled(!has_route)
                            .on_click(move |_, _, cx| crate::shell::navigate(path.clone(), cx)),
                    )
                    .child(capsule),
            )
            .into_any_element()
    }

    /// The words heard so far, the newest at the end: settled ones plain, the rest muted.
    fn voice_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (committed, tentative) = &self.voice.preview;
        if committed.is_empty() && tentative.is_empty() {
            return None;
        }
        let colors = Theme::installed(cx).colors;
        Some(
            div()
                .flex()
                .justify_end()
                .max_w(px(240.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_sm()
                .child(div().child(committed.clone()))
                .child(
                    div()
                        .text_color(colors.muted_foreground)
                        .child(tentative.clone()),
                ),
        )
    }

    fn voice_failure(
        &self,
        failure: &Failure,
        dismiss: impl Fn(&'static str, &'static str, &mut Context<Self>) -> IconButton,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let action = failure.action;
        let words = match action {
            Action::Settings => copy::OPEN_SETTINGS,
            Action::Retry => copy::RETRY,
            Action::Again => copy::RECORD_AGAIN,
        };
        let detail = SharedString::from(failure.detail.clone());
        capsule(
            colors.destructive.opacity(0.06),
            colors.destructive.opacity(0.24),
        )
        .text_color(colors.destructive)
        .child(dismiss("voice-dismiss", copy::DISMISS_ERROR, cx))
        .child(
            div()
                .id("voice-error")
                .flex()
                .items_center()
                .gap_1p5()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(Icon::new(IconName::CircleAlert).size(px(14.)))
                .child(failure.label)
                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)),
        )
        .child(
            Button::new("voice-retry")
                .label(words)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.retry_voice(action, cx)),
                ),
        )
        .into_any_element()
    }
}

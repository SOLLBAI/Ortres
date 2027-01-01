//! The password or code that ssh asks for: `SshPasswordPromptDialog.tsx`.

use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use tokio::sync::oneshot;

use super::strings as copy;
use crate::live::ssh::Prompt;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField};

/// `DEFAULT_SSH_PASSWORD_PROMPT_TIMEOUT_MS`
const LASTS: Duration = Duration::from_secs(180);

pub struct SshPassword {
    prompt: Prompt,
    input: Entity<InputState>,
    /// Gone once it is answered or too late. Letting go of it, also by closing, refuses.
    answer: Option<oneshot::Sender<Option<String>>>,
    until: Instant,
    _input: Subscription,
    _countdown: Task<()>,
}

/// Asks in the app's window; `None` without one.
pub fn open(prompt: &Prompt, cx: &mut App) -> Option<oneshot::Receiver<Option<String>>> {
    let window = crate::shell::window(cx)?;
    let (answer, answered) = oneshot::channel();
    let prompt = prompt.clone();
    let shown = window.update(cx, |_, window, cx| {
        let body = cx.new(|cx| SshPassword::new(prompt, answer, window, cx));
        let input = body.read(cx).input.clone();
        open_with_content(window, cx, move |dialog, _, cx| {
            let theme = Theme::installed(cx);
            dialog
                .w(px(448.))
                .p_0()
                .rounded(theme.sizes.radius_2xl)
                .bg(theme.colors.popover)
                .close_button(false)
                .child(body.clone())
        });
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    shown.ok().map(|()| answered)
}

/// `formatRemainingSeconds`
fn remaining(left: Duration) -> String {
    let seconds = left.as_millis().div_ceil(1000);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl SshPassword {
    fn new(
        prompt: Prompt,
        answer: oneshot::Sender<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = input_state(window, cx, "");
        input.update(cx, |input, cx| input.set_masked(true, window, cx));
        let entered = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        });
        let countdown = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let goes_on = this.update(cx, |this, cx| {
                    if this.left().is_zero() {
                        this.answer = None;
                    }
                    cx.notify();
                    this.answer.is_some()
                });
                if !goes_on.unwrap_or(false) {
                    break;
                }
            }
        });
        Self {
            prompt,
            input,
            answer: Some(answer),
            until: Instant::now() + LASTS,
            _input: entered,
            _countdown: countdown,
        }
    }

    fn left(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(answer) = self.answer.take() else {
            return;
        };
        let _ = answer.send(Some(self.input.read(cx).value().to_string()));
        window.close_dialog(cx);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.answer = None;
        window.close_dialog(cx);
    }
}

impl Render for SshPassword {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let colors = &theme.colors;
        let is_expired = self.answer.is_none();
        let target = match &self.prompt.username {
            Some(username) if !username.is_empty() => {
                format!("{username}@{}", self.prompt.destination)
            }
            _ => self.prompt.destination.clone(),
        };
        let time = div()
            .flex_none()
            .text_xs()
            .text_color(if is_expired {
                colors.destructive
            } else {
                colors.muted_foreground
            })
            .child(if is_expired {
                copy::SSH_EXPIRED.to_owned()
            } else {
                remaining(self.left())
            });
        let note = if is_expired {
            div()
                .text_color(colors.destructive)
                .child(copy::SSH_EXPIRED_NOTE)
        } else {
            div()
                .text_color(colors.muted_foreground)
                .child(copy::SSH_NOTE)
        };
        let header = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_6()
            .pb_3()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::SSH_TITLE),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(copy::SSH_DESCRIPTION.replace("{target}", &target)),
            );
        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_6()
            .pt_1()
            .pb_6()
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.prompt.prompt.clone()),
                    )
                    .child(time),
            )
            .child(
                InputField::new("ssh-password", self.input.clone())
                    .aria_label(self.prompt.prompt.clone())
                    .disabled(is_expired),
            )
            .child(note);
        let cancel = if is_expired {
            copy::DISMISS
        } else {
            copy::CANCEL
        };
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .px_6()
            .py_4()
            .border_t_1()
            .border_color(colors.border)
            .bg(colors.muted.opacity(0.72))
            .rounded_b(theme.sizes.radius_2xl - px(1.))
            .child(
                Button::new("ssh-password-cancel")
                    .label(cancel)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .child(
                Button::new("ssh-password-continue")
                    .label(copy::CONTINUE)
                    .size(ButtonSize::Sm)
                    .disabled(is_expired)
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            );
        div()
            .flex()
            .flex_col()
            .w_full()
            .text_color(colors.foreground)
            .child(header)
            .child(panel)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::ui::test_server::Desk;

    fn ask(cx: &mut TestAppContext) -> (Desk, oneshot::Receiver<Option<String>>) {
        let desk = Desk::open(&[], |_, _| None, cx);
        let prompt = Prompt {
            destination: "box".to_owned(),
            username: Some("dev".to_owned()),
            prompt: "Password".to_owned(),
        };
        let answer = cx.update(|cx| open(&prompt, cx)).unwrap();
        desk.settle(cx);
        (desk, answer)
    }

    #[test]
    fn the_time_left_is_written_as_minutes_and_seconds() {
        assert_eq!(remaining(LASTS), "3:00");
        assert_eq!(remaining(Duration::from_millis(8_200)), "0:09");
        assert_eq!(remaining(Duration::ZERO), "0:00");
    }

    #[gpui_kit::test]
    fn enter_gives_the_password(cx: &mut TestAppContext) {
        let (desk, mut answer) = ask(cx);
        desk.input("secret", cx);
        desk.press("enter", cx);
        assert_eq!(answer.try_recv(), Ok(Some("secret".to_owned())));
        assert!(!desk.has_dialog(cx));
    }

    #[gpui_kit::test]
    fn cancel_refuses(cx: &mut TestAppContext) {
        let (desk, mut answer) = ask(cx);
        assert_eq!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        desk.click("ssh-password-cancel", cx);
        assert_eq!(answer.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(!desk.has_dialog(cx));
    }
}

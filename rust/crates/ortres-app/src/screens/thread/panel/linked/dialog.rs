//! "Link pull request" (`LinkPullRequestDialog.tsx`).

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{reference, strings};
use crate::live::commands::{dispatch, reason};
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField};

struct LinkDialog {
    thread_id: String,
    identity: Option<Value>,
    input: Entity<InputState>,
    typed: bool,
    pending: bool,
    error: Option<String>,
    _typed: Subscription,
}

pub fn open(thread_id: String, identity: Option<Value>, window: &mut Window, cx: &mut App) {
    let input = input_state(window, cx, strings::PLACEHOLDER);
    let body =
        cx.new(|cx: &mut Context<LinkDialog>| {
            let typed =
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => {
                            this.typed = true;
                            this.error = None;
                            cx.notify();
                        }
                        _ => {}
                    }
                });
            LinkDialog {
                thread_id,
                identity,
                input: input.clone(),
                typed: false,
                pending: false,
                error: None,
                _typed: typed,
            }
        });
    open_with_content(window, cx, move |dialog, _, _| {
        dialog
            .title(strings::LINK_PULL_REQUEST)
            .w(px(576.))
            .child(body.clone())
    });
    input.update(cx, |input, cx| input.focus(window, cx));
}

impl LinkDialog {
    fn resolved(&self, cx: &App) -> Option<Result<reference::Link, &'static str>> {
        reference::resolve(&self.input.read(cx).value(), self.identity.as_ref())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.typed = true;
        cx.notify();
        let Some(Ok(link)) = self.resolved(cx) else {
            return;
        };
        if self.pending {
            return;
        }
        self.pending = true;
        let command = json!({
            "type": "thread.pull-request.link",
            "threadId": self.thread_id,
            "host": link.host,
            "repository": link.repository.to_lowercase(),
            "number": link.number,
            "url": link.url,
            "source": "manual",
        });
        let handle = window.window_handle();
        dispatch(cx, command, move |this: &mut Self, answer, cx| {
            this.pending = false;
            match answer {
                Ok(_) => {
                    let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                }
                Err(error) => this.error = Some(reason(&error)),
            }
            cx.notify();
        });
    }
}

impl Render for LinkDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let resolved = self.resolved(cx);
        let problem = self.typed.then(|| match &resolved {
            None if self.input.read(cx).value().trim().is_empty() => Some(strings::EMPTY_REFERENCE),
            None => Some(strings::BAD_REFERENCE),
            Some(Err(problem)) => Some(*problem),
            Some(Ok(_)) => None,
        });
        let problem = problem
            .flatten()
            .map(str::to_owned)
            .or_else(|| self.error.clone());
        let ready = matches!(resolved, Some(Ok(_)));
        let found = resolved
            .and_then(Result::ok)
            .map(|link| format!("{}/{} #{}", link.host, link.repository, link.number));
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(strings::DIALOG_HINT),
            )
            .child(InputField::new("link-reference", self.input.clone()))
            .when_some(found, |body, found| {
                body.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(found),
                )
            })
            .when_some(problem, |body, problem| {
                body.child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.destructive)
                        .child(problem),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("link-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .disabled(self.pending)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("link-submit")
                            .label(if self.pending {
                                strings::LINKING
                            } else {
                                strings::LINK
                            })
                            .size(ButtonSize::Sm)
                            .disabled(self.pending || !ready)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

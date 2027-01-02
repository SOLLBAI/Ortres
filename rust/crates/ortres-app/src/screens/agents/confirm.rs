//! The question before something that cannot be taken back (`DeleteTeamDialog.tsx`,
//! `ConfirmDialogHost.tsx`). Cancel has the focus first, and Escape cancels.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::strings as s;
use crate::theme::Theme;

pub struct Confirm {
    title: SharedString,
    detail: SharedString,
    action: SharedString,
    choice: Option<(SharedString, bool)>,
    stay: SharedString,
    /// A second way to go on, beside the main one.
    other: Option<SharedString>,
    danger: bool,
    cancel: FocusHandle,
    back: Option<FocusHandle>,
}

pub enum Answer {
    Cancelled,
    /// With whether the extra choice was ticked.
    Confirmed(bool),
    /// The second way to go on.
    Other,
}

impl EventEmitter<Answer> for Confirm {}

impl Confirm {
    pub fn new(
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        action: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cancel = cx.focus_handle();
        let back = window.focused(cx);
        window.focus(&cancel, cx);
        Self {
            title: title.into(),
            detail: detail.into(),
            action: action.into(),
            choice: None,
            stay: s::CANCEL.into(),
            other: None,
            danger: true,
            cancel,
            back,
        }
    }

    pub fn choice(mut self, label: impl Into<SharedString>) -> Self {
        self.choice = Some((label.into(), false));
        self
    }

    /// Names the button that changes nothing.
    pub fn stay(mut self, label: impl Into<SharedString>) -> Self {
        self.stay = label.into();
        self
    }

    /// The main button then does not warn.
    pub fn harmless(mut self) -> Self {
        self.danger = false;
        self
    }

    /// Adds a second way to go on.
    pub fn other(mut self, label: impl Into<SharedString>) -> Self {
        self.other = Some(label.into());
        self
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(answer);
    }
}

impl Render for Confirm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let choice = self.choice.clone();
        let card = div()
            .id("agents-confirm")
            .role(Role::AlertDialog)
            .aria_label(self.title.clone())
            .occlude()
            .w_full()
            .max_w(px(512.))
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_2xl)
            .overflow_hidden()
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_6()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.colors.muted_foreground)
                            .child(self.detail.clone()),
                    )
                    .when_some(choice, |this, (label, checked)| {
                        this.child(
                            div()
                                .mt_2()
                                .flex()
                                .items_start()
                                .gap_2()
                                .text_sm()
                                .child(
                                    Checkbox::new("agents-confirm-choice")
                                        .accessibility_label(label.clone())
                                        .checked(checked)
                                        .on_change(cx.listener(|this, on: &bool, _, cx| {
                                            if let Some((_, checked)) = &mut this.choice {
                                                *checked = *on;
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(div().flex_1().min_w_0().child(label)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_4()
                    .border_t_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.72))
                    // The card does not clip its children to its corners.
                    .rounded_b(theme.sizes.radius_2xl - px(1.))
                    .child(
                        Button::new("agents-confirm-cancel")
                            .outline()
                            .label(self.stay.clone())
                            .track_focus(&self.cancel)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.answer(Answer::Cancelled, window, cx);
                            })),
                    )
                    .when_some(self.other.clone(), |this, label| {
                        this.child(
                            Button::new("agents-confirm-other")
                                .outline()
                                .label(label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.answer(Answer::Other, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("agents-confirm-action")
                            .map(|this| match self.danger {
                                true => this.danger(),
                                false => this.primary(),
                            })
                            .label(self.action.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                let ticked = this.choice.as_ref().is_some_and(|it| it.1);
                                this.answer(Answer::Confirmed(ticked), window, cx);
                            })),
                    ),
            );
        let size = window.viewport_size();
        let layer = div()
            .w(size.width)
            .h(size.height)
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.answer(Answer::Cancelled, window, cx);
                }
            }))
            .child(crate::ui::behind::veil(
                "agents-confirm-shade",
                theme.dialog_backdrop(),
                Size::default(),
            ))
            .child(card);
        // Over the page's other dialogs, whatever place asks.
        deferred(anchored().position(point(px(0.), px(0.))).child(layer)).with_priority(12)
    }
}

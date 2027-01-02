//! The box a comment is written in, under the last one: write, or see it as it will look.

use gpui_kit::*;

use super::strings as copy;
use super::textarea::MarkdownTextarea;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// Notifies when it changes between writing and the preview, which differ in height.
pub struct CommentForm {
    id: &'static str,
    text: Entity<MarkdownTextarea>,
    cwd: String,
    preview: bool,
}

impl CommentForm {
    pub fn new(
        id: &'static str,
        text: Entity<MarkdownTextarea>,
        cwd: String,
        cx: &mut Context<Self>,
    ) -> Self {
        text.update(cx, |text, cx| {
            text.set_plain();
            text.fit_lines(cx);
        });
        Self {
            id,
            text,
            cwd,
            preview: false,
        }
    }

    pub fn set_cwd(&mut self, cwd: &str) {
        if self.cwd != cwd {
            cwd.clone_into(&mut self.cwd);
        }
    }

    /// Back to writing, once what was written is sent.
    pub fn write(&mut self, cx: &mut Context<Self>) {
        if self.preview {
            self.preview = false;
            cx.notify();
        }
    }

    fn mode(&self, label: &'static str, preview: bool, cx: &mut Context<Self>) -> Button {
        Button::new(format!("{}-{label}", self.id))
            .label(label)
            .size(ButtonSize::Xs)
            .variant(if self.preview == preview {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.preview = preview;
                if !preview {
                    this.text.update(cx, |text, cx| text.focus(window, cx));
                }
                cx.notify();
            }))
    }
}

impl Render for CommentForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let colors = theme.colors;
        let body = if self.preview {
            let value = self.text.read(cx).value(cx);
            let body = div().min_h(px(96.)).p_3().text_sm();
            if value.trim().is_empty() {
                body.text_color(colors.muted_foreground)
                    .child(copy::NOTHING_TO_PREVIEW)
            } else {
                body.child(markdown_view(
                    format!("{}-preview", self.id),
                    value,
                    MarkdownOptions {
                        cwd: Some(self.cwd.clone()),
                        ..MarkdownOptions::default()
                    },
                ))
            }
        } else {
            div().p_1().child(self.text.clone())
        };
        div()
            .id(self.id)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::ADD_A_COMMENT),
            )
            .child(
                div()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-mode", self.id)))
                            .aria_label(copy::EDITOR_MODE)
                            .flex()
                            .gap_1()
                            .p_1()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(colors.muted.opacity(0.25))
                            .child(self.mode(copy::WRITE, false, cx))
                            .child(self.mode(copy::PREVIEW, true, cx)),
                    )
                    .child(body),
            )
    }
}

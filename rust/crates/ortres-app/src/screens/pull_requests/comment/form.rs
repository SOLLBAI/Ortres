//! The box a comment is written in, under the last one: write, or see it as it will look.

use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::format::Mark;
use super::strings as copy;
use super::textarea::MarkdownTextarea;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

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
        text.update(cx, |text, cx| text.fit_lines(cx));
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

    fn mode(
        &self,
        theme: &Theme,
        label: &'static str,
        preview: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = theme.colors;
        let chosen = self.preview == preview;
        div()
            .id(SharedString::from(format!("{}-{label}", self.id)))
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(chosen)
            .tab_index(0)
            .px_3()
            .py(px(6.))
            .mb(px(-1.))
            .border_t_1()
            .border_x_1()
            .border_color(colors.transparent)
            .rounded_tl(theme.sizes.radius_md)
            .rounded_tr(theme.sizes.radius_md)
            .text_sm()
            .text_color(colors.muted_foreground)
            .cursor_pointer()
            .hover(|tab| tab.text_color(colors.foreground))
            .focus_visible(|tab| tab.text_color(colors.foreground))
            .when(chosen, |tab| {
                tab.bg(colors.card)
                    .border_color(colors.border)
                    .text_color(colors.foreground)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.preview = preview;
                if !preview {
                    this.text.update(cx, |text, cx| text.focus(window, cx));
                }
                cx.notify();
            }))
            .child(label)
    }

    fn marks(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .pb_1()
            .children(Mark::ALL.map(|(mark, glyph, label)| {
                IconButton::new(format!("{}-mark-{label}", self.id), Icon::new(glyph))
                    .label(label)
                    .tooltip(label)
                    .size(ButtonSize::IconSm)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.text.update(cx, |text, cx| text.mark(mark, window, cx));
                    }))
            }))
    }
}

impl Render for CommentForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).tracker();
        let colors = theme.colors;
        let radius = theme.sizes.radius_lg;
        let body = if self.preview {
            let value = self.text.read(cx).value(cx);
            let body = div().min_h(px(112.)).px_4().py_3().text_sm();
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
            div().p(px(10.)).child(self.text.clone())
        };
        div()
            .id(self.id)
            .aria_label(copy::ADD_A_COMMENT)
            .rounded(radius)
            .border_1()
            .border_color(colors.input)
            .bg(colors.card)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .justify_between()
                    .px(px(10.))
                    .pt(px(6.))
                    .rounded_tl(radius)
                    .rounded_tr(radius)
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.surface_raised)
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-mode", self.id)))
                            .role(Role::TabList)
                            .aria_label(copy::EDITOR_MODE)
                            .flex()
                            .child(self.mode(&theme, copy::WRITE, false, cx))
                            .child(self.mode(&theme, copy::PREVIEW, true, cx)),
                    )
                    .when(!self.preview, |bar| bar.child(self.marks(cx))),
            )
            .child(body)
    }
}

//! The Markdown editor of a description or a comment: write, preview, save, cancel.

use gpui_kit::component::input::Escape;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::strings as copy;
use super::textarea::{MarkdownTextarea, TextStart, TextareaChange};
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{Button, ButtonSize, ButtonVariant};

pub enum EditorEvent {
    Save(String),
    Cancel,
}

pub struct MarkdownEditor {
    theme: Theme,
    id: SharedString,
    textarea: Entity<MarkdownTextarea>,
    cwd: String,
    allow_empty: bool,
    preview: bool,
    saving: bool,
    /// The words of the button that sends, and of it while it does.
    words: (&'static str, &'static str),
    _changes: Subscription,
}

impl EventEmitter<EditorEvent> for MarkdownEditor {}

/// What an editor starts from.
pub struct EditorStart {
    pub text: TextStart,
    pub cwd: String,
    pub allow_empty: bool,
}

impl MarkdownEditor {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        start: EditorStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = id.into();
        let textarea = cx.new(|cx| {
            MarkdownTextarea::new(theme.clone(), format!("{id}-text"), start.text, window, cx)
        });
        textarea.update(cx, |textarea, cx| textarea.focus(window, cx));
        let changes = cx.subscribe(&textarea, |this: &mut Self, _, event, cx| match event {
            TextareaChange::Submit => this.save(cx),
            TextareaChange::Edited => cx.notify(),
        });
        Self {
            theme,
            id,
            textarea,
            cwd: start.cwd,
            allow_empty: start.allow_empty,
            preview: false,
            saving: false,
            words: (copy::SAVE, copy::SAVING),
            _changes: changes,
        }
    }

    pub fn submits_as(&mut self, words: (&'static str, &'static str)) {
        self.words = words;
    }

    pub fn set_saving(&mut self, saving: bool, cx: &mut Context<Self>) {
        self.saving = saving;
        self.textarea
            .update(cx, |textarea, cx| textarea.set_disabled(saving, cx));
        cx.notify();
    }

    pub fn value(&self, cx: &App) -> String {
        self.textarea.read(cx).value(cx)
    }

    pub fn set_value(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.textarea
            .update(cx, |textarea, cx| textarea.set_value(value, window, cx));
    }

    fn can_save(&self, cx: &App) -> bool {
        !self.saving && (self.allow_empty || !self.textarea.read(cx).value(cx).trim().is_empty())
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.can_save(cx) {
            cx.emit(EditorEvent::Save(self.textarea.read(cx).value(cx)));
        }
    }

    fn mode(&self, label: &'static str, preview: bool, cx: &mut Context<Self>) -> Button {
        let selected = self.preview == preview;
        Button::new(format!("{}-{label}", self.id))
            .label(label)
            .size(ButtonSize::Xs)
            .variant(if selected {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.preview = preview;
                if !preview {
                    this.textarea
                        .update(cx, |textarea, cx| textarea.focus(window, cx));
                }
                cx.notify();
            }))
    }
}

impl Render for MarkdownEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let colors = &self.theme.colors;
        let value = self.textarea.read(cx).value(cx);
        let body = if self.preview {
            let empty = value.trim().is_empty();
            div()
                .min_h(px(120.))
                .p_2()
                .text_sm()
                .when(empty, |body| {
                    body.text_color(colors.muted_foreground)
                        .child(copy::NOTHING_TO_PREVIEW)
                })
                .when(!empty, |body| {
                    body.child(markdown_view(
                        format!("{}-preview", self.id),
                        value,
                        MarkdownOptions {
                            cwd: Some(self.cwd.clone()),
                            ..MarkdownOptions::default()
                        },
                    ))
                })
                .into_any_element()
        } else {
            self.textarea.clone().into_any_element()
        };
        let can_save = self.can_save(cx);
        div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .gap_2()
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if !this.textarea.read(cx).is_completing() && !this.saving {
                    cx.stop_propagation();
                    cx.emit(EditorEvent::Cancel);
                }
            }))
            .child(
                div()
                    .id(SharedString::from(format!("{}-mode", self.id)))
                    .aria_label(copy::EDITOR_MODE)
                    .flex()
                    .gap_1()
                    .child(self.mode(copy::WRITE, false, cx))
                    .child(self.mode(copy::PREVIEW, true, cx)),
            )
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(format!("{}-cancel", self.id))
                            .label(copy::CANCEL)
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::Ghost)
                            .disabled(self.saving)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Cancel))),
                    )
                    .child(
                        Button::new(format!("{}-save", self.id))
                            .label(if self.saving {
                                self.words.1
                            } else {
                                self.words.0
                            })
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::Outline)
                            .disabled(!can_save)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}

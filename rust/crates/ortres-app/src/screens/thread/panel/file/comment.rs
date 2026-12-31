//! A comment on lines of an open file (`buildFileReviewComment`), which goes into the message
//! box. It is about the selected lines, or the one with the caret.

use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::*;

use super::{Body, FileView};
use crate::screens::thread::page::ThreadEvent;
use crate::screens::thread::panel::diff::comment::{Comment, to_message};
use crate::screens::thread::panel::diff::strings;
use crate::theme::Theme;
use crate::ui::input::textarea_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, TextareaField};

/// A comment being written.
pub struct FileDraft {
    first: usize,
    last: usize,
    input: Entity<TextareaState>,
    _submit: Subscription,
}

/// `formatFileCommentRange`, lines counted from 0.
fn range_label(first: usize, last: usize) -> String {
    if first == last {
        format!("L{}", first + 1)
    } else {
        format!("L{} to L{}", first + 1, last + 1)
    }
}

/// `inferReviewCommentFenceLanguage`
fn fence(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.to_lowercase();
    match name.rsplit_once('.') {
        Some((_, ending)) if !ending.is_empty() => ending.to_owned(),
        _ => "text".to_owned(),
    }
}

/// The comment as the web app writes it, on lines `first` to `last` of `contents`.
fn file_comment(path: &str, first: usize, last: usize, text: &str, contents: &str) -> String {
    let lines: Vec<&str> = contents.split('\n').collect();
    let excerpt = lines.get(first..=last.min(lines.len().saturating_sub(1)));
    let comment = Comment {
        path: path.to_owned(),
        start: first,
        end: last,
        range: range_label(first, last),
        text: text.trim().to_owned(),
        excerpt: excerpt.unwrap_or_default().join("\n"),
        fence: fence(path),
    };
    to_message(&comment, &format!("file:{path}"), "File comment")
}

/// The first and last line, from 0, that the bytes `from..to` of `text` touch. A selection
/// that ends where a line starts does not take that line.
pub(super) fn touched_lines(text: &str, from: usize, to: usize) -> (usize, usize) {
    let line = |at: usize| {
        let before = text.as_bytes().get(..at).unwrap_or(text.as_bytes());
        before.iter().filter(|byte| **byte == b'\n').count()
    };
    let end = if to > from { to - 1 } else { from };
    (line(from), line(end))
}

impl FileView {
    /// The lines a comment would be about, in a file shown as lines of text.
    fn selected_lines(&self, cx: &App) -> Option<(usize, usize)> {
        match &self.body {
            Body::Text(editor) if !self.other_mode => {
                let editor = editor.read(cx);
                let range = editor.selected_range();
                Some(touched_lines(&editor.value(), range.start, range.end))
            }
            Body::Long(lines) => lines.read(cx).selected(),
            Body::Table { source, .. } if self.other_mode => source.read(cx).selected(),
            _ => None,
        }
    }

    /// Whether the file is shown as lines that a comment can name.
    pub(super) fn shows_lines(&self) -> bool {
        match &self.body {
            Body::Text(_) => !self.other_mode,
            Body::Long(_) => true,
            Body::Table { .. } => self.other_mode,
            _ => false,
        }
    }

    pub(super) fn write_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (first, last) = self.selected_lines(cx).unwrap_or_default();
        let input = textarea_state(window, cx, strings::COMMENT_PLACEHOLDER);
        input.update(cx, |input, cx| input.focus(window, cx));
        let submit = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter {
                secondary: true, ..
            } = event
            {
                this.send_comment(window, cx);
            }
        });
        self.comment = Some(FileDraft {
            first,
            last,
            input,
            _submit: submit,
        });
        cx.notify();
    }

    fn send_comment(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.comment else {
            return;
        };
        let text = draft.input.read(cx).value();
        let contents = self.text(cx).filter(|_| !text.trim().is_empty());
        let Some(contents) = contents else {
            return;
        };
        let message = file_comment(&self.path, draft.first, draft.last, &text, &contents);
        self.comment = None;
        self.context
            .update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(message)));
        cx.notify();
    }

    pub(super) fn comment_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.comment.as_ref()?;
        let theme = Theme::installed(cx);
        let (border, muted) = (theme.colors.border, theme.colors.muted_foreground);
        let small = theme.typography.text_3xs;
        let range = range_label(draft.first, draft.last);
        Some(
            div()
                .id("file-comment")
                .flex_none()
                .flex()
                .flex_col()
                .gap_1p5()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(border.opacity(0.6))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.comment = None;
                        cx.notify();
                    }
                }))
                .child(
                    TextareaField::new("file-comment-text", draft.input.clone())
                        .height(px(72.))
                        .aria_label(strings::COMMENT),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(small)
                                .text_color(muted)
                                .child(format!("{range} · {}", strings::COMMENT_HINT)),
                        )
                        .child(
                            Button::new("file-comment-cancel")
                                .label(strings::CANCEL)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::GhostMuted)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comment = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("file-comment-send")
                                .label(strings::COMMENT)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.send_comment(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_comment_names_the_lines_it_is_about() {
        let text = "a\nbb\nc\n";
        assert_eq!(touched_lines(text, 0, 0), (0, 0));
        assert_eq!(touched_lines(text, 2, 5), (1, 1));
        assert_eq!(touched_lines(text, 0, 6), (0, 2));
        assert_eq!(
            file_comment("src/a.rs", 1, 2, " Why? ", text),
            "<review_comment sectionId=\"file:src/a.rs\" sectionTitle=\"File comment\" \
             filePath=\"src/a.rs\" startIndex=\"1\" endIndex=\"2\" rangeLabel=\"L2 to L3\">\n\
             Why?\n```rs\nbb\nc\n```\n</review_comment>\n"
        );
    }
}

//! A comment on lines of an open file (`buildFileReviewComment`), which goes into the message
//! box. It is about the selected lines, or the one with the caret, and is shown on the file
//! for as long as the box holds it.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::{IconName, IconNamed as _};
use gpui_kit::component::Icon;
use gpui_kit::component::input::{
    InputEvent, LineDecoration, LineDecorationProvider, TextareaState,
};
use gpui_kit::*;

use super::{Body, FileView, strings};
use crate::screens::thread::composer::state::box_holds;
use crate::screens::thread::page::ThreadEvent;
use crate::screens::thread::panel::diff::comment::{Comment, to_message};
use crate::screens::thread::panel::diff::strings as strings_of_diff;
use crate::theme::Theme;
use crate::ui::input::textarea_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, TextareaField};

/// A comment being written.
pub struct FileDraft {
    first: usize,
    last: usize,
    input: Entity<TextareaState>,
    _submit: Subscription,
}

/// A comment that went into the message box.
pub struct Sent {
    first: usize,
    last: usize,
    text: String,
    /// What it wrote into the box.
    message: String,
}

/// The lines, from 0, that the comments still in the box are about.
pub(super) type Marked = Rc<RefCell<Vec<(usize, usize)>>>;

/// Marks the commented lines of an editor.
pub(super) struct Marks(pub Marked);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = Theme::installed(cx).colors.primary;
        let marked = self.0.borrow();
        rows.filter_map(|row| {
            let mut over = marked
                .iter()
                .filter(|(first, last)| (*first..=*last).contains(&row))
                .peekable();
            over.peek()?;
            let line = LineDecoration::new(row).with_background(color.opacity(0.07));
            Some(if over.any(|(_, last)| *last == row) {
                line.with_gutter_icon(IconName::MessageCircle.path(), color)
            } else {
                line
            })
        })
        .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        !self.0.borrow().is_empty()
    }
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
        let lines = self.selected_lines(cx).unwrap_or_default();
        self.write_comment_on(lines, window, cx);
    }

    /// The gutter button of a line: about the selected lines when the line is one of them.
    fn comment_at(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected_lines(cx);
        let lines = selected.filter(|(first, last)| (*first..=*last).contains(&row));
        self.write_comment_on(lines.unwrap_or((row, row)), window, cx);
    }

    fn write_comment_on(
        &mut self,
        (first, last): (usize, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = textarea_state(window, cx, strings_of_diff::COMMENT_PLACEHOLDER);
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
        self.sent.push(Sent {
            first: draft.first,
            last: draft.last,
            text: text.trim().to_owned(),
            message: message.clone(),
        });
        self.comment = None;
        self.context
            .update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(message)));
        cx.notify();
    }

    /// The row of the editor under the pointer, for its gutter button.
    pub(super) fn point_at(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let row = match (&self.body, at) {
            (Body::Text(editor), Some(at)) if !self.other_mode => {
                let editor = editor.read(cx);
                editor.visible_row_range().and_then(|mut rows| {
                    rows.find(|row| {
                        editor
                            .row_bounds(*row)
                            .is_some_and(|line| at.y >= line.top() && at.y < line.bottom())
                    })
                })
            }
            _ => None,
        };
        if row != self.pointed {
            self.pointed = row;
            cx.notify();
        }
    }

    /// The `+` in the gutter of the pointed row.
    pub(super) fn gutter_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (Body::Text(editor), Some(row), None) = (&self.body, self.pointed, &self.comment)
        else {
            return None;
        };
        let line = editor.read(cx).row_bounds(row)?;
        let top = line.top() - self.editor_bounds.get().top();
        let label = strings_of_diff::COMMENT_ON_LINE.replace("{line}", &(row + 1).to_string());
        Some(
            div()
                .absolute()
                .top(top)
                .left(px(2.))
                .occlude()
                .child(
                    IconButton::new("file-gutter-comment", IconName::Plus)
                        .label(label)
                        .size(ButtonSize::IconMicro)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.comment_at(row, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// A gutter of the long-text view asked for a comment.
    pub(super) fn comment_on_row(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.comment_at(row, window, cx);
    }

    /// The comments the box still holds, and the marks on their lines.
    pub(super) fn sent_comments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let context = self.context.read(cx);
        let held: Vec<(usize, &Sent)> = self
            .sent
            .iter()
            .enumerate()
            .filter(|(_, sent)| box_holds(context, &sent.message, cx))
            .collect();
        *self.marked.borrow_mut() = held.iter().map(|(_, it)| (it.first, it.last)).collect();
        if held.is_empty() {
            return None;
        }
        let theme = Theme::installed(cx).clone();
        let primary = theme.colors.primary;
        let held: Vec<(usize, String, String)> = held
            .into_iter()
            .map(|(index, it)| (index, range_label(it.first, it.last), it.text.clone()))
            .collect();
        let rows = held.into_iter().map(|(index, range, text)| {
            div()
                .flex()
                .items_start()
                .gap_2p5()
                .px_3()
                .py_1p5()
                .border_l_2()
                .border_color(primary.opacity(0.55))
                .bg(primary.opacity(0.045))
                .text_sm()
                .child(
                    Icon::new(IconName::MessageCircle)
                        .size_3p5()
                        .text_color(primary.opacity(0.7)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(theme.colors.muted_foreground)
                        .child(range),
                )
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    IconButton::new(format!("file-comment-delete-{index}"), IconName::Trash)
                        .label(strings::DELETE_COMMENT)
                        .size(ButtonSize::IconMicro)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if index >= this.sent.len() {
                                return;
                            }
                            let sent = this.sent.remove(index);
                            this.context
                                .update(cx, |_, cx| cx.emit(ThreadEvent::RemoveText(sent.message)));
                            cx.notify();
                        })),
                )
        });
        Some(
            div()
                .id("file-comments")
                .flex_none()
                .max_h(px(120.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .py_1()
                .children(rows.collect::<Vec<_>>())
                .into_any_element(),
        )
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
                        .aria_label(strings_of_diff::COMMENT),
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
                                .child(format!("{range} · {}", strings_of_diff::COMMENT_HINT)),
                        )
                        .child(
                            Button::new("file-comment-cancel")
                                .label(strings_of_diff::CANCEL)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::GhostMuted)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comment = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("file-comment-send")
                                .label(strings_of_diff::COMMENT)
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

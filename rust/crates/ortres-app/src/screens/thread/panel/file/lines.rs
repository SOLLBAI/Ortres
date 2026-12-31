//! A text that is too long to edit here, one row per line. Only the lines in sight are laid out.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;

use super::comment::Marked;
use super::{FileView, strings};
use crate::screens::thread::panel::diff::strings as diff_strings;
use crate::screens::thread::panel::shared::{code_column, code_font, count_label, size_label};
use crate::screens::thread::panel::tree::step;
use crate::theme::Theme;

const LINE_HEIGHT: f32 = 20.;
const SIDE_STEP: f32 = 40.;
/// A longer line is cut on screen; laying one out would hold up the window.
const LONGEST_LINE: usize = 4_000;

/// A text and where its lines start.
pub struct Lines {
    text: String,
    starts: Vec<usize>,
}

impl Lines {
    pub fn new(text: String) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        // The end of the last line starts no line of its own.
        if starts.len() > 1 && starts.last() == Some(&text.len()) {
            starts.pop();
        }
        Self { text, starts }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn count(&self) -> usize {
        self.starts.len()
    }

    pub fn line(&self, index: usize) -> &str {
        let Some(start) = self.starts.get(index) else {
            return "";
        };
        let end = self
            .starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        self.text[*start..end].trim_end_matches(['\n', '\r'])
    }
}

pub struct LinesView {
    lines: Arc<Lines>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    at: Option<usize>,
    /// The other end of the marked lines.
    mark: Option<usize>,
    offset: f32,
    /// The file these lines are of, which takes comments on them, and the commented ones.
    file: Option<(WeakEntity<FileView>, Marked)>,
}

impl LinesView {
    pub fn new(lines: Arc<Lines>, cx: &mut Context<Self>) -> Self {
        Self {
            lines,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            at: None,
            mark: None,
            offset: 0.,
            file: None,
        }
    }

    pub(super) fn commented_by(mut self, file: WeakEntity<FileView>, marked: Marked) -> Self {
        self.file = Some((file, marked));
        self
    }

    pub fn text(&self) -> &str {
        self.lines.text()
    }

    /// The marked lines, counted from 0.
    pub fn selected(&self) -> Option<(usize, usize)> {
        let at = self.at?;
        let from = self.mark.unwrap_or(at);
        Some((from.min(at), from.max(at)))
    }

    /// Marks a line; with `extend` all from the one marked before.
    fn select(&mut self, index: usize, extend: bool, cx: &mut Context<Self>) {
        self.mark = if extend { self.mark.or(self.at) } else { None };
        self.at = Some(index);
        cx.notify();
    }

    /// Scrolls to a line, counted from 1.
    pub fn reveal(&mut self, line: u32, cx: &mut Context<Self>) {
        let index = (line.max(1) as usize - 1).min(self.lines.count() - 1);
        self.at = Some(index);
        self.mark = None;
        self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        cx.notify();
    }

    fn scroll_sideways(&mut self, by: f32, cx: &mut Context<Self>) {
        let widest = LONGEST_LINE as f32 * code_column(Theme::installed(cx));
        let next = (self.offset + by).clamp(0., widest);
        if next != self.offset {
            self.offset = next;
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "left" => self.scroll_sideways(-SIDE_STEP, cx),
            "right" => self.scroll_sideways(SIDE_STEP, cx),
            key => {
                let Some(at) = step(key, self.at, self.lines.count()) else {
                    return;
                };
                self.mark = None;
                self.at = Some(at);
                self.scroll.scroll_to_item(at, ScrollStrategy::Center);
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn row(
        &self,
        index: usize,
        number_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = self.lines.line(index);
        let mut shown: String = line.chars().take(LONGEST_LINE).collect();
        if shown.len() < line.len() {
            shown.push('…');
        }
        let marked = self
            .selected()
            .is_some_and(|(first, last)| (first..=last).contains(&index));
        let commented = self.file.as_ref().is_some_and(|(_, marked)| {
            let marked = marked.borrow();
            marked
                .iter()
                .any(|(first, last)| (*first..=*last).contains(&index))
        });
        let number = div()
            .id(("long-text-number", index))
            .flex_none()
            .w(px(number_width))
            .pr_3()
            .text_right()
            .text_color(theme.colors.muted_foreground)
            .child((index + 1).to_string());
        let number = match &self.file {
            Some((file, _)) => {
                let file = file.clone();
                let label = diff_strings::COMMENT_ON_LINE;
                number
                    .role(Role::Button)
                    .aria_label(label.replace("{line}", &(index + 1).to_string()))
                    .cursor_pointer()
                    .hover(|number| number.bg(theme.colors.accent))
                    .on_click(move |_, window, cx| {
                        let file = file.clone();
                        // The file reads these lines, so not while they are being clicked.
                        window.defer(cx, move |window, cx| {
                            let _ = file.update(cx, |file, cx| {
                                file.comment_on_row(index, window, cx);
                            });
                        });
                    })
            }
            None => number,
        };
        div()
            .id(("long-text-line", index))
            .flex()
            .w_full()
            .h(px(LINE_HEIGHT))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.select(index, event.modifiers().shift, cx);
            }))
            .bg(if marked {
                theme.colors.accent
            } else if commented {
                theme.colors.primary.opacity(0.07)
            } else {
                theme.colors.transparent
            })
            .child(number)
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .relative()
                        .left(px(-self.offset))
                        .whitespace_nowrap()
                        .child(shown.replace('\t', "    ")),
                ),
            )
            .into_any_element()
    }
}

impl Render for LinesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Rc::new(Theme::installed(cx).clone());
        let digits = self.lines.count().max(1).ilog10() + 1;
        let number_width = (digits.max(3) as f32) * code_column(&theme) + 24.;
        let summary = strings::LINES
            .replace("{count}", &count_label(self.lines.count()))
            .replace("{size}", &size_label(self.lines.text().len()));
        let row_theme = Rc::clone(&theme);
        div()
            .id("long-text")
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
                this.scroll_sideways(-f32::from(delta.x), cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(summary),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .font_family(code_font(cx))
                    .text_size(theme.typography.code_size)
                    .line_height(px(LINE_HEIGHT))
                    .child(
                        uniform_list(
                            "long-text-lines",
                            self.lines.count(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|index| this.row(index, number_width, &row_theme, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn finds_each_line() {
        let lines = Lines::new("a\r\n\nlast é\n".into());
        let read: Vec<&str> = (0..lines.count()).map(|index| lines.line(index)).collect();
        assert_eq!(read, ["a", "", "last é"]);
        assert_eq!(lines.line(9), "");
        assert_eq!(Lines::new(String::new()).count(), 1);
        assert_eq!(Lines::new("\n\n".into()).count(), 2);
    }
}

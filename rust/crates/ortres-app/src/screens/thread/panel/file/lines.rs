//! A text that is too long to edit here, one row per line. Only the lines in sight are laid out.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;

use super::comment::Marked;
use super::{FileView, strings};
use crate::screens::thread::panel::diff::strings as diff_strings;
use crate::screens::thread::panel::shared::{code_column, code_font, count_label, size_label};
use crate::screens::thread::panel::tree::step;
use crate::theme::Theme;
use crate::ui::input::{InputSize, input_state};
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField};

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

struct FindIn {
    input: Entity<InputState>,
    matches: Vec<usize>,
    at: usize,
    _subscription: Subscription,
}

pub struct LinesView {
    lines: Arc<Lines>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    at: Option<usize>,
    /// The other end of the marked lines.
    mark: Option<usize>,
    offset: f32,
    find: Option<FindIn>,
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
            find: None,
            file: None,
        }
    }

    pub(super) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        let input = input_state(window, cx, strings::FIND_IN_FILE);
        let subscription =
            cx.subscribe_in(
                &input,
                window,
                |this, input, event, _window, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value().to_string();
                        this.search_found(query, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_found(if *shift { -1 } else { 1 }, cx);
                    }
                    _ => {}
                },
            );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.find = Some(FindIn {
            input,
            matches: Vec::new(),
            at: 0,
            _subscription: subscription,
        });
        self.search_found(String::new(), cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn search_found(&mut self, query: String, cx: &mut Context<Self>) {
        let needle = query.trim().to_lowercase();
        let matches: Vec<usize> = if needle.is_empty() {
            Vec::new()
        } else {
            (0..self.lines.count())
                .filter(|index| self.lines.line(*index).to_lowercase().contains(&needle))
                .collect()
        };
        let start = self.at.unwrap_or(0);
        let at = matches.iter().position(|line| *line >= start).unwrap_or(0);
        if let Some(find) = &mut self.find {
            find.matches = matches;
            find.at = at;
        }
        self.jump_found(cx);
    }

    pub(super) fn step_found(&mut self, direction: isize, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find
            && !find.matches.is_empty()
        {
            let count = find.matches.len() as isize;
            find.at = (find.at as isize + direction).rem_euclid(count) as usize;
        }
        self.jump_found(cx);
    }

    fn jump_found(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else {
            return;
        };
        let Some(line) = find.matches.get(find.at).copied() else {
            cx.notify();
            return;
        };
        self.at = Some(line);
        self.mark = None;
        self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        cx.notify();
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

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.key == "f"
            && keys.modifiers.secondary(cx)
            && !keys.modifiers.shift
            && !keys.modifiers.alt
        {
            self.open_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if keys.key == "escape" && self.find.is_some() {
            self.close_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if keys.modifiers.modified() {
            return;
        }
        match keys.key.as_str() {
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
        let find_bar = self.find.as_ref().map(|find| {
            let query = find.input.read(cx).value().trim().to_owned();
            let status = if query.is_empty() {
                String::new()
            } else if find.matches.is_empty() {
                "0/0".to_owned()
            } else {
                format!(
                    "{}/{}",
                    find.at.min(find.matches.len() - 1) + 1,
                    find.matches.len()
                )
            };
            let view = cx.entity();
            let previous = view.clone();
            let next = view.clone();
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(theme.colors.border.opacity(0.6))
                .child(
                    div().flex_1().child(
                        InputField::new("long-text-find", find.input.clone())
                            .size(InputSize::Sm)
                            .aria_label(strings::FIND_IN_FILE),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(status),
                )
                .child(
                    Button::new("long-text-previous-match")
                        .label(strings::PREVIOUS_MATCH)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(move |_, _, cx| {
                            previous.update(cx, |this, cx| this.step_found(-1, cx));
                        }),
                )
                .child(
                    Button::new("long-text-next-match")
                        .label(strings::NEXT_MATCH)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(move |_, _, cx| {
                            next.update(cx, |this, cx| this.step_found(1, cx));
                        }),
                )
        });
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
            .children(find_bar)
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

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};

    use super::*;

    fn long_text() -> String {
        (0..600)
            .map(|line| {
                if line == 500 {
                    "the far needle".to_owned()
                } else {
                    format!("line {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn open_long_view(
        text: String,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<LinesView>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&crate::theme::Theme::light(), cx);
        });
        let lines = Arc::new(Lines::new(text));
        let handle = cx.add_window(move |_, cx| LinesView::new(lines, cx));
        let view = handle.root(cx).unwrap();
        let window: AnyWindowHandle = handle.into();
        cx.update_window(window, |_, window, cx| {
            let focus = view.read(cx).focus_handle();
            window.focus(&focus, cx);
        })
        .unwrap();
        (window, view)
    }

    fn find_text(
        window: AnyWindowHandle,
        view: Entity<LinesView>,
        query: &str,
        cx: &mut TestAppContext,
    ) {
        let find_key = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-f"
        };
        cx.simulate_keystrokes(window, find_key);
        cx.run_until_parked();
        cx.simulate_input(window, query);
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        let _ = view;
    }

    #[gpui_kit::test]
    fn find_in_a_long_file_jumps_to_a_match_far_below(cx: &mut TestAppContext) {
        let (window, view) = open_long_view(long_text(), cx);
        find_text(window, view.clone(), "far needle", cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected(), Some((500, 500)));
        });
    }

    #[gpui_kit::test]
    fn find_in_an_attached_text_file_jumps_to_a_match_far_below(cx: &mut TestAppContext) {
        // A message attachment is shown through the same LongLines view.
        let (window, view) = open_long_view(long_text(), cx);
        find_text(window, view.clone(), "line 599", cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected(), Some((599, 599)));
        });
    }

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

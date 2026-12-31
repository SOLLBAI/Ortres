//! Tables and notebooks. A table draws only the rows and columns in sight, so one of many
//! thousands of rows scrolls as well as a short one.

pub mod notebook;
pub mod sheet;
mod strings;

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::sheet::{Sheet, Sort};
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::shared::{count_label, message, size_label};
use crate::screens::thread::panel::tree::step;
use crate::theme::Theme;

pub const SCREEN_ID: &str = "D6";
pub const IMPLEMENTED: bool = true;

const ROW_HEIGHT: f32 = 29.;
/// The column of row numbers.
const ROW_NUMBERS: f32 = 56.;
const NARROWEST: f32 = 128.;
const WIDEST: f32 = 320.;
/// Room for the arrow of a sorted column and the space around a cell.
const CELL_MARGIN: f32 = 36.;
const CHARACTER: f32 = 7.;
const SIDE_STEP: f32 = 80.;

/// A table is shown in a file tab, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// No tab of its own: [`super::FileView`] shows the table.
pub fn part(_: &Entity<ThreadContext>, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

pub struct TableView {
    sheet: Arc<Sheet>,
    sort: Option<Sort>,
    order: Vec<u32>,
    /// Where each column starts, and where the last one ends.
    edges: Vec<f32>,
    rows: UniformListScrollHandle,
    side: ScrollHandle,
    focus: FocusHandle,
    at: Option<usize>,
}

/// The columns that can be seen from `left` to `left + width`, with one more on each side.
fn columns_in(edges: &[f32], left: f32, width: f32) -> Range<usize> {
    let columns = edges.len().saturating_sub(1);
    let first = edges.partition_point(|edge| *edge <= left);
    let last = edges.partition_point(|edge| *edge < left + width);
    first.saturating_sub(2).min(columns)..(last + 1).min(columns)
}

impl TableView {
    pub fn new(sheet: Arc<Sheet>, cx: &mut Context<Self>) -> Self {
        let mut edges = vec![0.];
        let mut edge = 0.;
        for characters in sheet.widths() {
            edge += (characters as f32 * CHARACTER + CELL_MARGIN).clamp(NARROWEST, WIDEST);
            edges.push(edge);
        }
        Self {
            order: sheet.order(None),
            sheet,
            sort: None,
            edges,
            rows: UniformListScrollHandle::new(),
            side: ScrollHandle::new(),
            focus: cx.focus_handle(),
            at: None,
        }
    }

    fn sort_by(&mut self, column: usize, cx: &mut Context<Self>) {
        self.sort = Sort::next(self.sort, column);
        self.order = self.sheet.order(self.sort);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let side = |by: f32| {
            let offset = self.side.offset();
            let most = f32::from(self.side.max_offset().x);
            let left = (f32::from(offset.x) + by).clamp(-most, 0.);
            self.side.set_offset(point(px(left), offset.y));
        };
        match event.keystroke.key.as_str() {
            "left" => side(SIDE_STEP),
            "right" => side(-SIDE_STEP),
            key => {
                let Some(at) = step(key, self.at, self.order.len()) else {
                    return;
                };
                self.at = Some(at);
                self.rows.scroll_to_item(at, ScrollStrategy::Center);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn width(&self, column: usize) -> f32 {
        self.edges[column + 1] - self.edges[column]
    }

    fn head(&self, columns: Range<usize>, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let start = self.edges[columns.start];
        let cells = columns.map(|column| {
            let name = self.sheet.header.get(column).cloned().unwrap_or_default();
            let sort = self.sort.filter(|sort| sort.column == column);
            div()
                .id(("table-head", column))
                .role(Role::ColumnHeader)
                .aria_label(strings::SORT.replace("{column}", &name))
                .tab_index(0)
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .w(px(self.width(column)))
                .h_full()
                .px_3()
                .border_r_1()
                .border_color(theme.colors.border.opacity(0.4))
                .cursor_pointer()
                .hover(|head| head.bg(theme.colors.accent))
                .focus_visible(|head| head.bg(theme.colors.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(column, cx)))
                .child(div().min_w_0().truncate().child(one_line(&name)))
                .when_some(sort, |head, sort| {
                    head.child(
                        Icon::new(if sort.descending {
                            IconName::SortDescending
                        } else {
                            IconName::SortAscending
                        })
                        .size(px(12.)),
                    )
                })
        });
        div()
            .flex()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .pl(px(ROW_NUMBERS + start))
            .bg(theme.colors.muted.opacity(0.6))
            .border_b_1()
            .border_color(theme.colors.border)
            .font_weight(FontWeight::MEDIUM)
            .children(cells)
            .into_any_element()
    }

    fn row(&self, index: usize, columns: Range<usize>, theme: &Theme) -> AnyElement {
        let Some(row) = self.order.get(index).copied() else {
            return div().into_any_element();
        };
        let start = self.edges[columns.start];
        let cells = columns.map(|column| {
            div()
                .flex_none()
                .w(px(self.width(column)))
                .px_3()
                .border_r_1()
                .border_color(theme.colors.border.opacity(0.4))
                .truncate()
                .child(one_line(self.sheet.cell(row as usize, column)))
        });
        div()
            .flex()
            .items_center()
            .w_full()
            .h(px(ROW_HEIGHT))
            .border_b_1()
            .border_color(theme.colors.border.opacity(0.6))
            .when(index % 2 == 1, |row| {
                row.bg(theme.colors.muted.opacity(0.3))
            })
            .when(self.at == Some(index), |row| row.bg(theme.colors.accent))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_end()
                    .w(px(ROW_NUMBERS))
                    .h_full()
                    .px_2()
                    .border_r_1()
                    .border_color(theme.colors.border)
                    .text_color(theme.colors.muted_foreground)
                    .child((row + 1).to_string()),
            )
            .child(div().flex_none().w(px(start)))
            .children(cells)
            .into_any_element()
    }
}

/// One row is one line, whatever the cell holds.
fn one_line(text: &str) -> SharedString {
    text.replace(['\r', '\n'], " ").into()
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sheet.columns == 0 {
            return message("table-empty", strings::EMPTY, Theme::installed(cx));
        }
        let theme = Rc::new(Theme::installed(cx).clone());
        let left = (-f32::from(self.side.offset().x) - ROW_NUMBERS).max(0.);
        // Before the first frame the room is not measured; the window is never narrower.
        let room = match f32::from(self.side.bounds().size.width) {
            width if width > 0. => width,
            _ => f32::from(window.viewport_size().width),
        };
        let columns = columns_in(&self.edges, left, room);
        let total = ROW_NUMBERS + self.edges.last().copied().unwrap_or(0.);
        let rows = count_label(self.sheet.rows.len());
        let summary = strings::SUMMARY
            .replace("{rows}", &rows)
            .replace("{columns}", &count_label(self.sheet.columns))
            .replace("{size}", &size_label(self.sheet.bytes));
        let mut about = vec![summary];
        if self.sheet.cut_columns {
            about.push(strings::CUT_COLUMNS.to_owned());
        }
        if self.sheet.cut_rows {
            about.push(strings::CUT_ROWS.replace("{rows}", &rows));
        }
        let row_theme = Rc::clone(&theme);
        let head = self.head(columns.clone(), &theme, cx);
        div()
            .id("table")
            .role(Role::Table)
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .text_xs()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .text_color(theme.colors.muted_foreground)
                    .children(about),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("table-side")
                            .size_full()
                            .overflow_x_scroll()
                            .track_scroll(&self.side)
                            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .h_full()
                                    .min_w_full()
                                    .w(px(total))
                                    .child(head)
                                    .child(
                                        uniform_list(
                                            "table-rows",
                                            self.order.len(),
                                            cx.processor(move |this, range: Range<usize>, _, _| {
                                                range
                                                    .map(|index| {
                                                        this.row(index, columns.clone(), &row_theme)
                                                    })
                                                    .collect::<Vec<_>>()
                                            }),
                                        )
                                        .track_scroll(&self.rows)
                                        .flex_1()
                                        .min_h_0(),
                                    ),
                            ),
                    )
                    .vertical_scrollbar(&self.rows)
                    .horizontal_scrollbar(&self.side),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn draws_only_the_columns_in_sight() {
        let edges: Vec<f32> = (0..=1000).map(|column| column as f32 * 100.).collect();
        assert_eq!(columns_in(&edges, 0., 500.), 0..6);
        assert_eq!(columns_in(&edges, 5_050., 500.), 49..57);
        assert_eq!(columns_in(&edges, 99_500., 500.), 994..1000);
        assert_eq!(columns_in(&[0.], 0., 500.), 0..0);
    }
}

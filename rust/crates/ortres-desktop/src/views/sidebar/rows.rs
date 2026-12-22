//! Draws one entry of the list and acts on clicks in it.

use std::collections::BTreeSet;

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    Align2, Color32, CornerRadius, FontId, Id, Key, Pos2, Rect, Response, RichText, Role, Sense,
    Shape, Stroke, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo,
};

use super::list::{Dot, Entry, ThreadRow};
use super::model::{Section, Status};
use super::{
    Action, Asked, MINUTE_MS, Rename, Sidebar, Source, ViewContext, color, open, open_thread,
    pin_command,
};
use crate::views::settings::COLLAPSED_PROJECTS;

pub(super) const ROW_HEIGHT: f32 = 32.0;
const INDENT: f32 = 16.0;
const PADDING: f32 = 8.0;
pub(super) const PIN_WIDTH: f32 = 18.0;

impl Sidebar {
    pub(super) fn entry(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        source: &Source,
        entry: &Entry,
        highlighted: bool,
        asked: &mut Asked,
    ) {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HEIGHT), Sense::click());
        match entry {
            Entry::Project {
                key,
                title,
                collapsed,
                hidden,
                dot,
            } => {
                label_for_screen_readers(&response, title);
                hover_fill(ui, cx, rect, response.hovered());
                chevron(ui, rect.left() + PADDING + 4.0, rect, !*collapsed, cx);
                let mut right = rect.right() - PADDING;
                if *collapsed && *hidden > 0 {
                    right = trailing(ui, rect, right, &hidden.to_string(), muted(cx));
                }
                if let Some(dot) = dot {
                    let tone = match dot {
                        Dot::Attention => Tone::Warning,
                        Dot::Failed => Tone::Error,
                        Dot::Unread => Tone::Success,
                        Dot::Working => Tone::Info,
                    };
                    let center = Pos2::new(right - 3.0, rect.center().y);
                    ui.painter()
                        .circle_filled(center, 3.0, status_color(ui, tone));
                    right -= 12.0;
                }
                text(
                    ui,
                    rect.left() + PADDING + 14.0,
                    right,
                    rect,
                    title,
                    FontId::proportional(13.0),
                    color(cx.tokens.foreground),
                );
                if response.clicked() {
                    let mut closed: BTreeSet<&str> =
                        cx.preferences.strings(COLLAPSED_PROJECTS).collect();
                    if !closed.remove(key.as_str()) {
                        closed.insert(key);
                    }
                    asked.action = Some(Action::SetPreference {
                        key: COLLAPSED_PROJECTS.to_owned(),
                        value: closed.into_iter().collect(),
                    });
                    self.revision += 1;
                    ui.ctx().request_repaint();
                }
            }
            Entry::Older {
                scope,
                project_ids,
                count,
            } => {
                let loading = self.older.loading.contains(scope);
                let title = if loading {
                    cx.i18n.t("Loading")
                } else if self.older.failed.contains(scope) {
                    cx.i18n.t("Could not load older threads. Retry")
                } else {
                    cx.i18n.plural(
                        "{count, plural, one {{count} older thread} other {{count} older threads}}",
                        *count,
                    )
                };
                label_for_screen_readers(&response, &title);
                hover_fill(ui, cx, rect, response.hovered() && !loading);
                let left = rect.left() + PADDING + INDENT;
                chevron(ui, left + 4.0, rect, true, cx);
                text(
                    ui,
                    left + 14.0,
                    rect.right() - PADDING,
                    rect,
                    &title,
                    FontId::proportional(12.0),
                    muted(cx),
                );
                if response.clicked() && !loading {
                    asked.older = Some((scope.clone(), project_ids.clone()));
                }
            }
            Entry::Snoozed { count, expanded } => {
                let title = cx.i18n.in_context("sidebar section", "Snoozed");
                label_for_screen_readers(&response, &title);
                hover_fill(ui, cx, rect, response.hovered());
                chevron(ui, rect.left() + PADDING + 4.0, rect, *expanded, cx);
                trailing(
                    ui,
                    rect,
                    rect.right() - PADDING,
                    &count.to_string(),
                    muted(cx),
                );
                text(
                    ui,
                    rect.left() + PADDING + 14.0,
                    rect.right() - 40.0,
                    rect,
                    &title,
                    FontId::proportional(12.0),
                    muted(cx),
                );
                if response.clicked() {
                    self.snoozed_expanded = !self.snoozed_expanded;
                    self.revision += 1;
                }
            }
            Entry::Thread { row, nested } => {
                self.thread_row(
                    ui,
                    cx,
                    source,
                    rect,
                    &response,
                    row,
                    *nested,
                    highlighted,
                    asked,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn thread_row(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        source: &Source,
        rect: Rect,
        response: &Response,
        row: &ThreadRow,
        nested: bool,
        highlighted: bool,
        asked: &mut Asked,
    ) {
        label_for_screen_readers(response, &row.title);
        let active = open_thread(cx) == Some(row.id.as_str());
        if active || highlighted {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), color(cx.tokens.border));
        } else {
            hover_fill(ui, cx, rect, response.hovered());
        }
        let left = rect.left() + PADDING + if nested { INDENT } else { 0.0 };
        let mut right = rect.right() - PADDING;

        let (label, tint) = trailing_label(ui, cx, row, source.now_ms);
        if !label.is_empty() {
            right = trailing(ui, rect, right, &label, tint);
        }

        let pinned = row.pinned;
        let hovered = ui.rect_contains_pointer(rect);
        if (pinned || hovered) && row.section != Section::Snoozed {
            let button = Rect::from_min_max(
                Pos2::new(right - PIN_WIDTH, rect.top() + 6.0),
                Pos2::new(right, rect.bottom() - 6.0),
            );
            let hint = cx
                .i18n
                .t(if pinned { "Unpin thread" } else { "Pin thread" });
            let pin = ui.interact(button, Id::unique(("sidebar-pin", &row.id)), Sense::click());
            label_for_screen_readers(&pin, &hint);
            let tint = if pin.hovered() {
                color(cx.tokens.accent)
            } else {
                muted(cx)
            };
            pin_icon(ui, button.center(), tint, pinned);
            if pin.on_hover_text(hint).clicked() {
                asked.command = Some(pin_command(source, row));
            }
            right -= PIN_WIDTH + 2.0;
        }

        if let Some(rename) = self
            .rename
            .as_mut()
            .filter(|rename| rename.thread_id == row.id)
        {
            let area = Rect::from_min_max(
                Pos2::new(left - 4.0, rect.top() + 4.0),
                Pos2::new(right - 4.0, rect.bottom() - 4.0),
            );
            if let Some(done) = rename_field(ui, cx, area, rename) {
                self.finish_rename(cx, done, asked);
            }
            return;
        }

        let receded = !active
            && !row.unread
            && !row.woke
            && matches!(
                row.status,
                Status::Preparing | Status::Working | Status::Waiting | Status::Ready
            );
        let tint = if receded && row.section == Section::Settled {
            muted(cx)
        } else {
            color(cx.tokens.foreground)
        };
        text(
            ui,
            left,
            right - 4.0,
            rect,
            &row.title,
            FontId::proportional(13.0),
            tint,
        );

        if response.clicked() {
            asked.action = Some(open(source, &row.id));
        }
        if response.double_clicked() {
            self.start_rename(row);
        }
        response.context_menu(|ui| self.row_menu(ui, cx, source, row, asked));
    }
}

/// `Some(true)` to send the title, `Some(false)` to drop it.
fn rename_field(
    ui: &mut Ui,
    cx: &ViewContext<'_>,
    area: Rect,
    rename: &mut Rename,
) -> Option<bool> {
    let id = Id::unique(("sidebar-rename", &rename.thread_id));
    let mut ui = ui.new_child(UiBuilder::new().max_rect(area));
    let mut output = TextEdit::singleline(&mut rename.text)
        .id(id)
        .desired_width(area.width())
        .show(&mut ui);
    output
        .response
        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, cx.i18n.t("Thread title")));
    if rename.focus {
        rename.focus = false;
        output.response.request_focus();
        output.state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(0),
            CCursor::new(rename.text.chars().count()),
        )));
        output.state.store(ui.ctx(), id);
        return None;
    }
    if output.response.lost_focus() {
        return Some(!ui.input(|input| input.key_pressed(Key::Escape)));
    }
    // Scrolled away and back: the field takes the keyboard again.
    if !output.response.has_focus() {
        output.response.request_focus();
    }
    None
}

/// The status of a row, or how long ago it was active.
fn trailing_label(
    ui: &Ui,
    cx: &ViewContext<'_>,
    row: &ThreadRow,
    now_ms: i64,
) -> (String, Color32) {
    if let Some(wake) = row.wake_ms {
        let minutes = (wake / MINUTE_MS - now_ms / MINUTE_MS).max(1);
        let (message, name, amount) = if minutes < 60 {
            ("{minutes}m", "minutes", minutes)
        } else if minutes < 24 * 60 {
            ("{hours}h", "hours", (minutes + 59) / 60)
        } else {
            ("{days}d", "days", (minutes + 24 * 60 - 1) / (24 * 60))
        };
        let label = cx.i18n.with(message, &[(name, &amount.to_string())]);
        return (label, status_color(ui, Tone::Info));
    }
    let said = |context: &str, message: &str| cx.i18n.in_context(context, message);
    let status = match row.status {
        Status::Preparing => Some((cx.i18n.t("Setting up"), Tone::Info)),
        Status::Working if row.goal => {
            Some((said("thread status: working on a goal", "Goal"), Tone::Info))
        }
        Status::Working => Some((said("thread status", "Working"), Tone::Info)),
        Status::Waiting => Some((said("thread status", "Waiting"), Tone::Muted)),
        Status::Approval => Some((
            said("thread status: needs approval", "Approval"),
            Tone::Warning,
        )),
        Status::Input => Some((
            said("thread status: needs user input", "Input"),
            Tone::Indigo,
        )),
        Status::Request => Some((said("thread status: guest request", "Request"), Tone::Guest)),
        Status::Limited => Some((
            said("thread status: usage limited", "Limited"),
            Tone::Warning,
        )),
        Status::Failed => Some((said("thread status", "Failed"), Tone::Error)),
        Status::Ready if row.woke => Some((
            said("thread status: woke from snooze", "Woke"),
            Tone::Warning,
        )),
        Status::Ready if row.unread => Some((said("thread status", "Done"), Tone::Success)),
        Status::Ready => None,
    };
    if let Some((label, tone)) = status {
        let tint = match tone {
            Tone::Muted => muted(cx),
            tone => status_color(ui, tone),
        };
        return (label, tint);
    }
    let label = row.activity_ms.map_or_else(String::new, |at| {
        let minutes = (now_ms - at).max(0) / MINUTE_MS;
        let ago = |context: &str, message: &str, count: i64| {
            cx.i18n
                .in_context_with(context, message, &[("count", &count.to_string())])
        };
        match minutes {
            0 => cx.i18n.in_context("relative time", "now"),
            1..60 => ago("minutes, abbreviated", "{count}m", minutes),
            60..1440 => ago("hours, abbreviated", "{count}h", minutes / 60),
            _ => ago("days, abbreviated", "{count}d", minutes / (24 * 60)),
        }
    });
    (label, muted(cx))
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Muted,
    Info,
    Warning,
    Indigo,
    Guest,
    Error,
    Success,
}

/// The web app's status palette; the shell tokens have no status colours.
pub(super) fn status_color(ui: &Ui, tone: Tone) -> Color32 {
    let (light, dark) = match tone {
        Tone::Muted => return ui.visuals().weak_text_color(),
        Tone::Info => ("#1D4ED8", "#60A5FA"),
        Tone::Warning => ("#B45309", "#FBBF24"),
        Tone::Indigo => ("#4F46E5", "#A5B4FC"),
        Tone::Guest => ("#7C3AED", "#C4B5FD"),
        Tone::Error => ("#B91C1C", "#F87171"),
        Tone::Success => ("#047857", "#34D399"),
    };
    color(if ui.visuals().dark_mode { dark } else { light })
}

fn muted(cx: &ViewContext<'_>) -> Color32 {
    color(cx.tokens.muted)
}

pub(super) fn muted_text(cx: &ViewContext<'_>, message: &str) -> RichText {
    RichText::new(cx.i18n.t(message)).color(muted(cx)).small()
}

fn label_for_screen_readers(response: &Response, label: &str) {
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
}

fn hover_fill(ui: &Ui, cx: &ViewContext<'_>, rect: Rect, hovered: bool) {
    if hovered {
        let tint = color(cx.tokens.border).gamma_multiply(0.6);
        ui.painter().rect_filled(rect, CornerRadius::same(6), tint);
    }
}

/// One line between `left` and `right`, cut with an ellipsis.
fn text(ui: &Ui, left: f32, right: f32, row: Rect, value: &str, font: FontId, tint: Color32) {
    let mut job = LayoutJob::single_section(value.to_owned(), TextFormat::simple(font, tint));
    job.wrap = TextWrapping::truncate_at_width((right - left).max(0.0));
    let galley = ui.painter().layout_job(job);
    let pos = Pos2::new(left, row.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, tint);
}

/// Text that ends at `right`; returns where the next thing to its left ends.
fn trailing(ui: &Ui, row: Rect, right: f32, value: &str, tint: Color32) -> f32 {
    let drawn = ui.painter().text(
        Pos2::new(right, row.center().y),
        Align2::RIGHT_CENTER,
        value,
        FontId::proportional(11.5),
        tint,
    );
    drawn.left() - 6.0
}

fn chevron(ui: &Ui, x: f32, row: Rect, open: bool, cx: &ViewContext<'_>) {
    let center = Pos2::new(x, row.center().y);
    let points = if open {
        [(-3.5, -2.0), (3.5, -2.0), (0.0, 2.5)]
    } else {
        [(-2.0, -3.5), (-2.0, 3.5), (2.5, 0.0)]
    };
    let points = points
        .into_iter()
        .map(|(dx, dy)| center + Vec2::new(dx, dy))
        .collect();
    ui.painter()
        .add(Shape::convex_polygon(points, muted(cx), Stroke::NONE));
}

/// A pushpin: filled while pinned.
fn pin_icon(ui: &Ui, center: Pos2, tint: Color32, pinned: bool) {
    let head = center + Vec2::new(0.0, -2.5);
    let painter = ui.painter();
    if pinned {
        painter.circle_filled(head, 3.5, tint);
    } else {
        painter.circle_stroke(head, 3.0, Stroke::new(1.2, tint));
    }
    painter.line_segment(
        [head + Vec2::new(0.0, 3.0), head + Vec2::new(0.0, 8.0)],
        Stroke::new(1.2, tint),
    );
}

//! Draws one row.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::load::SizeHint;
use eframe::egui::{
    Align, Button, CornerRadius, FontFamily, FontId, Frame, Image, Label, Layout, Margin, Rect,
    RichText, Role, Sense, Shape, Stroke, TextStyle, TextureOptions, Ui, UiBuilder, WidgetInfo,
    pos2, vec2,
};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use ortres_client::timeline::Fold;
use serde_json::Value;

use super::images::{ATTACHMENT_SCHEME, Images, MARKDOWN_SCHEME};
use super::labels::Line;
use super::rows::{RowKey, RowKind, TimelineRow};
use super::tool_detail::{Fetch, Fetched};
use crate::i18n::I18n;
use crate::views::clock::Clock;
use crate::views::color;
use crate::window_shell::ThemeTokens;

const BUBBLE_SHARE: f32 = 0.8;
const BUBBLE_RADIUS: u8 = 14;
const BUBBLE_PADDING: [f32; 2] = [12.0, 8.0];
const IMAGE_SIZE: [f32; 2] = [320.0, 240.0];
pub(super) const SMALL_TEXT: f32 = 12.5;
const TIME_TEXT: f32 = 12.0;
const TIME_HEIGHT: f32 = 18.0;

/// Collapsed work being loaded, by item id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkLoad {
    Loading,
    Failed,
}

pub struct Painter<'a> {
    pub tokens: &'a ThemeTokens,
    pub i18n: &'a I18n,
    pub markdown: &'a mut CommonMarkCache,
    pub images: &'a Images,
    pub work: &'a HashMap<Arc<str>, WorkLoad>,
    pub clock: &'a Clock,
    pub now_ms: i64,
    /// The items whose collapsed work the reader asked for.
    pub asked_work: Vec<Arc<str>>,
    /// The fold the reader clicked.
    pub toggled: Option<(RowKey, Fold)>,
    /// What the server sent of opened steps.
    pub fetched: &'a HashMap<Fetch, Fetched>,
    pub asked_details: Vec<Fetch>,
    /// The row the reader clicked to open or close, and its name among the open ones.
    pub toggled_step: Option<(RowKey, String)>,
    /// The thread the reader clicked to go to.
    pub opened_thread: Option<String>,
    /// The run whose changes the reader clicked.
    pub opened_changes: Option<String>,
}

/// The text sizes and colors of messages, for everything drawn in `ui`.
pub fn apply_style(ui: &mut Ui, tokens: &ThemeTokens) {
    let style = ui.style_mut();
    for (text_style, size, family) in [
        (TextStyle::Body, 14.0, FontFamily::Proportional),
        (TextStyle::Button, 13.0, FontFamily::Proportional),
        (TextStyle::Heading, 21.0, FontFamily::Proportional),
        (TextStyle::Monospace, 12.5, FontFamily::Monospace),
    ] {
        style
            .text_styles
            .insert(text_style, FontId::new(size, family));
    }
    let foreground = color(tokens.foreground);
    let visuals = &mut style.visuals;
    // egui has no bold face: bold text is the full foreground, the rest a little softer.
    visuals.override_text_color = None;
    visuals.widgets.noninteractive.fg_stroke.color =
        foreground.lerp_to_gamma(color(tokens.muted), 0.3);
    visuals.widgets.active.fg_stroke.color = foreground;
    visuals.weak_text_color = Some(color(tokens.muted));
    visuals.extreme_bg_color = color(tokens.card);
    visuals.code.bg_color = color(tokens.border).gamma_multiply(0.6);
    visuals.image_loading_spinners = false;
}

impl Painter<'_> {
    pub fn row(&mut self, ui: &mut Ui, row: &mut TimelineRow) {
        let is_message = matches!(row.kind, RowKind::User { .. } | RowKind::Assistant { .. });
        let (top, bottom) = match (is_message, row.first, row.last) {
            (false, ..) => (3, 3),
            (true, first, last) => (if first { 12 } else { 0 }, if last { 8 } else { 12 }),
        };
        // The parts of one bubble touch.
        let bottom = match row.kind {
            RowKind::User { .. } if !row.last => 0,
            _ => bottom,
        };
        let margin = Margin {
            left: 0,
            right: 0,
            top,
            bottom,
        };
        Frame::NONE.inner_margin(margin).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match &row.kind {
                RowKind::User { .. } => {
                    self.user(ui, row);
                    self.time(ui, row, Align::Max);
                }
                RowKind::Fold { fold, label } => self.fold(ui, &row.key, fold, label),
                RowKind::Assistant { .. } => {
                    self.markdown(ui, row.text());
                    if row.last {
                        self.attachments(ui, row, Align::Min);
                    }
                    self.time(ui, row, Align::Min);
                }
                RowKind::Line(line) => self.line(ui, line),
                RowKind::Group(group) => self.tool_group(ui, &row.key, group),
                RowKind::Step(step) => self.step(ui, &row.key, step),
                RowKind::Agents(group) => self.agent_group(ui, &row.key, group),
                RowKind::Agent(agent) => self.agent(ui, agent),
                RowKind::Changes(changes) => self.turn_changes(ui, changes),
                RowKind::MoreWork { count } => self.more_work(ui, &row.key.item, *count),
                RowKind::Live(label) => self.live(ui, label),
            }
        });
    }

    pub(super) fn small(&self, text: impl Into<String>) -> RichText {
        RichText::new(text)
            .size(SMALL_TEXT)
            .color(color(self.tokens.muted))
    }

    pub(super) fn markdown(&mut self, ui: &mut Ui, text: &str) {
        CommonMarkViewer::new()
            .default_implicit_uri_scheme(MARKDOWN_SCHEME)
            .table_column_spacing(12.0)
            .show(ui, self.markdown, text);
        for uri in self.images.take_failures() {
            let name = uri.strip_prefix(MARKDOWN_SCHEME).unwrap_or(&uri);
            self.unavailable(ui, name);
        }
    }

    /// The message's time, in a line kept free for it and shown while the pointer is on the row.
    fn time(&self, ui: &mut Ui, row: &TimelineRow, side: Align) {
        let Some(at) = row.time else { return };
        let size = vec2(ui.available_width(), TIME_HEIGHT);
        let (line, _) = ui.allocate_exact_size(size, Sense::hover());
        let mut whole = ui.min_rect();
        whole.extend_with_y(line.bottom());
        if !ui.rect_contains_pointer(whole) {
            return;
        }
        let text = self.clock.day_aware(at, self.now_ms, self.i18n);
        let text = self.small(text).size(TIME_TEXT);
        let mut line = ui.new_child(
            UiBuilder::new()
                .id_salt("time")
                .max_rect(line)
                .layout(Layout::top_down(side)),
        );
        line.add(Label::new(text).selectable(false))
            .on_hover_ui(|ui| {
                ui.label(self.clock.full(at, self.i18n));
            });
    }

    fn fold(&mut self, ui: &mut Ui, key: &RowKey, fold: &Fold, label: &str) {
        ui.horizontal(|ui| {
            let (at, icon) = ui.allocate_exact_size(vec2(12.0, 16.0), Sense::click());
            let muted = color(self.tokens.muted);
            let points = if fold.expanded {
                [vec2(-3.5, -2.0), vec2(3.5, -2.0), vec2(0.0, 3.0)]
            } else {
                [vec2(-2.0, -3.5), vec2(3.0, 0.0), vec2(-2.0, 3.5)]
            };
            ui.painter().add(Shape::convex_polygon(
                points.map(|point| at.center() + point).to_vec(),
                muted,
                Stroke::NONE,
            ));
            let button = ui.add(Button::new(self.small(label)).frame(false));
            button.widget_info(|| {
                WidgetInfo::selected(
                    Role::DisclosureTriangle,
                    ui.is_enabled(),
                    fold.expanded,
                    label,
                )
            });
            if icon.clicked() || button.clicked() {
                self.toggled = Some((key.clone(), fold.clone()));
            }
        });
    }

    fn unavailable(&self, ui: &mut Ui, name: &str) {
        let label = self.i18n.t("Image unavailable");
        // A data: URL can be megabytes long.
        let name: String = name.chars().take(120).collect();
        ui.add(Label::new(self.small(format!("{label} · {name}"))).truncate());
    }

    fn user(&mut self, ui: &mut Ui, row: &mut TimelineRow) {
        let lane = ui.max_rect();
        let most = (lane.width() * BUBBLE_SHARE).floor();
        let whole = row.first && row.last;
        let bubble = row.bubble.filter(|_| whole).unwrap_or(most).min(most);
        if row.first {
            if let RowKind::User {
                author: Some(author),
                ..
            } = &row.kind
            {
                let author = self.small(author.as_str());
                ui.with_layout(Layout::top_down(Align::Max), |ui| ui.label(author));
            }
            self.attachments(ui, row, Align::Max);
        }
        if row.text().is_empty() {
            return;
        }
        let [side, above] = BUBBLE_PADDING;
        let corner = ui.cursor().left_top();
        let left = lane.right() - bubble;
        let top = if row.first { above } else { 0.0 };
        let background = ui.painter().add(Shape::Noop);
        let mut content = ui.new_child(UiBuilder::new().id_salt("bubble").max_rect(
            Rect::from_min_size(
                pos2(left + side, corner.y + top),
                vec2(most - 2.0 * side, lane.height()),
            ),
        ));
        self.markdown(&mut content, row.text());
        let used = content.min_rect();
        row.bubble = Some((used.width() + 2.0 * side).ceil());
        let bubble = Rect::from_min_max(
            pos2(left, corner.y),
            pos2(lane.right(), used.bottom() + above),
        );
        let radius = |round| if round { BUBBLE_RADIUS } else { 0 };
        let corners = CornerRadius {
            nw: radius(row.first),
            ne: radius(row.first),
            sw: radius(row.last),
            se: radius(row.last),
        };
        let fill = color(self.tokens.border).gamma_multiply(0.55);
        ui.painter()
            .set(background, Shape::rect_filled(bubble, corners, fill));
        ui.advance_cursor_after_rect(bubble);
    }

    fn attachments(&self, ui: &mut Ui, row: &TimelineRow, side: Align) {
        let attachments = row.item.get("attachments").and_then(Value::as_array);
        for attachment in attachments.into_iter().flatten() {
            let text = |key: &str| attachment.get(key).and_then(Value::as_str);
            let name = text("name").unwrap_or_default();
            ui.with_layout(Layout::top_down(side), |ui| {
                let image = text("id").filter(|_| text("type") == Some("image"));
                if let Some(id) = image {
                    self.attached_image(ui, id, name);
                } else {
                    Frame::group(ui.style()).show(ui, |ui| ui.label(self.small(name)));
                }
            });
        }
    }

    fn attached_image(&self, ui: &mut Ui, id: &str, name: &str) {
        let uri = format!("{ATTACHMENT_SCHEME}{id}");
        let options = TextureOptions::default();
        let loaded = ui
            .ctx()
            .try_load_texture(&uri, options, SizeHint::default());
        if loaded.is_err() {
            self.images.take_failures();
            self.unavailable(ui, name);
            return;
        }
        ui.add(
            Image::from_uri(uri)
                .fit_to_original_size(1.0)
                .max_size(IMAGE_SIZE.into())
                .corner_radius(8)
                .alt_text(name),
        )
        .on_hover_text(name);
    }

    fn line(&self, ui: &mut Ui, line: &Line) {
        ui.horizontal(|ui| {
            let mut label = self.small(line.label.as_str());
            if line.failed {
                label = label.color(ui.visuals().error_fg_color);
            }
            ui.add(Label::new(label).truncate());
            if let Some(detail) = &line.detail {
                let faint = color(self.tokens.muted).gamma_multiply(0.75);
                ui.add(Label::new(self.small(detail.as_str()).color(faint)).truncate());
            }
        });
    }

    fn more_work(&mut self, ui: &mut Ui, item: &Arc<str>, count: u64) {
        let state = self.work.get(item).copied();
        let text = match state {
            None => self
                .i18n
                .with("Show {count} more", &[("count", &count.to_string())]),
            Some(WorkLoad::Loading) => self.i18n.t("Loading work history"),
            Some(WorkLoad::Failed) => self.i18n.t("Couldn't load work. Click to retry."),
        };
        let button = Button::new(self.small(text)).frame(false);
        if ui
            .add_enabled(state != Some(WorkLoad::Loading), button)
            .clicked()
        {
            self.asked_work.push(Arc::clone(item));
        }
    }
}

//! The rows of the settings screen: title and description on the left, control on the right.

use eframe::egui::{
    Align, Align2, ComboBox, CursorIcon, FontId, Id, Layout, RichText, Role, Sense, Ui, Vec2,
    WidgetInfo,
};

use crate::views::{ViewContext, color};

const SWITCH: Vec2 = Vec2::new(32.0, 18.0);
const CONTROL_WIDTH: f32 = 220.0;

pub fn section(ui: &mut Ui, cx: &ViewContext<'_>, title: &str) {
    ui.add_space(16.0);
    ui.label(RichText::new(title).color(color(cx.tokens.muted)).small());
    ui.separator();
}

pub fn row(
    ui: &mut Ui,
    cx: &ViewContext<'_>,
    title: &str,
    description: Option<&str>,
    control: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - CONTROL_WIDTH).max(0.0));
            ui.label(title);
            if let Some(description) = description {
                let text = RichText::new(description)
                    .color(color(cx.tokens.muted))
                    .small();
                ui.label(text);
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), control);
    });
    ui.add_space(6.0);
}

/// The id of a control, by the key of the setting it changes.
pub fn control_id(key: &str) -> Id {
    Id::unique(("setting", key))
}

/// Returns the new value when clicked.
pub fn switch(ui: &mut Ui, cx: &ViewContext<'_>, key: &str, title: &str, on: bool) -> Option<bool> {
    let (_, rect) = ui.allocate_space(SWITCH);
    let response = ui
        .interact(rect, control_id(key), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, on, title));
    if ui.is_rect_visible(rect) {
        let fill = if on {
            cx.tokens.accent
        } else {
            cx.tokens.border
        };
        let fill = color(fill).gamma_multiply(if enabled { 1.0 } else { 0.5 });
        let radius = rect.height() / 2.0;
        ui.painter().rect_filled(rect, radius, fill);
        let x = if on {
            rect.right() - radius
        } else {
            rect.left() + radius
        };
        let center = eframe::egui::pos2(x, rect.center().y);
        ui.painter()
            .circle_filled(center, radius - 2.0, color(cx.tokens.card));
        if response.has_focus() {
            let stroke = ui.visuals().selection.stroke;
            ui.painter()
                .rect_stroke(rect, radius, stroke, eframe::egui::StrokeKind::Outside);
        }
    }
    response.clicked().then_some(!on)
}

/// A drop-down over `options` of (value, shown label); returns a newly picked value.
pub fn select<'a>(
    ui: &mut Ui,
    key: &str,
    current: &str,
    options: &'a [(&'a str, String)],
) -> Option<&'a str> {
    let shown = options
        .iter()
        .find(|(value, _)| *value == current)
        .map_or(current, |(_, label)| label);
    let mut picked = None;
    ComboBox::from_id_salt(control_id(key))
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for (value, label) in options {
                if ui.selectable_label(*value == current, label).clicked() && *value != current {
                    picked = Some(*value);
                }
            }
        });
    picked
}

/// A row that leads elsewhere; returns whether it was clicked.
pub fn link(ui: &mut Ui, cx: &ViewContext<'_>, title: &str) -> bool {
    let size = Vec2::new(ui.available_width(), 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Link, enabled, title));
    if ui.is_rect_visible(rect) {
        if response.hovered() || response.has_focus() {
            let fill = ui.visuals().widgets.hovered.weak_bg_fill;
            ui.painter().rect_filled(rect, 4.0, fill);
        }
        let font = FontId::proportional(14.0);
        ui.painter().text(
            rect.left_center(),
            Align2::LEFT_CENTER,
            title,
            font.clone(),
            color(cx.tokens.foreground),
        );
        ui.painter().text(
            rect.right_center(),
            Align2::RIGHT_CENTER,
            "↗",
            font,
            color(cx.tokens.muted),
        );
    }
    response.clicked()
}

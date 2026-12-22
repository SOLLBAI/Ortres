//! What the menu looks like.

use eframe::egui::{
    self, Align2, Area, Context, Frame, Id, Order, Rect, RichText, ScrollArea, Sense, Stroke, Vec2,
};

use super::Menu;
use crate::views::color;
use crate::window_shell::ThemeTokens;

const ROW_HEIGHT: f32 = 28.0;
const MAX_ROWS: f32 = 8.0;

impl Menu {
    /// Draws above `anchor`. Returns whether a row was clicked; it is then the highlighted one.
    pub fn show(&mut self, ctx: &Context, anchor: Rect, tokens: &ThemeTokens) -> bool {
        if !self.is_open() {
            return false;
        }
        let mut clicked = false;
        let area = Area::new(Id::unique("composer-menu"))
            .order(Order::Foreground)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(anchor.left_top() - Vec2::new(0.0, 6.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(color(tokens.card))
                    .stroke(Stroke::new(1.0, color(tokens.border)))
                    .corner_radius(10)
                    .inner_margin(4)
                    .show(ui, |ui| {
                        ui.set_width(anchor.width() - 10.0);
                        if self.items.is_empty() {
                            let message = &self.empty_text;
                            ui.add_space(4.0);
                            ui.label(RichText::new(message).color(color(tokens.muted)));
                            ui.add_space(4.0);
                        } else {
                            clicked = self.rows(ui, tokens);
                        }
                    });
            });
        // The area stands on its bottom edge, by the height of the frame before.
        let height = area.response.rect.height();
        if (height - self.height).abs() > 0.5 {
            self.height = height;
            ctx.request_repaint();
        }
        clicked
    }

    fn rows(&mut self, ui: &mut egui::Ui, tokens: &ThemeTokens) -> bool {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = ScrollArea::vertical()
            .max_height(ROW_HEIGHT * MAX_ROWS)
            .auto_shrink([false, true]);
        if std::mem::take(&mut self.scroll_to_highlighted) {
            // Keeps a row above and below in sight.
            let top = (self.highlighted as f32 - MAX_ROWS / 2.0).max(0.0) * ROW_HEIGHT;
            area = area.vertical_scroll_offset(top);
        }
        let mut clicked = None;
        area.show_rows(ui, ROW_HEIGHT, self.items.len(), |ui, visible| {
            for index in visible {
                let item = &self.items[index];
                let size = Vec2::new(ui.available_width(), ROW_HEIGHT);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let response = ui.interact(
                    rect,
                    Id::unique(("composer-menu-row", index)),
                    Sense::click(),
                );
                if index == self.highlighted || response.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6, color(tokens.accent).gamma_multiply(0.14));
                }
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::ListBoxOption,
                        true,
                        index == self.highlighted,
                        &item.label,
                    )
                });
                let mut content = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.shrink2(Vec2::new(8.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                content.spacing_mut().item_spacing.x = 8.0;
                content.add(egui::Label::new(&item.label).selectable(false).truncate());
                let small = |text: &str| {
                    let text = RichText::new(text).small().color(color(tokens.muted));
                    egui::Label::new(text).selectable(false).truncate()
                };
                content.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |content| {
                        if let Some(badge) = &item.badge {
                            content.add(small(badge));
                        }
                        let description = small(&item.description);
                        let rest = egui::Layout::left_to_right(egui::Align::Center);
                        content.with_layout(rest, |content| content.add(description));
                    },
                );
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        });
        if let Some(index) = clicked {
            self.highlighted = index;
        }
        clicked.is_some()
    }
}

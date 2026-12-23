//! What the message box looks like.

use std::sync::Arc;

use eframe::egui::{
    Align, Align2, Color32, CursorIcon, EventFilter, FontId, Frame, Id, Label, Layout, Margin,
    Pos2, Rect, Response, RichText, Role, ScrollArea, Sense, Shape, Stroke, TextEdit,
    TextureOptions, Ui, Vec2, WidgetInfo,
};
use ortres_client::composer_dispatch::ComposerDispatchMode;

use super::attachments::format_attachment_size;
use super::backend::{Backend, DraftKey};
use super::{Composer, editor_id};
use crate::views::{ViewContext, color};

/// `max-h-52`
const EDITOR_MAX_HEIGHT: f32 = 208.0;
pub(super) const BUTTON: f32 = 28.0;
const TILE: f32 = 48.0;
const PLACEHOLDER: &str = "Ask anything. @ files, $ skills, / commands";

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Send,
    Stop,
}

/// A round button drawn from lines, so it needs no icon font.
pub(super) fn round_button(
    ui: &mut Ui,
    id: &str,
    icon: Icon,
    fill: Color32,
    on: bool,
    label: &str,
) -> Response {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::hover());
    let sense = if on { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, Id::unique(id), sense);
    let fill = match (on, response.hovered()) {
        (false, _) => fill.gamma_multiply(0.35),
        (true, true) => fill.gamma_multiply(0.85),
        (true, false) => fill,
    };
    let center = rect.center();
    let painter = ui.painter();
    painter.circle_filled(center, BUTTON / 2.0, fill);
    match icon {
        Icon::Send => {
            let stroke = Stroke::new(1.8, Color32::WHITE);
            let top = center - Vec2::new(0.0, 5.0);
            painter.line_segment([top, center + Vec2::new(0.0, 5.0)], stroke);
            painter.add(Shape::line(
                vec![top + Vec2::new(-4.5, 4.5), top, top + Vec2::new(4.5, 4.5)],
                stroke,
            ));
        }
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(center, Vec2::splat(9.0)),
                2,
                Color32::WHITE,
            );
        }
    }
    if response.has_focus() {
        painter.circle_stroke(center, BUTTON / 2.0 + 2.0, ui.visuals().selection.stroke);
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, on, label));
    response.on_hover_text(label)
}

fn remove_button(ui: &Ui, id: Id, center: Pos2, label: &str) -> bool {
    let rect = Rect::from_center_size(center, Vec2::splat(16.0));
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    let fill = if response.hovered() { 230 } else { 170 };
    painter.circle_filled(center, 8.0, Color32::from_black_alpha(fill));
    for turn in [Vec2::new(3.0, 3.0), Vec2::new(3.0, -3.0)] {
        painter.line_segment(
            [center - turn, center + turn],
            Stroke::new(1.4, Color32::WHITE),
        );
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    response.on_hover_text(label).clicked()
}

impl Composer {
    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        backend: Option<&dyn Backend>,
    ) {
        self.draw_queue(ui, cx, backend);
        self.draw_requests(ui, cx, backend);
        // Either may have put another draft in the box.
        let key = &self.active_key();
        self.draw_notice(ui, cx, key);
        self.draw_fresh_session(ui, cx, key);
        let dropping = ui.input(|input| !input.raw.hovered_files.is_empty());
        let border = if dropping {
            color(cx.tokens.accent)
        } else {
            color(cx.tokens.border)
        };
        let shown = Frame::new()
            .fill(color(cx.tokens.card))
            .stroke(Stroke::new(1.0, border))
            .corner_radius(14)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.draw_attachments(ui, cx, key);
                self.draw_editor(ui, cx, key);
                self.draw_actions(ui, cx, key, backend);
            });
        let rect = shown.response.rect;
        if dropping {
            let painter = ui.painter();
            painter.rect_filled(rect, 14, color(cx.tokens.card).gamma_multiply(0.92));
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                cx.i18n.t("Drop files to attach"),
                FontId::proportional(14.0),
                color(cx.tokens.foreground),
            );
        }
        if self.menu.show(ui.ctx(), rect, cx.tokens) {
            self.accept(ui.ctx(), key, backend);
            self.focus_box = true;
        }
        // Last, because the text field drops the focus on a click outside it.
        if std::mem::take(&mut self.focus_box) {
            let id = editor_id(&self.active_key());
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        // The panel takes this height only in the next frame.
        let height = ui.min_rect().height();
        if (height - self.height).abs() > 0.5 {
            self.height = height;
            ui.ctx().request_repaint();
        }
    }

    fn draw_notice(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, key: &DraftKey) {
        let Some(notice) = self.drafts.get(key).and_then(|draft| draft.notice.as_ref()) else {
            return;
        };
        let text_color = if notice.is_error {
            ui.visuals().error_fg_color
        } else {
            color(cx.tokens.muted)
        };
        let text = RichText::new(notice.text(cx.i18n)).color(text_color);
        let width = ui.available_width() - 28.0;
        let mut dismissed = false;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                ui.add(Label::new(text).wrap());
            });
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            let label = cx.i18n.t("Dismiss");
            dismissed = remove_button(ui, Id::unique("composer-dismiss"), rect.center(), &label);
        });
        if dismissed && let Some(draft) = self.drafts.get_mut(key) {
            draft.notice = None;
        }
    }

    fn draw_fresh_session(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, key: &DraftKey) {
        if !self
            .drafts
            .get(key)
            .is_some_and(|draft| draft.fresh_session)
        {
            return;
        }
        let width = ui.available_width() - 28.0;
        let mut dismissed = false;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                let title = cx.i18n.t("Your next message starts a fresh session");
                ui.add(Label::new(title).wrap());
                let detail = "The agent won't see earlier messages in this thread.";
                let detail = RichText::new(cx.i18n.t(detail)).small();
                ui.add(Label::new(detail.color(color(cx.tokens.muted))).wrap());
            });
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            let label = cx.i18n.t("Keep the current session");
            let id = Id::unique("composer-keep-session");
            dismissed = remove_button(ui, id, rect.center(), &label);
        });
        if dismissed {
            self.set_fresh_session(key, false);
            self.focus_box = true;
        }
    }

    fn draw_attachments(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, key: &DraftKey) {
        let Some(draft) = self.drafts.get(key) else {
            return;
        };
        let textures = &mut self.textures;
        textures.retain(|id, _| draft.attachments.iter().any(|held| held.id == *id));
        if draft.attachments.is_empty() && draft.preparing.is_empty() {
            return;
        }
        let mut removed = None;
        ScrollArea::vertical()
            .id_salt("composer-attachments")
            .max_height(TILE * 2.0 + 20.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for held in &draft.attachments {
                        let detail = format_attachment_size(held.size());
                        let picture = held.thumbnail.as_ref().map(|image| {
                            let texture = textures.entry(held.id).or_insert_with(|| {
                                let image = Arc::clone(image);
                                ui.ctx()
                                    .load_texture(&held.name, image, TextureOptions::LINEAR)
                            });
                            (texture.id(), texture.resolution_vec2())
                        });
                        if draw_tile(ui, cx, held.id, &held.name, &detail, picture) {
                            removed = Some(held.id);
                        }
                    }
                    let detail = cx.i18n.t("Preparing");
                    for (id, name) in &draft.preparing {
                        if draw_tile(ui, cx, *id, name, &detail, None) {
                            removed = Some(*id);
                        }
                    }
                });
            });
        ui.add_space(6.0);
        if let Some(removed) = removed
            && let Some(draft) = self.drafts.get_mut(key)
        {
            draft.attachments.retain(|held| held.id != removed);
            draft.preparing.retain(|(id, _)| *id != removed);
            draft.held_send = None;
        }
    }

    fn draw_editor(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, key: &DraftKey) {
        let id = editor_id(key);
        let menu_open = self.menu.is_open();
        let in_list = self
            .list_edit(ui.ctx(), key, super::list_indent_for_tab)
            .is_some();
        let enabled = !self.box_is_disabled();
        let placeholder = self.request_placeholder().unwrap_or(PLACEHOLDER);
        let draft = self.drafts.entry(key.clone()).or_default();
        let hint = RichText::new(cx.i18n.t(placeholder)).color(color(cx.tokens.muted));
        // A blinking caret would repaint an idle window twice a second.
        ui.visuals_mut().text_cursor.blink = false;
        let output = ScrollArea::vertical()
            .id_salt(id)
            .max_height(EDITOR_MAX_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let edit = TextEdit::multiline(&mut draft.text)
                    .id(id)
                    .interactive(enabled)
                    .hint_text(hint)
                    .frame(Frame::NONE)
                    .margin(Margin::ZERO)
                    .desired_width(f32::INFINITY)
                    .desired_rows(2)
                    .return_key(None)
                    .event_filter(EventFilter {
                        tab: menu_open || in_list,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: menu_open,
                    });
                edit.show(ui)
            })
            .inner;
        self.galley = Some(output.galley);
        if output.response.response.changed() {
            self.edited(key);
        }
    }

    fn draw_actions(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) {
        if self.draw_question_actions(ui, cx, backend) {
            return;
        }
        let info = self.info();
        let draft = self.drafts.get(key);
        let blank = draft.is_none_or(super::draft::Draft::is_blank);
        let sending =
            draft.is_some_and(|draft| draft.sending.is_some()) || self.is_redirecting(key);
        let held = draft.is_some_and(|draft| draft.held_send.is_some());
        let stopping = self.stopping.as_ref();
        let stopping = stopping.is_some_and(|stopping| stopping.key == self.thread_key());
        let editing = self.editing().map(super::queue::Editing::is_saving);
        let modifiers = ui.input(|input| input.modifiers);
        let size = Vec2::new(ui.available_width(), BUTTON);
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            let status = |ui: &mut Ui, text: String| {
                let text = RichText::new(text).small().color(color(cx.tokens.muted));
                ui.add(Label::new(text).selectable(false));
            };
            if blank && editing.is_none() && info.active_run.is_some() {
                let label = cx.i18n.t(if stopping {
                    "Stopping"
                } else {
                    "Stop generation"
                });
                let red = ui.visuals().error_fg_color;
                if round_button(ui, "composer-stop", Icon::Stop, red, !stopping, &label).clicked() {
                    self.stop(ui.ctx(), key, backend);
                }
                if stopping {
                    status(ui, cx.i18n.t("Stopping…"));
                } else if sending {
                    status(ui, cx.i18n.t("Submitting message"));
                }
                return;
            }
            let label = if let Some(saving) = editing {
                if saving || held {
                    "Saving"
                } else {
                    "Update queued message"
                }
            } else if sending || held {
                "Submitting message"
            } else if !info.running {
                "Submit message"
            } else {
                match self.dispatch_mode(modifiers.command) {
                    ComposerDispatchMode::Queue => "Queue message",
                    _ => "Steer message",
                }
            };
            let label = cx.i18n.t(label);
            let accent = color(cx.tokens.accent);
            let button = round_button(ui, "composer-send", Icon::Send, accent, !blank, &label);
            if button.clicked() {
                self.submit(ui.ctx(), key, modifiers.command, backend);
                self.focus_box = true;
            }
            if sending || held || editing.is_some() || (info.running && !blank) {
                status(ui, label);
            }
        });
    }
}

/// Returns whether its remove button was used.
fn draw_tile(
    ui: &mut Ui,
    cx: &ViewContext<'_>,
    id: u64,
    name: &str,
    detail: &str,
    picture: Option<(eframe::egui::TextureId, Vec2)>,
) -> bool {
    let width = if picture.is_some() { TILE } else { 190.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, TILE), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        8,
        color(cx.tokens.background),
        Stroke::new(1.0, color(cx.tokens.border)),
        eframe::egui::StrokeKind::Inside,
    );
    if let Some((texture, size)) = picture {
        // Fills the square and crops the longer side.
        let crop = Vec2::splat(size.min_elem()) / size;
        let uv = Rect::from_center_size(Pos2::new(0.5, 0.5), crop);
        let image = eframe::egui::Image::new((texture, size))
            .uv(uv)
            .corner_radius(8);
        image.paint_at(ui, rect.shrink(1.0));
        response.on_hover_text(name);
    } else {
        let mut content = ui.new_child(
            eframe::egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    rect.min + Vec2::new(10.0, 6.0),
                    rect.max - Vec2::new(24.0, 6.0),
                ))
                .layout(Layout::top_down(Align::Min)),
        );
        content.spacing_mut().item_spacing.y = 1.0;
        content.add(Label::new(name).selectable(false).truncate());
        let detail = RichText::new(detail).small().color(color(cx.tokens.muted));
        content.add(Label::new(detail).selectable(false).truncate());
        response.on_hover_text(name);
    }
    let label = cx.i18n.t("Remove {name}").replace("{name}", name);
    let center = rect.right_top() + Vec2::new(-10.0, 10.0);
    remove_button(ui, Id::unique(("composer-remove", id)), center, &label)
}

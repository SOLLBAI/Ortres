//! What the waiting messages above the box look like.

use eframe::egui::{Align, Button, Id, Label, Layout, RichText, Sense, Stroke, Ui, Vec2};
use ortres_client::thread_commands::QueuedAction;
use ortres_client::thread_workflows::{QueuedRun, ThreadQueue};
use ortres_shared::composer_trigger::is_slash_command;
use serde_json::Value;

use super::Composer;
use super::backend::Backend;
use super::queue::{EDIT_QUEUED, SEND_QUEUED};
use crate::shortcuts::{WhenContext, shortcut_label};
use crate::views::{ViewContext, color};

/// More than this many collapse to `COLLAPSED`.
const COLLAPSE_OVER: usize = 3;
const COLLAPSED: usize = 2;
const MAX_HEIGHT: f32 = 220.0;
/// Lines of a message before it is cut.
const LINES: usize = 3;

enum Asked {
    Send,
    Edit,
    Remove,
    CancelEdit,
}

/// Goal commands steer into the running turn; other commands need one of their own.
fn needs_own_turn(run: &QueuedRun) -> bool {
    // The server decides on the agent's text, not on what a guest wrote.
    let message = run.message.as_ref();
    let text = message
        .and_then(|message| message.str("text"))
        .unwrap_or_default();
    let is_goal = text
        .strip_prefix("/goal")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
    is_slash_command(text) && !is_goal && run.attachments().is_empty()
}

fn send_tooltip(
    queue: &ThreadQueue,
    run: &QueuedRun,
    shortcut: Option<&str>,
    cx: &ViewContext<'_>,
) -> String {
    let own_turn = needs_own_turn(run);
    let Some(shortcut) = shortcut else {
        return cx.i18n.t(if queue.can_send_now {
            "Start a turn with this message"
        } else if queue.promote_skips_compaction {
            "Skip compaction and send this message"
        } else if own_turn {
            "Move this command to the front of the queue"
        } else {
            "Send into the current turn"
        });
    };
    let message = if queue.can_send_now {
        "Start a turn with this message ({shortcut})"
    } else if queue.promote_skips_compaction {
        "Skip compaction and send this message ({shortcut})"
    } else if own_turn {
        "Move this command to the front of the queue ({shortcut})"
    } else {
        "Send into the current turn ({shortcut})"
    };
    cx.i18n.with(message, &[("shortcut", shortcut)])
}

impl Composer {
    pub(super) fn draw_queue(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        backend: Option<&dyn Backend>,
    ) {
        let info = self.info();
        let queue = &info.queue;
        self.queue_view.follow(&info);
        if queue.runs.is_empty() {
            self.queue_view.show_all = false;
            return;
        }
        let context = WhenContext {
            editable_focus: true,
            composer_focus: true,
            right_panel_open: false,
        };
        let shortcut = |command| shortcut_label(self.shortcuts.bindings(), command, &context);
        let (send_shortcut, edit_shortcut) = (shortcut(SEND_QUEUED), shortcut(EDIT_QUEUED));
        let total = queue.runs.len();
        let collapsible = total > COLLAPSE_OVER;
        let shown = if collapsible && !self.queue_view.show_all {
            COLLAPSED
        } else {
            total
        };
        let mut asked = None;
        let count = cx.i18n.plural(
            "{count, plural, one {{count} queued message} other {{count} queued messages}}",
            total as u64,
        );
        let muted = |text: String| RichText::new(text).small().color(color(cx.tokens.muted));
        ui.add(Label::new(muted(count)).selectable(false));
        eframe::egui::ScrollArea::vertical()
            .id_salt("composer-queue")
            .max_height(MAX_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (index, run) in queue.runs.iter().take(shown).enumerate() {
                    let send = send_shortcut.as_deref().filter(|_| index == 0);
                    let edit = edit_shortcut.as_deref().filter(|_| index + 1 == total);
                    if let Some(action) = self.draw_queued(ui, cx, run, index, (send, edit)) {
                        asked = Some((run.run_id.clone(), action));
                    }
                }
            });
        if collapsible {
            let label = if self.queue_view.show_all {
                cx.i18n.t("Show fewer")
            } else {
                cx.i18n.plural(
                    "{count, plural, one {Show all {count} queued} other {Show all {count} queued}}",
                    total as u64,
                )
            };
            ui.push_id("composer-queue-toggle", |ui| {
                if ui.add(Button::new(muted(label)).frame(false)).clicked() {
                    self.queue_view.show_all = !self.queue_view.show_all;
                    self.focus_box = true;
                }
            });
        }
        ui.add_space(6.0);
        let ctx = ui.ctx().clone();
        self.focus_box |= asked.is_some();
        match asked {
            Some((run, Asked::Send)) => self.send_queued(&ctx, &run, backend),
            Some((run, Asked::Edit)) => self.edit_queued(&ctx, &run),
            Some((run, Asked::Remove)) => {
                self.act_on_queued(&ctx, &run, QueuedAction::Cancel, backend);
            }
            Some((_, Asked::CancelEdit)) => self.cancel_edit(),
            None => {}
        }
    }

    fn draw_queued(
        &self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        run: &QueuedRun,
        index: usize,
        (send_shortcut, edit_shortcut): (Option<&str>, Option<&str>),
    ) -> Option<Asked> {
        let info = self.info();
        let editing = self.editing();
        let this_edited = editing.filter(|editing| editing.run_id == run.run_id);
        let text = self.queue_view.texts.get(index).map_or("", String::as_str);
        let border = if this_edited.is_some() {
            cx.tokens.accent
        } else {
            cx.tokens.border
        };
        let mut asked = None;
        let button = |ui: &mut Ui, name: &str, on: bool, label: String, tip: String| {
            let text = RichText::new(label).small();
            let button = ui.push_id((name, index), |ui| ui.add_enabled(on, Button::new(text)));
            let response = button.inner;
            // A stable id for keyboard focus and tests, wherever the row moves.
            ui.interact(
                response.rect,
                Id::unique((name.to_owned(), index)),
                Sense::hover(),
            );
            response
                .on_hover_text(&tip)
                .on_disabled_hover_text(tip)
                .clicked()
        };
        let row = eframe::egui::Frame::new()
            .stroke(Stroke::new(1.0, color(border)))
            .corner_radius(10)
            .inner_margin(eframe::egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let shown = if text.is_empty() && run.attachments().is_empty() {
                    cx.i18n.t("Queued message")
                } else {
                    text.lines().take(LINES).collect::<Vec<_>>().join("\n")
                };
                if !shown.is_empty() {
                    let shown = RichText::new(shown).color(color(cx.tokens.foreground));
                    let label = ui.add(Label::new(shown).selectable(false).truncate());
                    if text.lines().count() > LINES {
                        label.on_hover_text(text);
                    }
                }
                let names: Vec<&str> = run
                    .attachments()
                    .iter()
                    .filter_map(|held| held.get("name").and_then(Value::as_str))
                    .collect();
                if !names.is_empty() {
                    let names = RichText::new(names.join(", ")).small();
                    let names = names.color(color(cx.tokens.muted));
                    ui.add(Label::new(names).selectable(false).truncate());
                }
                let size = Vec2::new(ui.available_width(), 20.0);
                ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                    let idle = self.busy_run.is_none();
                    if let Some(editing) = this_edited {
                        let status = if editing.is_saving() {
                            "Saving"
                        } else {
                            let label = cx.i18n.t("Cancel");
                            let tip = cx.i18n.t("Cancel editing queued message");
                            if button(ui, "queued-cancel", true, label, tip) {
                                asked = Some(Asked::CancelEdit);
                            }
                            "Editing in the composer"
                        };
                        let status = RichText::new(cx.i18n.t(status)).small();
                        ui.label(status.color(color(cx.tokens.muted)));
                        return;
                    }
                    let tip = cx.i18n.t("Remove from queue");
                    if button(ui, "queued-remove", idle, cx.i18n.t("Remove"), tip) {
                        asked = Some(Asked::Remove);
                    }
                    let tip = if info.question_pending {
                        cx.i18n.t("Answer the question to edit queued messages")
                    } else if let Some(shortcut) = edit_shortcut {
                        let vars = [("shortcut", shortcut)];
                        cx.i18n.with("Edit in the composer ({shortcut})", &vars)
                    } else {
                        cx.i18n.t("Edit in the composer")
                    };
                    let can_edit =
                        self.can_edit_queued() && !run.is_from_guest() && run.message.is_some();
                    if button(ui, "queued-edit", can_edit, cx.i18n.t("Edit"), tip) {
                        asked = Some(Asked::Edit);
                    }
                    if info.queue.can_send(run) {
                        let tip = send_tooltip(&info.queue, run, send_shortcut, cx);
                        if button(ui, "queued-send", idle, cx.i18n.t("Send now"), tip) {
                            asked = Some(Asked::Send);
                        }
                    }
                });
            });
        let (position, total) = (index + 1, info.queue.runs.len());
        row.response.widget_info(|| {
            let vars = [
                ("position", &*position.to_string()),
                ("total", &*total.to_string()),
            ];
            let label = cx
                .i18n
                .with("Queued message {position} of {total}, not sent", &vars);
            eframe::egui::WidgetInfo::labeled(eframe::egui::Role::GenericContainer, true, label)
        });
        asked
    }
}

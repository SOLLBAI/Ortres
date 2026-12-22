//! A thread row's menu (`threadActionMenu.logic.ts`) and the confirmations before archive and
//! delete.

use eframe::egui::{Button, Id, Modal, RichText, Ui};
use jiff::tz::TimeZone;

use super::list::ThreadRow;
use super::model::Section;
use super::rows::{Tone, status_color};
use super::{Asked, Command, Op, Sidebar, Source, ViewContext, pin_command, snooze};
use crate::views::settings::{CONFIRM_THREAD_ARCHIVE, CONFIRM_THREAD_DELETE, TIMESTAMP_FORMAT};

/// An action waiting for the user to confirm it.
pub(super) struct Confirm {
    command: Command,
    title: String,
}

impl Sidebar {
    pub(super) fn row_menu(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        source: &Source,
        row: &ThreadRow,
        asked: &mut Asked,
    ) {
        let command = |op| Command {
            op,
            thread_id: row.id.clone(),
        };
        // Pinning, settling and snoozing wait until the server has said what it supports.
        if source.config.is_some() {
            let toggle = if row.pinned {
                "Unpin thread"
            } else {
                "Pin thread"
            };
            if ui.button(cx.i18n.t(toggle)).clicked() {
                asked.command = Some(pin_command(source, row));
                ui.close();
            }
            let (label, op) = if row.section == Section::Settled {
                ("Un-settle thread", Op::Unsettle)
            } else {
                ("Settle thread", Op::Settle)
            };
            if ui.button(cx.i18n.t(label)).clicked() {
                asked.command = Some(command(op));
                ui.close();
            }
            if row.section == Section::Snoozed {
                if ui.button(cx.i18n.t("Wake thread")).clicked() {
                    asked.command = Some(command(Op::Unsnooze));
                    ui.close();
                }
            } else {
                self.snooze_menu(ui, cx, source, row, asked);
            }
            ui.separator();
        }
        if ui.button(cx.i18n.t("Rename thread")).clicked() {
            self.start_rename(row);
            ui.close();
        }
        if row.has_completed_run && row.can_archive && ui.button(cx.i18n.t("Mark unread")).clicked()
        {
            asked.command = Some(command(Op::MarkUnread));
            ui.close();
        }
        ui.separator();
        let archive = Button::new(cx.i18n.t("Archive thread"));
        if ui.add_enabled(row.can_archive, archive).clicked() {
            let ask = cx.preferences.flag(CONFIRM_THREAD_ARCHIVE);
            self.confirmed(ask, row, command(Op::Archive), asked);
            ui.ctx().request_repaint();
            ui.close();
        }
        let delete = cx.i18n.in_context("verb, delete the thread", "Delete");
        let delete = RichText::new(delete).color(status_color(ui, Tone::Error));
        if ui.button(delete).clicked() {
            let ask = cx.preferences.flag(CONFIRM_THREAD_DELETE);
            self.confirmed(ask, row, command(Op::Delete), asked);
            ui.ctx().request_repaint();
            ui.close();
        }
    }

    fn snooze_menu(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        source: &Source,
        row: &ThreadRow,
        asked: &mut Asked,
    ) {
        let label = cx.i18n.in_context("verb, snooze the thread", "Snooze");
        ui.add_enabled_ui(row.can_snooze, |ui| {
            ui.menu_button(label, |ui| {
                let twelve_hour = match cx.preferences.choice(TIMESTAMP_FORMAT) {
                    "12-hour" => true,
                    "24-hour" => false,
                    _ => cx.i18n.locale() == "en",
                };
                let presets = snooze::presets(
                    cx.i18n,
                    source.config.as_deref(),
                    source.now_ms,
                    &TimeZone::system(),
                    twelve_hour,
                );
                for preset in presets {
                    let button = Button::new(preset.label).shortcut_text(preset.when);
                    if ui.add(button).clicked()
                        && let Some(until) = snooze::iso(preset.until_ms)
                    {
                        asked.command = Some(Command {
                            op: Op::Snooze { until },
                            thread_id: row.id.clone(),
                        });
                        ui.close();
                    }
                }
            });
        });
    }

    fn confirmed(&mut self, ask: bool, row: &ThreadRow, command: Command, asked: &mut Asked) {
        if ask {
            self.confirm = Some(Confirm {
                command,
                title: row.title.clone(),
            });
        } else {
            asked.command = Some(command);
        }
    }

    /// The open confirmation; the command once the user says yes.
    pub(super) fn confirm_dialog(&mut self, ui: &Ui, cx: &ViewContext<'_>) -> Option<Command> {
        let confirm = self.confirm.as_ref()?;
        let title = [("title", confirm.title.as_str())];
        let delete = confirm.command.op == Op::Delete;
        let mut answer = None;
        let response = Modal::new(Id::unique("sidebar-confirm")).show(ui.ctx(), |ui| {
            ui.set_max_width((ui.ctx().content_rect().width() - 48.0).min(420.0));
            if delete {
                ui.heading(cx.i18n.with("Delete thread \"{title}\"?", &title));
                ui.label(cx.i18n.t(
                    "This permanently clears conversation history, removes its harness session \
                     state, and deletes its worktree when worktree cleanup allows.",
                ));
            } else {
                ui.heading(cx.i18n.with("Archive thread \"{title}\"?", &title));
            }
            ui.horizontal(|ui| {
                if ui.button(cx.i18n.t("Cancel")).clicked() {
                    answer = Some(false);
                }
                if ui.button(cx.i18n.t("Confirm")).clicked() {
                    answer = Some(true);
                }
            });
        });
        if response.should_close() {
            answer = answer.or(Some(false));
        }
        let confirmed = answer?;
        let confirm = self.confirm.take()?;
        confirmed.then_some(confirm.command)
    }
}

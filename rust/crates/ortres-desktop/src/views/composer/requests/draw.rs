//! Draws the cards above the box and the buttons of a question.

use eframe::egui::{Button, Id, RichText, ScrollArea, Sense, Ui};
use ortres_client::pending_user_input::is_pending_user_input_option_selected;

use crate::views::composer::Composer;
use crate::views::composer::backend::{Backend, Response};
use crate::views::composer::draw::{BUTTON, Icon, round_button};
use crate::views::requests::{approvals, questions};
use crate::views::{ViewContext, color};

const APPROVALS_HEIGHT: f32 = 260.0;
/// `max-h-80`
const CHILD_APPROVALS_HEIGHT: f32 = 320.0;

impl Composer {
    fn draw_child_requests(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        backend: Option<&dyn Backend>,
    ) {
        let Some(opened) = &self.opened else { return };
        if (opened.children.list.iter()).all(|child| child.approvals.is_empty()) {
            return;
        }
        let mut decided = None;
        ScrollArea::vertical()
            .id_salt("child-approvals")
            .max_height(CHILD_APPROVALS_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for child in &opened.children.list {
                    let thread = (opened.key.0.clone(), child.id.clone());
                    for approval in &child.approvals {
                        let deciding = self.is_deciding(&thread, &approval.request_id);
                        let from = Some(child.title.as_str());
                        if let Some(decision) = approvals::show(ui, cx, approval, deciding, from) {
                            decided = Some((thread.clone(), approval.request_id.clone(), decision));
                        }
                        if let Some((request_id, notice)) = &child.error
                            && *request_id == approval.request_id
                        {
                            let text = RichText::new(notice.text(cx.i18n)).small();
                            ui.label(text.color(ui.visuals().error_fg_color));
                        }
                    }
                }
            });
        ui.add_space(6.0);
        if let Some((thread, request_id, decision)) = decided {
            self.decide(ui.ctx(), thread, &request_id, decision, backend);
        }
    }

    pub(in crate::views::composer) fn draw_requests(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        backend: Option<&dyn Backend>,
    ) {
        let info = self.info();
        let ctx = ui.ctx().clone();
        let mut decided = None;
        self.draw_child_requests(ui, cx, backend);
        if self.shown_approvals(&info).next().is_some() {
            let thread = self.thread_key();
            ScrollArea::vertical()
                .id_salt("approvals")
                .max_height(APPROVALS_HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for approval in self.shown_approvals(&info) {
                        let deciding = self.is_deciding(&thread, &approval.request_id);
                        if let Some(decision) = approvals::show(ui, cx, approval, deciding, None) {
                            decided = Some((approval.request_id.clone(), decision));
                        }
                    }
                });
            ui.add_space(6.0);
        }
        if let Some((request_id, decision)) = decided {
            self.decide(&ctx, self.thread_key(), &request_id, decision, backend);
        }
        let Some(open) = self.open_question() else {
            return;
        };
        let question = &open.question().question;
        let draft = self.answer_drafts(&open).remove(&question.id);
        let is_selected = |option: &ortres_client::pending_user_input::PendingUserInputOption| {
            let value = option.value.as_deref().unwrap_or(&option.label);
            is_pending_user_input_option_selected(question, draft.as_ref(), value)
        };
        let asked = self.asked(&self.thread_key(), &open.request().request_id);
        let folded = asked.is_some_and(|asked| asked.folded == Some(open.index));
        let shown = questions::Shown {
            request: open.request(),
            question: open.question(),
            index: open.index,
            selected: question.options.iter().map(is_selected).collect(),
            enabled: open.takes_answers(),
            folded,
            responding: open.responding,
        };
        let asked = questions::show(ui, cx, &shown);
        ui.add_space(6.0);
        match asked {
            Some(questions::Asked::Pick(option)) => self.pick_option(&ctx, &open, option),
            Some(questions::Asked::Dismiss) => {
                self.respond_to_question(&ctx, &open, Response::Dismiss, backend);
            }
            Some(questions::Asked::Fold) => {
                let index = open.index;
                if let Some(asked) = self.open_asked(&open) {
                    asked.folded = (!folded).then_some(index);
                }
                ctx.request_repaint();
            }
            None => {}
        }
    }

    /// The buttons of an open question; returns whether they take the place of Send.
    pub(in crate::views::composer) fn draw_question_actions(
        &mut self,
        ui: &mut Ui,
        cx: &ViewContext<'_>,
        backend: Option<&dyn Backend>,
    ) -> bool {
        let Some(open) = self.open_question() else {
            return false;
        };
        let progress = self.progress(&open);
        let stopping = self.stopping.as_ref();
        let stopping = stopping.is_some_and(|stopping| stopping.key == self.thread_key());
        let label = if open.responding {
            "Submitting..."
        } else if !progress.is_last {
            "Next question"
        } else if progress.index > 0 {
            "Submit answers"
        } else {
            "Submit answer"
        };
        let button = |ui: &mut Ui, name: &str, enabled: bool, text: RichText, fill| {
            let mut button = Button::new(text);
            if let Some(fill) = fill {
                button = button.fill(fill);
            }
            let response = ui.add_enabled(enabled, button);
            ui.interact(response.rect, Id::unique(name.to_owned()), Sense::hover());
            response.clicked()
        };
        let (mut stop, mut next, mut previous) = (false, false, false);
        let size = eframe::egui::Vec2::new(ui.available_width(), BUTTON);
        let layout = eframe::egui::Layout::right_to_left(eframe::egui::Align::Center);
        ui.allocate_ui_with_layout(size, layout, |ui| {
            if open.info.active_run.is_some() {
                let label = cx.i18n.t(if stopping {
                    "Stopping"
                } else {
                    "Stop generation"
                });
                let red = ui.visuals().error_fg_color;
                stop =
                    round_button(ui, "composer-stop", Icon::Stop, red, !stopping, &label).clicked();
            }
            let enabled = open.takes_answers() && progress.can_submit();
            let text = RichText::new(cx.i18n.t(label)).color(eframe::egui::Color32::WHITE);
            let accent = Some(color(cx.tokens.accent));
            next = button(ui, "question-next", enabled, text, accent);
            if progress.index > 0 {
                let context = "button that goes to the previous question";
                let text = cx.i18n.in_context(context, "Previous");
                let enabled = !open.responding;
                previous = button(ui, "question-previous", enabled, RichText::new(text), None);
            }
        });
        if stop {
            self.stop(ui.ctx(), &self.active_key(), backend);
        } else if next {
            self.advance_question(ui.ctx(), backend);
        } else if previous {
            self.requests.advance_at = None;
            if let Some(asked) = self.open_asked(&open) {
                asked.index = asked.index.saturating_sub(1);
            }
            ui.ctx().request_repaint();
        }
        true
    }
}

//! A question of the agent with its options, from `ComposerPendingUserInputPanel.tsx` in the web
//! app.

use eframe::egui::{
    Align, Button, Frame, Id, Label, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui, Vec2,
};
use ortres_client::thread_requests::{PendingUserInput, ThreadQuestion};

use super::small_button;
use crate::views::{ViewContext, color};

const HEIGHT: f32 = 260.0;
/// Options with a number key.
pub const NUMBERED: usize = 9;

/// The question on screen.
pub struct Shown<'a> {
    pub request: &'a PendingUserInput,
    pub question: &'a ThreadQuestion,
    pub index: usize,
    /// Whether each option is the answer.
    pub selected: Vec<bool>,
    pub enabled: bool,
    pub folded: bool,
    /// An answer is on its way to the server.
    pub responding: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Pick(usize),
    Fold,
    Dismiss,
}

fn option(ui: &mut Ui, cx: &ViewContext<'_>, shown: &Shown<'_>, index: usize) -> bool {
    let options = &shown.question.question.options;
    let Some(option) = options.get(index) else {
        return false;
    };
    let detail = shown.question.details.get(index);
    let selected = shown.selected.get(index) == Some(&true);
    let muted = |text: &str| RichText::new(text).small().color(color(cx.tokens.muted));
    let mut picked = false;
    ui.horizontal(|ui| {
        if index < NUMBERED {
            let number = Label::new(muted(&(index + 1).to_string()));
            ui.add(number.selectable(false));
        }
        let response = ui
            .add_enabled_ui(shown.enabled, |ui| {
                if shown.question.question.multi_select == Some(true) {
                    let mut checked = selected;
                    ui.checkbox(&mut checked, &option.label)
                } else {
                    ui.radio(selected, &option.label)
                }
            })
            .inner;
        let id = Id::unique(("question-option", index));
        ui.interact(response.rect, id, Sense::hover());
        picked = response.clicked();
    });
    let said = [
        detail
            .and_then(|detail| detail.description.as_deref())
            .filter(|description| *description != option.label),
        detail.and_then(|detail| detail.preview.as_deref()),
    ];
    for said in said.into_iter().flatten() {
        ui.indent(("question-detail", index), |ui| {
            ui.add(Label::new(muted(said)).wrap());
        });
    }
    picked
}

pub fn show(ui: &mut Ui, cx: &ViewContext<'_>, shown: &Shown<'_>) -> Option<Asked> {
    let mut asked = None;
    let total = shown.request.questions.len();
    Frame::new()
        .stroke(Stroke::new(1.0, color(cx.tokens.border)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let muted = |text: &str| RichText::new(text).small().color(color(cx.tokens.muted));
            let size = Vec2::new(ui.available_width(), 20.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                if shown.request.dismissible {
                    let tip = cx.i18n.t("Dismiss question without answering");
                    let id = Id::unique("question-dismiss");
                    let label = cx.i18n.t("Dismiss");
                    let button = small_button(ui, id, !shown.responding, &label);
                    if button.on_hover_text(tip).clicked() {
                        asked = Some(Asked::Dismiss);
                    }
                }
                if total > 1 {
                    let count = format!("{}/{total}", shown.index + 1);
                    ui.add(Label::new(muted(&count)).selectable(false));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (mark, tip) = if shown.folded {
                        ("⏵", cx.i18n.t("Show the question and its options"))
                    } else {
                        ("⏷", cx.i18n.t("Hide the question and its options"))
                    };
                    let header = muted(&format!("{mark} {}", shown.question.header));
                    let header = ui.add(Button::new(header).frame(false));
                    ui.interact(header.rect, Id::unique("question-fold"), Sense::hover());
                    if header.on_hover_text(tip).clicked() {
                        asked = Some(Asked::Fold);
                    }
                    if shown.folded {
                        let text = Label::new(muted(&shown.question.text));
                        ui.add(text.selectable(false).truncate());
                    }
                });
            });
            if shown.folded {
                return;
            }
            ScrollArea::vertical()
                .id_salt("question")
                .max_height(HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let text = RichText::new(&shown.question.text);
                    ui.add(Label::new(text.color(color(cx.tokens.foreground))).wrap());
                    for index in 0..shown.question.question.options.len() {
                        if option(ui, cx, shown, index) {
                            asked = Some(Asked::Pick(index));
                        }
                    }
                });
        });
    asked
}

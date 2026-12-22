//! The messages and work of the open thread.

use eframe::egui::Ui;

use super::{Action, ViewContext};

#[derive(Default)]
pub struct Timeline {}

impl Timeline {
    pub fn show(&mut self, _ui: &mut Ui, _cx: &ViewContext<'_>) -> Option<Action> {
        None
    }
}

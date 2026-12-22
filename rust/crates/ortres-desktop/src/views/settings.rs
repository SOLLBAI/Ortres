//! The core settings.

use eframe::egui::Ui;

use super::{Action, ViewContext};

#[derive(Default)]
pub struct Settings {}

impl Settings {
    pub fn show(&mut self, _ui: &mut Ui, _cx: &ViewContext<'_>) -> Option<Action> {
        None
    }
}

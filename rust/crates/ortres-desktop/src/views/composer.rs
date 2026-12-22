//! The message box below the open thread.

use eframe::egui::Ui;

use super::{Action, ViewContext};

#[derive(Default)]
pub struct Composer {}

impl Composer {
    pub fn show(&mut self, _ui: &mut Ui, _cx: &ViewContext<'_>) -> Option<Action> {
        None
    }
}

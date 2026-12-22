//! The command palette.

use eframe::egui::Ui;

use super::{Action, ViewContext};

#[derive(Default)]
pub struct Palette {}

impl Palette {
    pub fn show(&mut self, _ui: &mut Ui, _cx: &ViewContext<'_>) -> Option<Action> {
        None
    }
}

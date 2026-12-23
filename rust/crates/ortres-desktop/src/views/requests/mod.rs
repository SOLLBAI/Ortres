//! What the agent waits for the user to decide or answer: the cards above the message box. The
//! box itself holds the typed answer, so `composer/requests.rs` sends what these cards return.

pub mod approvals;
pub mod questions;

use eframe::egui::{Button, Id, Response, RichText, Sense, Ui};

/// A small button with an id that stays the same wherever its card moves.
fn small_button(ui: &mut Ui, id: Id, enabled: bool, label: &str) -> Response {
    let text = RichText::new(label).small();
    let button = ui.push_id(id, |ui| ui.add_enabled(enabled, Button::new(text)));
    let response = button.inner;
    ui.interact(response.rect, id, Sense::hover());
    response
}

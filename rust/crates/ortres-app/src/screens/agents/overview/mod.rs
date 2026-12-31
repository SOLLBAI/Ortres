pub mod session;

use gpui_kit::*;

use super::workspace::{Conversation, Workspace};

pub const SCREEN_ID: &str = "A10";
pub const IMPLEMENTED: bool = false;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub struct Overview;

impl Overview {
    pub fn new(
        _: Entity<Workspace>,
        _: Conversation,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Self {
        Self
    }
    pub fn edit_rule(&mut self, _: &str, _: &mut Window, _: &mut Context<Self>) {}
    pub fn show_failed(&mut self, _: bool, _: &mut Context<Self>) {}
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

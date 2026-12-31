use gpui_kit::*;

use super::workspace::Workspace;

pub const SCREEN_ID: &str = "A8";
pub const IMPLEMENTED: bool = false;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub struct Closed;

pub struct MemberWindow;

impl EventEmitter<Closed> for MemberWindow {}

impl MemberWindow {
    pub fn new(_: Entity<Workspace>, _: String, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self
    }
}

impl Render for MemberWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

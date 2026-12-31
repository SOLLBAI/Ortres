use gpui_kit::*;

use super::workspace::{Conversation, Workspace};

pub const SCREEN_ID: &str = "A2";
pub const IMPLEMENTED: bool = false;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub fn part(
    _: &Entity<Workspace>,
    _: &Conversation,
    _: &mut Window,
    _: &mut App,
) -> Option<AnyView> {
    None
}

//! Screen C4 (Chat: approve commands, questions). Issue #4154.

mod children;
pub mod respond;
pub mod state;
mod strings;
#[cfg(test)]
mod tests;
mod view;

use gpui_kit::{AnyElement, AnyView, App, Context, Entity, Window};

use super::composer::state::{Composer, Part};
use super::page::ThreadContext;

pub const SCREEN_ID: &str = "C4";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// What the agent waits for the user to decide or answer, above the message box.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(Part::view(context, Composer::draw_requests, window, cx))
}

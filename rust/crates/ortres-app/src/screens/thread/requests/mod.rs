//! Screen C4 (Chat: approve commands, questions). Issue #4154.

pub mod children;
pub mod respond;
pub mod state;
mod strings;
#[cfg(test)]
mod tests;
mod view;

pub use view::ApprovalsShown;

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

/// What threads that this one started wait for, above the message box. The requests of this
/// thread are rows of the timeline.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(Part::view(context, Composer::draw_requests, window, cx))
}

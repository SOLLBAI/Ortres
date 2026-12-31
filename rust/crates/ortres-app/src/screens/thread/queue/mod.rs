//! Screen C11 (Chat: queued messages and stashed prompts). Issue #4161.

pub mod stash;
pub mod state;
mod strings;
#[cfg(test)]
mod tests;
mod view;

use gpui_kit::{AnyElement, AnyView, App, Context, Entity, Window};

use super::composer::state::{Composer, Part};
use super::page::ThreadContext;

pub const SCREEN_ID: &str = "C11";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// The messages that wait for their turn, between the timeline and the message box.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(Part::view(context, Composer::draw_queue, window, cx))
}

/// This part of the thread page (`thread/page.rs`); `None` while it has nothing to show.
pub fn part(
    _: &gpui_kit::Entity<crate::screens::thread::page::ThreadContext>,
    _: &mut gpui_kit::Window,
    _: &mut gpui_kit::App,
) -> Option<gpui_kit::AnyView> {
    None
}

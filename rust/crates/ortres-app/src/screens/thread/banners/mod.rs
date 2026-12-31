//! Screen C14 (Chat: banners). Issue #4164. What concerns the thread stands above the
//! timeline; what concerns the next message stands above the box, drawn by the composer.

pub mod state;
mod strings;
#[cfg(test)]
mod tests;
mod view;

use gpui_kit::{AnyElement, AnyView, App, Context, Entity, Window};

use super::composer::state::{Composer, Part};
use super::page::ThreadContext;

pub const SCREEN_ID: &str = "C14";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`).
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(Part::view(context, Composer::draw_banners, window, cx))
}

/// This part of the thread page (`thread/page.rs`); `None` while it has nothing to show.
pub fn part(
    _: &gpui_kit::Entity<crate::screens::thread::page::ThreadContext>,
    _: &mut gpui_kit::Window,
    _: &mut gpui_kit::App,
) -> Option<gpui_kit::AnyView> {
    None
}

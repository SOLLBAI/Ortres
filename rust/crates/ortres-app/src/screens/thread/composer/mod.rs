//! Screen C2 (Chat: the message box). Issue #4152.

pub mod banner;
mod chips;
mod fanout;
pub mod control;
pub mod draft;
pub mod history;
pub mod menu;
pub mod model;
mod new_thread;
pub mod popup;
#[cfg(any(test, feature = "shots"))]
pub mod recorded;
mod profile;
pub mod reply;
pub mod send;
pub mod state;
pub mod strings;
mod subagent;
pub mod submit;
mod suggestion;
#[cfg(test)]
mod tests;
pub mod thread_info;
mod view;

use gpui_kit::{AnyElement, AnyView, App, Context, Entity, Window};

use self::state::{Composer, Part};
use super::page::ThreadContext;

pub const SCREEN_ID: &str = "C2";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`). Any page with a [`ThreadContext`] can use it.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(Part::view(context, Composer::draw_composer, window, cx))
}

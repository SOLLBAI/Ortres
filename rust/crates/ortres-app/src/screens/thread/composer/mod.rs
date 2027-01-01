//! Screen C2 (Chat: the message box). Issue #4152.

pub mod banner;
mod chips;
pub mod control;
pub mod draft;
mod fanout;
pub mod history;
pub mod menu;
pub mod model;
mod new_thread;
pub mod popup;
pub mod profile;
#[cfg(any(test, feature = "shots"))]
pub mod recorded;
pub mod reply;
pub mod send;
pub mod side;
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
    let composer = state::for_context(context, window, cx);
    if composer.read(cx).strip.is_none() {
        let strip = super::git::strip(context, cx);
        composer.update(cx, |composer, _| composer.strip = Some(strip));
    }
    Some(Part::of(composer, Composer::draw_composer, cx))
}

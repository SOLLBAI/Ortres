//! The device tab of the right panel.

mod extras;
mod model;
#[cfg(any(test, feature = "shots"))]
pub mod recorded;
mod strings;
mod tools;
mod turn;
mod video;
mod view;

#[cfg(test)]
mod tests;

use gpui_kit::*;

pub use view::{CloseTab, DeviceView};

use crate::screens::thread::page::ThreadContext;

pub const SCREEN_ID: &str = "T3";
pub const IMPLEMENTED: bool = true;

/// The panel is a part of the thread page, so its address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

pub fn part(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> Option<AnyView> {
    let thread_id = context.read(cx).thread_id()?.to_owned();
    Some(cx.new(|cx| DeviceView::new(thread_id, cx)).into())
}

//! The browser tab of the right panel.

pub mod frame;
mod history;
pub mod keys;
pub mod model;
mod open;
#[cfg(any(test, feature = "shots"))]
pub mod recorded;
mod strings;
mod view;
pub mod wire;

#[cfg(test)]
mod tests;

use gpui_kit::*;

pub use open::{open_link, open_terminal_link, show_page};
pub use view::{BrowserView, PagesChanged, open_payload};

use crate::screens::thread::page::ThreadContext;

pub const SCREEN_ID: &str = "T2";
pub const IMPLEMENTED: bool = true;

/// The panel is a part of the thread page, so its address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let thread_id = context.read(cx).thread_id()?.to_owned();
    let asked = context.downgrade();
    let view = cx.new(|cx| {
        let mut view = BrowserView::new(thread_id, window, cx);
        view.context = Some(asked);
        view
    });
    Some(view.into())
}

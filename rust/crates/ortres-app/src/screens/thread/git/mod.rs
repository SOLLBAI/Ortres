//! Placeholder for screen C6 (Chat: branch bar and Git actions).
//! F5 (#4147): until this screen is written, its folder opens the web app on the same page.

pub const SCREEN_ID: &str = "C6";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`); `None` while it has nothing to show.
pub fn part(
    _: &gpui_kit::Entity<crate::screens::thread::page::ThreadContext>,
    _: &mut gpui_kit::Window,
    _: &mut gpui_kit::App,
) -> Option<gpui_kit::AnyView> {
    None
}

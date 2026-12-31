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

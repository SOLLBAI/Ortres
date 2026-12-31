//! Placeholder for screen C7 (Chat: rows of tool calls).
//! F5 (#4147): until this screen is written, its folder opens the web app on the same page.

pub const SCREEN_ID: &str = "C7";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

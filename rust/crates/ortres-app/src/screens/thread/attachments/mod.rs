//! Placeholder for screen C9 (Chat: attachments and the image viewer).
//! F5 (#4147): until this screen is written, its folder opens the web app on the same page.

pub const SCREEN_ID: &str = "C9";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

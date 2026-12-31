//! Placeholder for screen UT2 (Connect agent).
//! It stays a page of the web app: the server opens it in the browser an agent signs in with, and
//! the answer has to send that same browser back to the agent.

pub const SCREEN_ID: &str = "UT2";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

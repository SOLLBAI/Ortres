//! Screen T6 (Interactive views of MCP servers). The app has no web view: a page the agent
//! rendered opens in the browser, an app of an MCP server cannot be shown (its page needs a
//! host that answers it), and signing a server in is done here.

pub mod cards;
pub mod read;
pub mod sign_in;
pub mod strings;

pub const SCREEN_ID: &str = "T6";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    super::page::render(shell, window, cx)
}

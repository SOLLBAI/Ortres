//! Screen T6 (Interactive views of MCP servers). The app has no web view: a page the agent
//! rendered opens in the browser, an app of an MCP server cannot be shown (its page needs a
//! host that answers it), and signing a server in is done here.
//!
//! Why the browser and not the system's web view: what each costs in memory, by the private
//! memory of the Chromium processes of a Windows computer (WebView2 is that engine) on
//! 2026-12-31. A web view inside the app starts an engine of its own: a browser process (37 MB
//! and up), a GPU process (64 MB and up), utility processes (about 10 MB each) and a renderer
//! for the page (median 97 MB over 16 pages), so one view takes well over 130 MB, more than
//! the 100 MB the whole app may use, and part of it stays until the app ends. The button adds
//! nothing to the app; the tab in the user's browser, which is mostly running already, costs
//! one renderer and frees it when closed. WKWebView and WebKitGTK were not measured.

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

//! Screen C8 (Chat: model, effort and permissions). Issue #4158.

pub mod catalog;
mod column;
pub mod options;
mod state;
mod strings;
#[cfg(test)]
mod tests;
mod view;

pub use state::Picks;

pub const SCREEN_ID: &str = "C8";
pub const IMPLEMENTED: bool = true;

/// The picker belongs to the message box, so its page is the thread's.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

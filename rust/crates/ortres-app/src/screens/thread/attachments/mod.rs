//! Screen C9 (Chat: attachments and the image viewer). Issue #4159.

pub mod intake;
mod prepare;
mod strings;
#[cfg(test)]
mod tests;
mod view;

pub use strings::ATTACH;

pub const SCREEN_ID: &str = "C9";
pub const IMPLEMENTED: bool = true;

/// The attachments belong to the message box, so their page is the thread's.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

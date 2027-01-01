//! Screen C7 (Chat: rows of tool calls): what the steps of work say, how they group, and how
//! they look. The timeline around it draws them.

pub mod activity;
pub mod detail;
pub mod draw;
pub mod groups;
pub mod icon;
pub mod labels;
pub(super) mod light;
mod live_thought;
mod pull_request_url;
mod sentences;
pub mod subagents;
mod summary;
mod summary_sentences;
mod value;

pub const SCREEN_ID: &str = "C7";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

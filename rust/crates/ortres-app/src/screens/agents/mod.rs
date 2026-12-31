//! Placeholder for screen A1 (Agents).
//! F5 (#4147): until this screen is written, its folder opens the web app on the same page.

pub const SCREEN_ID: &str = "A1";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

pub mod canvas;
pub mod chat;
pub mod edit;
pub mod member;
pub mod overview;
pub mod rules;
pub mod tasks;
pub mod team_edit;
pub mod team_settings;

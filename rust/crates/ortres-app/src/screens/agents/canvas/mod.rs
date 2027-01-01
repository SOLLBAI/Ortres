//! Screen A2 (Agents: the canvas): the workflow of a team in its tab, and in the designer over the
//! page.

pub mod board;
pub(super) mod chat_preview;
pub mod designer;
mod geometry;
mod mermaid;
mod strings;
pub mod tab;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::*;

use self::strings as s;
use super::workspace::Workspace;
use super::workspace::lock::lock_reason;
use crate::theme::Theme;

pub const SCREEN_ID: &str = "A2";
pub const IMPLEMENTED: bool = true;

/// How much one press of a zoom button changes.
const ZOOM_STEP: f32 = 1.15;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

/// Why the workflow of a team can only be looked at now.
fn view_only(workspace: &Workspace, team: &str) -> Option<String> {
    if workspace.can_edit() {
        lock_reason(workspace.doc(), team)
    } else {
        Some(s::CANNOT_EDIT.to_owned())
    }
}

fn percent(zoom: f32, width: Pixels, theme: &Theme) -> Div {
    div()
        .w(width)
        .text_center()
        .text_color(theme.colors.muted_foreground)
        .child(format!("{}%", (zoom * 100.).round()))
}

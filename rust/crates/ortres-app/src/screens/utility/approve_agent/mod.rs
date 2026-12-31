//! Screen UT3 (`/approve-agent`). The page belongs to the hosted web app: every other build of
//! the web app sends it to `/`, and so does the shell here (`Shell::navigate_to`).

use gpui_kit::*;

pub const SCREEN_ID: &str = "UT3";
pub const IMPLEMENTED: bool = true;

pub fn render(
    _: &mut crate::shell::Shell,
    _: &mut Window,
    _: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    Empty.into_any_element()
}

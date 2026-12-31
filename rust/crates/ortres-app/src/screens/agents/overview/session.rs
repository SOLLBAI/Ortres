use gpui_kit::*;

use super::super::workspace::Workspace;

pub fn member(_: &Entity<Workspace>, _: &str, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

pub fn agent(
    _: &Entity<Workspace>,
    _: &str,
    _: Option<&str>,
    _: &mut Window,
    _: &mut App,
) -> Option<AnyView> {
    None
}

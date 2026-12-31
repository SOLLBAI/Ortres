//! One row of a file tree, as the file explorer and the list of changed files draw it.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Theme;

pub const ROW_HEIGHT: f32 = 24.;
const INDENT: f32 = 12.;

pub struct TreeRow {
    pub depth: usize,
    pub name: SharedString,
    /// Whether the folder is open; `None` for a file.
    pub open: Option<bool>,
    pub selected: bool,
    /// The row that the arrow keys are on.
    pub focused: bool,
    pub color: Hsla,
}

pub fn tree_row(id: impl Into<ElementId>, row: TreeRow, theme: &Theme) -> Stateful<Div> {
    let muted = theme.colors.muted_foreground;
    let icon = match row.open {
        Some(true) => Icon::new(IconName::FolderOpen),
        Some(false) => Icon::new(IconName::Folder),
        None => Icon::new(AssetIcon::FileText),
    };
    div()
        .id(id)
        .role(Role::TreeItem)
        .aria_label(row.name.clone())
        .aria_level(row.depth + 1)
        .aria_selected(row.selected)
        .when_some(row.open, |item, open| item.aria_expanded(open))
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .w_full()
        .h(px(ROW_HEIGHT))
        .pl(px(8. + row.depth as f32 * INDENT))
        .pr_2()
        .text_xs()
        .cursor_pointer()
        .text_color(row.color)
        .border_1()
        .border_color(if row.focused {
            theme.colors.ring
        } else {
            theme.colors.transparent
        })
        .when(row.selected, |item| item.bg(theme.colors.accent))
        .hover(|item| item.bg(theme.colors.accent))
        .child(
            div()
                .flex_none()
                .w(px(12.))
                .when_some(row.open, |slot, open| {
                    slot.child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(muted),
                    )
                }),
        )
        .child(icon.size(px(14.)).text_color(muted))
        .child(div().flex_1().min_w_0().truncate().child(row.name))
}

/// Where the arrow keys go in a list of `count` rows.
pub fn step(key: &str, from: Option<usize>, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    Some(match (key, from) {
        ("down", None) | ("home", _) => 0,
        ("up", None) | ("end", _) => last,
        ("down", Some(at)) => (at + 1).min(last),
        ("up", Some(at)) => at.saturating_sub(1),
        ("pagedown", at) => (at.unwrap_or(0) + 20).min(last),
        ("pageup", at) => at.unwrap_or(0).saturating_sub(20),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_arrow_keys_stay_inside_the_list() {
        assert_eq!(step("down", None, 3), Some(0));
        assert_eq!(step("down", Some(2), 3), Some(2));
        assert_eq!(step("up", Some(0), 3), Some(0));
        assert_eq!(step("end", None, 3), Some(2));
        assert_eq!(step("pagedown", Some(1), 100), Some(21));
        assert_eq!(step("down", None, 0), None);
        assert_eq!(step("a", Some(1), 3), None);
    }
}

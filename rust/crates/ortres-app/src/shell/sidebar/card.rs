//! What a thread's row says on hover (`SidebarThreadHoverCard`).

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::list::ThreadRow;
use super::strings;
use crate::theme::Theme;
use crate::ui::BrandIcon;

pub(super) fn build(thread: &ThreadRow, window: &mut Window, cx: &mut App) -> AnyView {
    let thread = thread.clone();
    Tooltip::element(move |_, cx| content(&thread, cx)).build(window, cx)
}

fn content(thread: &ThreadRow, cx: &App) -> Div {
    let theme = Theme::installed(cx);
    let muted = theme.colors.muted_foreground;
    let text = theme.colors.foreground.opacity(0.75);
    let line = |icon: AnyElement, value: String| {
        h_flex()
            .min_w_0()
            .gap_2()
            .child(div().flex_none().size_3().child(icon))
            .child(div().min_w_0().truncate().text_color(text).child(value))
    };
    let glyph = |name: IconName| {
        Icon::new(name)
            .size_3()
            .text_color(muted)
            .into_any_element()
    };
    let card = &thread.card;
    let mark = thread.driver.as_deref().and_then(BrandIcon::of);
    v_flex()
        .max_w(px(320.))
        .gap_1p5()
        .py_1()
        .text_xs()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(thread.title.clone()),
        )
        .children(
            card.project
                .clone()
                .map(|name| line(glyph(IconName::FolderCode), name)),
        )
        .children(
            card.branch
                .clone()
                .map(|branch| line(glyph(IconName::GitBranch), branch)),
        )
        .children(
            card.worktree
                .clone()
                .map(|path| line(glyph(IconName::FolderGit2), path)),
        )
        .children(card.model.clone().map(|model| {
            let icon = match mark {
                Some(mark) => mark.size(px(12.)).color(muted).into_any_element(),
                None => div().into_any_element(),
            };
            line(icon, model)
        }))
        .when_some(card.error, |card, usage_limit| {
            let (label, color) = if usage_limit {
                (strings::USAGE_LIMIT, theme.colors.warning_foreground)
            } else {
                (strings::ERROR_OCCURRED, theme.colors.error_foreground)
            };
            card.child(
                h_flex()
                    .gap_2()
                    .text_color(color)
                    .child(Icon::new(IconName::CircleAlert).size_3())
                    .child(label),
            )
        })
}

//! The rows and sections of the thread details (`ThreadDetailsControl`, `ThreadDetailsSection`).
//! The panels for servers, automations and related threads are built from the same ones.

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::strings;
use crate::theme::Theme;

pub const ROW_HEIGHT: f32 = 32.;
/// `text-[13px]`
pub const ROW_TEXT: f32 = 13. / 16.;
const ICON: f32 = 16.;

pub fn icon(name: IconName, theme: &Theme) -> Icon {
    Icon::new(name)
        .size(px(ICON))
        .text_color(theme.colors.muted_foreground)
}

/// What stands in a row from left to right: an icon, a label that gives way, and what the
/// caller adds after it.
pub fn content(icon: impl IntoElement, label: impl Into<SharedString>, theme: &Theme) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .text_size(rems(ROW_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.colors.foreground.opacity(0.8))
        .child(icon)
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
}

/// A row that can be pressed. It can also open a menu or a popover.
pub fn button(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    content: impl IntoElement,
) -> KitButton {
    KitButton::new(id)
        .ghost()
        .w_full()
        .min_w_0()
        .h(px(ROW_HEIGHT))
        .px_2p5()
        .accessibility_label(name)
        .child(content)
}

/// A row whose label may take two lines.
pub fn title(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    icon: Icon,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> KitButton {
    let content = h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2p5()
        .text_size(rems(ROW_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.colors.foreground.opacity(0.8))
        .child(div().mt_px().child(icon))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .line_clamp(2)
                .text_ellipsis()
                .line_height(px(18.))
                .child(label.into()),
        );
    button(id, name, content)
        .h_auto()
        .min_h(px(ROW_HEIGHT))
        .pt_1p5()
}

/// A row that only tells something.
pub fn plain(id: impl Into<ElementId>, content: impl IntoElement) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .h(px(ROW_HEIGHT))
        .px_2p5()
        .child(content)
}

/// The narrow half of a split row, which opens the other choices.
pub fn more(id: impl Into<ElementId>, name: &'static str, theme: &Theme) -> KitButton {
    KitButton::new(id)
        .child(icon(IconName::ChevronDown, theme))
        .ghost()
        .w(px(ROW_HEIGHT))
        .px_0()
        .flex_shrink_0()
        .accessibility_label(name)
        .tooltip(name)
}

/// `ThreadDetailsMoreButton`
pub fn show_more(id: &'static str, expanded: bool, remaining: usize, theme: &Theme) -> KitButton {
    let (name, label) = if expanded {
        (IconName::ChevronUp, strings::SHOW_LESS.to_owned())
    } else {
        let label = strings::SHOW_MORE.replace("{count}", &remaining.to_string());
        (IconName::ChevronDown, label)
    };
    let row =
        content(icon(name, theme), label.clone(), theme).text_color(theme.colors.muted_foreground);
    button(id, label, row)
}

/// One part of the details. `heading` is shown, `name` is only read out.
pub fn section(
    id: &'static str,
    name: &'static str,
    heading: Option<(SharedString, Option<AnyElement>)>,
    separated: bool,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .w_full()
        .px_2()
        .pt_2()
        .pb_2p5()
        .when(separated, |section| {
            section
                .border_t_1()
                .border_color(theme.colors.border.opacity(0.65))
        })
        .when_some(heading, |section, (title, actions)| {
            section.child(
                h_flex()
                    .mb_1()
                    .min_h(px(ROW_HEIGHT))
                    .min_w_0()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.typography.text_2xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.muted_foreground)
                            .child(title),
                    )
                    .children(actions),
            )
        })
}

/// The small buttons at the right end of the row `group`: there while the pointer or the
/// keyboard is on the row, and always with `shown`.
pub fn actions(
    group: SharedString,
    shown: bool,
    buttons: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let focus = window.use_keyed_state(group.clone(), cx, |_, cx| cx.focus_handle());
    let focus = focus.read(cx).clone();
    h_flex()
        .id("actions")
        .track_focus(&focus)
        .tab_stop(false)
        .absolute()
        .right_1()
        .top_0()
        .bottom_0()
        .gap_0p5()
        .when(!shown, |actions| {
            actions
                .opacity(0.)
                .group_hover(group, |actions| actions.opacity(1.))
                .in_focus(|actions| actions.opacity(1.))
        })
        .child(buttons)
}

/// A row with a second, smaller line. `end` keeps room for [`actions`].
pub fn two_lines(
    icon: Icon,
    label: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    end: Pixels,
    theme: &Theme,
) -> Div {
    h_flex().w_full().min_w_0().gap_2p5().child(icon).child(
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .gap_0p5()
            .pr(end)
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_sm()
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground.opacity(0.85))
                    .child(label.into()),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(theme.typography.text_2xs)
                    .line_height(px(16.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme.colors.muted_foreground)
                    .child(detail.into()),
            ),
    )
}

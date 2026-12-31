//! The buttons in the message box, from `ComposerControl.tsx` and `ComposerPrimaryActions.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Theme;

/// `ComposerControl` in its `sm` size.
pub fn control(
    id: &'static str,
    icon: Option<IconName>,
    label: SharedString,
    is_open: bool,
    is_disabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = Theme::installed(cx);
    let (colors, sizes) = (theme.colors, theme.sizes);
    div()
        .id(id)
        .role(Role::Button)
        .flex_none()
        .h(px(28.))
        .px_2()
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(sizes.control_radius)
        .border_1()
        .border_color(colors.transparent)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.foreground.opacity(0.8))
        .whitespace_nowrap()
        .when(is_open, |control| control.bg(colors.accent))
        .map(|control| {
            if is_disabled {
                control.opacity(0.64)
            } else {
                control
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|control| control.bg(colors.accent).text_color(colors.foreground))
                    .focus_visible(|control| control.border_color(colors.ring))
            }
        })
        .children(icon.map(|icon| {
            Icon::new(icon)
                .size(px(16.))
                .text_color(colors.muted_foreground)
        }))
        // Ends in dots where a button is given less room than its words.
        .children((!label.is_empty()).then(|| div().min_w_0().truncate().child(label)))
}

/// What the round button at the end of the box is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Send,
    Stop,
}

/// The shape of the button that sends or stops, `size` high. A pill is wider than it is high.
pub fn action(
    id: &'static str,
    action: Action,
    size: Pixels,
    is_disabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let colors = Theme::installed(cx).colors;
    let button = div()
        .id(id)
        .role(Role::Button)
        .flex_none()
        .h(size)
        .min_w(size)
        .rounded_full()
        .flex()
        .items_center()
        .justify_center();
    let button = match action {
        Action::Send if is_disabled => button
            .bg(colors.foreground.opacity(0.12))
            .text_color(colors.muted_foreground),
        Action::Send => button
            .bg(colors.message_action)
            .text_color(colors.message_action_foreground)
            .hover(|button| button.bg(colors.message_action_hover)),
        Action::Stop => button
            .bg(colors.destructive.opacity(0.9))
            .text_color(colors.message_action_foreground)
            .when(is_disabled, |button| button.opacity(0.64))
            .when(!is_disabled, |button| {
                button.hover(|button| button.bg(colors.destructive))
            }),
    };
    button.when(!is_disabled, |button| {
        button
            .tab_index(0)
            .cursor_pointer()
            .focus_visible(|button| button.border_2().border_color(colors.ring))
    })
}

/// The mark before a choice: `OptionRadio`, or `CheckboxMark` where several can be chosen.
pub fn mark(is_checked: bool, is_multiple: bool, cx: &App) -> Div {
    let theme = Theme::installed(cx);
    let colors = theme.colors;
    let mark = div()
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .map(|mark| {
            if is_multiple {
                mark.rounded(theme.sizes.radius_sm)
            } else {
                mark.rounded_full()
            }
        });
    if !is_checked {
        return mark.border_color(colors.foreground.opacity(0.55));
    }
    let mark = mark
        .border_color(colors.primary)
        .bg(colors.primary)
        .text_color(colors.primary_foreground);
    if is_multiple {
        mark.child(Icon::new(IconName::Check).size(px(12.)))
    } else {
        let dot = div().size(px(6.)).rounded_full();
        mark.child(dot.bg(colors.primary_foreground))
    }
}

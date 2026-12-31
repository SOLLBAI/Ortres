//! The sheet the modal routes (Settings, Usage) lie on, over the page that opened them:
//! `AppRouteModal.tsx`. The shell draws it; a page on it draws its own header, with
//! [`close_button`] at the end.

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::FocusTrapElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::layout;
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

const CLOSE: &str = "Close";
const CLOSE_ESC: &str = "Close (Esc)";

/// The web's `sm:max-w-[80rem] sm:max-h-[60rem]`, as measured on the running app.
const MAX_WIDTH: f32 = 1258.0;
const MAX_HEIGHT: f32 = 944.0;
/// The caption buttons of the window, which are not dimmed.
const WINDOW_BUTTONS: f32 = 138.0;

pub fn close_button() -> IconButton {
    IconButton::new("modal-close", IconName::X)
        .label(CLOSE)
        .tooltip(CLOSE_ESC)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::IconSm)
        .on_click(|_, _, cx| crate::shell::close_modal(cx))
}

/// `content` on the sheet. A click beside it or on [`close_button`] closes it; Escape is the
/// shell's. `focus` keeps the keyboard inside.
pub fn frame(
    theme: &Theme,
    label: &'static str,
    content: AnyElement,
    focus: &FocusHandle,
    window: &Window,
) -> AnyElement {
    let colors = &theme.colors;
    let width = window.viewport_size().width;
    let inset = if width >= px(1024.) {
        40.
    } else if width >= px(640.) {
        24.
    } else {
        0.
    };
    let bar = layout::TITLEBAR_HEIGHT;
    let card = h_flex()
        .id("modal-sheet")
        .role(Role::Dialog)
        .aria_label(label)
        .track_focus(focus)
        .occlude()
        .relative()
        .items_stretch()
        .size_full()
        .max_w(px(MAX_WIDTH))
        .max_h(px(MAX_HEIGHT))
        .overflow_hidden()
        .bg(colors.background)
        .when(inset > 0., |card| {
            card.rounded(theme.sizes.radius_2xl)
                .border_1()
                .border_color(colors.border)
                .shadow_lg()
        })
        .child(content)
        .focus_trap("modal-trap", focus);
    div()
        .absolute()
        .inset_0()
        // With no id or handler, the title bar under it still takes the pointer.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right(px(WINDOW_BUTTONS))
                .h(px(bar))
                .bg(theme.dialog_backdrop()),
        )
        .child(
            div()
                .id("modal-backdrop")
                .absolute()
                .top(px(bar))
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .px(px(inset))
                .pt(px((inset - bar).max(0.)))
                .pb(px(inset))
                .bg(theme.dialog_backdrop())
                .on_click(|_, _, cx| crate::shell::close_modal(cx))
                .child(card),
        )
        .into_any_element()
}

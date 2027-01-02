//! The frame of the create, details and settings windows (`WorkspaceWindow.tsx`): a rail with a
//! title and its items beside a scrolling column. A narrow window folds the rail away.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::kit::pressable;
use crate::theme::Theme;

/// Below this window width the rail and the second column of a form fold away.
const NARROW: Pixels = px(640.);

pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < NARROW
}

pub fn frame(rail: Vec<AnyElement>, content: Div, window: &Window, theme: &Theme) -> Div {
    div()
        .size_full()
        .min_h_0()
        .flex()
        .bg(theme.colors.background)
        .text_color(theme.colors.foreground)
        .when(!is_narrow(window), |this| {
            this.child(
                div()
                    .id("window-rail")
                    .w(px(224.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .border_r_1()
                    .border_color(theme.colors.foreground.opacity(0.15))
                    .bg(theme.colors.muted.opacity(0.3))
                    .p_3()
                    .children(rail),
            )
        })
        .child(content.flex_1().min_w_0().min_h_0().flex().flex_col())
}

pub fn rail_header(
    icon: AnyElement,
    above: Option<&'static str>,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    theme: &Theme,
) -> Div {
    let hint = rail_hint(hint, theme).into_any_element();
    rail_header_over(icon, above, title, Some(hint), theme)
}

/// The line under the title of the rail.
pub fn rail_hint(hint: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(theme.typography.text_3xs)
        .line_height(relative(1.625))
        .text_color(theme.colors.muted_foreground)
        .line_clamp(2)
        .text_ellipsis()
        .child(hint.into())
}

/// [`rail_header`] with an element of the page's own under the title.
pub fn rail_header_over(
    icon: AnyElement,
    above: Option<&'static str>,
    title: impl Into<SharedString>,
    under: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let small = || {
        div()
            .text_size(theme.typography.text_3xs)
            .line_height(px(14.))
            .text_color(theme.colors.muted_foreground)
    };
    div()
        .mb_4()
        .flex()
        .items_start()
        .gap(px(10.))
        .border_b_1()
        .border_color(theme.colors.border.opacity(0.6))
        .px_1()
        .pb_4()
        .child(icon)
        .child(
            div()
                .min_w_0()
                .children(above.map(|above| small().child(above)))
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .children(under.map(|under| div().mt(px(2.)).child(under))),
        )
}

/// One row of the rail. It needs a click handler.
pub fn rail_item<I: Into<ElementId>>(
    id: I,
    leading: Option<AnyElement>,
    icon: Option<AnyElement>,
    label: &'static str,
    active: bool,
    theme: &Theme,
) -> impl StatefulInteractiveElement + ParentElement + Styled + IntoElement + use<I> {
    let (hover, words) = (theme.colors.accent.opacity(0.6), theme.colors.foreground);
    pressable(id, theme)
        .aria_label(label)
        .aria_selected(active)
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme.sizes.radius_lg)
        .px_2()
        .py(px(6.))
        .text_xs()
        .line_height(px(16.))
        .map(|this| {
            if active {
                this.bg(theme.colors.accent).text_color(words)
            } else {
                this.text_color(theme.colors.muted_foreground)
                    .hover(move |style| style.bg(hover).text_color(words))
            }
        })
        .children(leading)
        .children(icon)
        .child(div().min_w_0().truncate().child(label))
}

pub fn header(
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    close: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    div()
        .h_12()
        .flex_none()
        .flex()
        .items_center()
        .gap_3()
        .border_b_1()
        .border_color(theme.colors.border)
        .px_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .when_some(hint, |this, hint| {
                    this.child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .line_height(px(14.))
                            .text_color(theme.colors.muted_foreground)
                            .child(hint),
                    )
                }),
        )
        .children(close)
}

/// The scrolling middle of the window, with its content at the width of a form.
pub fn body(id: &'static str, content: impl IntoElement, window: &Window) -> Stateful<Div> {
    form_body(
        id,
        content,
        if is_narrow(window) { px(16.) } else { px(24.) },
        px(672.),
    )
}

pub(in crate::screens::agents) fn form_body(
    id: &'static str,
    content: impl IntoElement,
    padding: Pixels,
    width: Pixels,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(padding)
        .child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(width).min_w_0().child(content)),
        )
}

pub fn footer(theme: &Theme) -> Div {
    div()
        .h(px(56.))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .border_t_1()
        .border_color(theme.colors.border)
        .px_4()
}

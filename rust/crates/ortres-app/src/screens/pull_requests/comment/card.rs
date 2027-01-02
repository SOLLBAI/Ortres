//! The frame around a description or a comment: a raised line with who wrote it, an arrow that
//! folds the rest, and a long text that starts cut.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::strings as copy;
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

/// How much of a long text is seen before it is opened.
const CUT: f32 = 230.;
const FADE: f32 = 64.;

pub type Toggle = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// `fold` says whether the card is open and turns that around; a card without it has no arrow.
/// The card is the group `id`, for tools that show on hover.
pub fn card(
    theme: &Theme,
    id: &str,
    fold: Option<(bool, Toggle)>,
    head: impl IntoElement,
    tools: Vec<AnyElement>,
    body: Vec<AnyElement>,
) -> AnyElement {
    let colors = theme.colors;
    let radius = theme.sizes.radius_lg;
    let open = fold.as_ref().is_none_or(|(open, _)| *open);
    let shows = open && !body.is_empty();
    let arrow = fold.map(|(open, toggle)| {
        let (glyph, label) = if open {
            (AssetIcon::ChevronDown, copy::COLLAPSE)
        } else {
            (AssetIcon::ChevronRight, copy::EXPAND)
        };
        IconButton::new(format!("{id}-fold"), Icon::new(glyph))
            .label(label)
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::GhostMuted)
            .on_click(toggle)
    });
    div()
        .group(SharedString::from(id.to_owned()))
        .w_full()
        .flex()
        .flex_col()
        .rounded(radius)
        .border_1()
        .border_color(colors.input)
        .bg(colors.card)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .min_h(px(40.))
                .rounded_tl(radius)
                .rounded_tr(radius)
                .bg(colors.surface_raised)
                .map(|head| {
                    if shows {
                        head.border_b_1().border_color(colors.border)
                    } else {
                        head.rounded_bl(radius).rounded_br(radius)
                    }
                })
                .children(arrow)
                .child(div().flex_1().min_w_0().child(head))
                .children(tools),
        )
        .children(body.into_iter().filter(|_| shows))
        .into_any_element()
}

/// `text`, cut until it is opened where `more` is given.
pub fn long_text(
    theme: &Theme,
    id: &str,
    text: impl IntoElement,
    more: Option<(bool, Toggle)>,
) -> Vec<AnyElement> {
    let colors = theme.colors;
    let text = div().px_4().py_3().text_sm().child(text);
    let Some((open, toggle)) = more else {
        return vec![text.into_any_element()];
    };
    let fade = linear_gradient(
        180.,
        linear_color_stop(colors.card.opacity(0.), 0.),
        linear_color_stop(colors.card, 1.),
    );
    let radius = theme.sizes.radius_lg;
    vec![
        div()
            .relative()
            .when(!open, |shell| shell.max_h(px(CUT)).overflow_hidden())
            .child(text)
            .when(!open, |shell| {
                shell.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(FADE))
                        .bg(fade),
                )
            })
            .into_any_element(),
        div()
            .id(SharedString::from(format!("{id}-more")))
            .role(Role::Button)
            .aria_expanded(open)
            .tab_index(0)
            .flex()
            .justify_center()
            .py_2()
            .border_t_1()
            .border_color(colors.border)
            .rounded_bl(radius)
            .rounded_br(radius)
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.info_foreground)
            .cursor_pointer()
            .hover(|more| more.bg(colors.accent))
            .focus_visible(|more| more.bg(colors.accent))
            .on_click(toggle)
            .child(if open {
                copy::SHOW_LESS
            } else {
                copy::SHOW_MORE
            })
            .into_any_element(),
    ]
}

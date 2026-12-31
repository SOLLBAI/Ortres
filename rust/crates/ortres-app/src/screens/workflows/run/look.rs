//! The marks of a run that the list, the feed and the pane share.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::model::{self, Node, RunTone};
use crate::theme::Theme;

/// Which workflow a run is of: the same letters and colour wherever it shows.
pub fn chip(name: &str, theme: &Theme) -> Div {
    let (letters, tone) = model::chip(name);
    let colors = &theme.colors;
    let color = [
        colors.info_foreground,
        colors.guest_foreground,
        colors.warning_foreground,
        colors.success_foreground,
        colors.error_foreground,
    ][tone];
    div()
        .size_4()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.sizes.radius_sm)
        .bg(color.opacity(0.15))
        .text_color(color)
        .text_size(theme.typography.text_4xs)
        .font_weight(FontWeight::BOLD)
        .child(letters)
}

pub fn tone_color(tone: RunTone, theme: &Theme) -> Hsla {
    let colors = &theme.colors;
    match tone {
        RunTone::Input => colors.warning_foreground,
        RunTone::Failed => colors.destructive,
        RunTone::Working => colors.info_foreground,
        RunTone::Quiet => colors.muted_foreground,
        RunTone::Done => colors.success_foreground,
    }
}

pub fn state_word(node: &Node, theme: &Theme) -> Div {
    let (word, tone) = model::run_state(node);
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .text_color(tone_color(tone, theme))
        .when(tone == RunTone::Working, |this| {
            this.child(div().size_1p5().rounded_full().bg(theme.colors.info))
        })
        .when(tone == RunTone::Done, |this| {
            this.child(Icon::new(IconName::Check).size_3())
        })
        .child(word)
}

/// Something that a click or the keyboard acts on, drawn without a button's box.
pub fn pressable(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let ring = BoxShadow {
        color: theme.colors.ring.opacity(0.7),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: true,
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .rounded(theme.sizes.radius_md)
        .focus_visible(move |style| style.shadow(vec![ring.clone()]))
}

/// An underlined word that acts, as a link does in the web app.
pub fn link(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let text = text.into();
    let hover = theme.colors.foreground;
    pressable(id, text.clone(), theme)
        .underline()
        .hover(move |style| style.text_color(hover))
        .child(text)
}

/// Says when the width of what holds it changes, for a layout that the web app turns by the
/// width of a container.
pub fn measure<V: 'static>(
    known: Pixels,
    cx: &mut Context<V>,
    resize: fn(&mut V, Pixels, &mut Context<V>),
) -> impl IntoElement {
    let view = cx.weak_entity();
    canvas(
        move |bounds, _, cx| {
            let width = bounds.size.width;
            if width != known {
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| resize(this, width, cx));
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

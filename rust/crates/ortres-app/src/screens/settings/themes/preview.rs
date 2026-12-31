//! The small pictures of a theme: `ThemeWireframe.tsx` and `ThemePreviewCircles.tsx`.

use std::sync::LazyLock;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::color;
use super::definition::{Colors, known_colors};
use crate::theme::{Appearance, DarkStyle, Theme};

static STANDARD: LazyLock<Value> = LazyLock::new(|| {
    let value: Value = serde_json::from_str(include_str!("builtin.json")).unwrap_or_default();
    value["preview"].clone()
});

/// The colours the pictures of the standard look use.
pub fn standard(appearance: Appearance, dark_style: DarkStyle) -> Colors {
    let name = match (appearance, dark_style) {
        (Appearance::Light, _) => "light",
        (Appearance::Dark, DarkStyle::Gray) => "gray",
        (Appearance::Dark, DarkStyle::Oled) => "dark",
    };
    STANDARD[name]
        .as_object()
        .map(known_colors)
        .unwrap_or_default()
}

fn paint(colors: &Colors, role: &str) -> Hsla {
    colors
        .get(role)
        .and_then(|value| color::paint(value))
        .unwrap_or_else(transparent_black)
}

/// A drawing of the app. With two palettes the left half shows the first one.
pub fn wireframe(panes: &[Colors], theme: &Theme) -> Div {
    let two = panes.len() > 1;
    div()
        .relative()
        .w_full()
        .h(px(140.))
        .overflow_hidden()
        .rounded(theme.sizes.radius_lg)
        .border_1()
        .border_color(theme.colors.border)
        .children(panes.iter().enumerate().map(|(at, colors)| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .overflow_hidden()
                .left(relative(if at == 0 { 0. } else { 0.5 }))
                .w(relative(if two { 0.5 } else { 1. }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .w(relative(if two { 2. } else { 1. }))
                        .left(relative(if at == 0 { 0. } else { -1. }))
                        .child(pane(colors, theme.sizes.radius_lg - px(1.))),
                )
        }))
}

/// `overflow_hidden` cuts along a rectangle, so the corners are rounded here.
fn pane(colors: &Colors, radius: Pixels) -> Div {
    let line = paint(colors, "messageAction").grayscale().opacity(0.25);
    let block = |left: f32, top: f32, width: f32, height: f32| {
        div()
            .absolute()
            .left(relative(left))
            .top(relative(top))
            .w(relative(width))
            .h(relative(height))
            .rounded(px(4.))
    };
    let message = paint(colors, "messageSurface");
    let surface = paint(colors, "surface");
    div()
        .relative()
        .size_full()
        .rounded(radius)
        .bg(paint(colors, "canvas"))
        .child(
            block(0., 0., 0.22, 1.)
                .rounded_none()
                .rounded_l(radius)
                .bg(paint(colors, "sidebar"))
                .border_r_1()
                .border_color(line),
        )
        .child(
            block(0.03, 0.08, 0.16, 0.08)
                .bg(surface)
                .border_1()
                .border_color(line),
        )
        .child(block(0.03, 0.22, 0.16, 0.07).bg(paint(colors, "accentSurface")))
        .child(block(0.03, 0.32, 0.16, 0.07).bg(message.opacity(0.7)))
        .child(block(0.03, 0.42, 0.16, 0.07).bg(message.opacity(0.5)))
        .child(block(0.48, 0.11, 0.24, 0.09).bg(message))
        .child(block(0.27, 0.28, 0.34, 0.05).bg(line))
        .child(block(0.27, 0.38, 0.26, 0.05).bg(line))
        .child(
            block(0.26, 0.77, 0.68, 0.15)
                .flex()
                .items_center()
                .justify_between()
                .px_1()
                .bg(surface)
                .border_1()
                .border_color(line)
                .child(div().w(relative(0.34)).h(px(3.)).rounded_full().bg(line))
                .child(
                    div()
                        .size(px(7.))
                        .rounded_full()
                        .bg(paint(colors, "messageAction")),
                ),
        )
        .child(
            block(0.75, 0.08, 0.2, 0.46)
                .bg(surface)
                .border_1()
                .border_color(line),
        )
}

/// The round picture of one palette.
pub fn circle(colors: &Colors, size: Pixels, theme: &Theme) -> Div {
    let accent = paint(colors, "accent");
    let action = paint(colors, "messageAction");
    let fade = |angle: f32, from: Hsla, end: f32| {
        linear_gradient(
            angle,
            linear_color_stop(from, 0.),
            linear_color_stop(from.opacity(0.), end),
        )
    };
    div()
        .relative()
        .flex_none()
        .size(size)
        .rounded_full()
        .overflow_hidden()
        .bg(paint(colors, "canvas"))
        .border_1()
        .border_color(theme.colors.border)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(fade(225., accent, 0.75)),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(fade(45., action.opacity(0.45), 0.6)),
        )
}

/// The ring and badge of a palette in use.
pub fn picked(it: Div, on: bool, icon: impl Into<component::Icon>, theme: &Theme) -> Div {
    it.when(on, |it| {
        it.border_2().border_color(theme.colors.ring).child(
            div()
                .absolute()
                .bottom_0()
                .right_0()
                .flex()
                .items_center()
                .justify_center()
                .size_5()
                .rounded_full()
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.background)
                .child(icon.into().size_3().text_color(theme.colors.foreground)),
        )
    })
}

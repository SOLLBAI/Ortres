//! Draws the rows of [`super::usage_rules`]: a label, a thin bar and a value.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::usage_rules::{Tone, UsageRow};
use crate::theme::Theme;
use crate::ui::Tooltip;

const LABEL_WIDTH: f32 = 112.;

fn bar(fill: f64, row: &UsageRow, theme: &Theme) -> impl IntoElement {
    let colors = &theme.colors;
    let tone = match row.tone {
        Tone::Error => colors.error,
        Tone::Warning => colors.warning,
        Tone::Muted => colors.muted_foreground,
        Tone::Normal => colors.foreground.opacity(0.8),
    };
    div()
        .relative()
        .flex_1()
        .min_w(px(48.))
        .h(px(3.))
        .rounded_full()
        .bg(colors.muted_foreground.opacity(0.25))
        .when(fill > 0., |bar| {
            bar.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .rounded_full()
                    .w(relative(fill as f32 / 100.))
                    .min_w(px(6.))
                    .bg(tone),
            )
        })
        .children(row.tick.map(|tick| {
            div()
                .absolute()
                .top(px(-3.))
                .left(relative(tick as f32 / 100.))
                .h(px(9.))
                .w_px()
                .bg(colors.foreground.opacity(0.75))
        }))
}

pub fn render(id: &'static str, rows: Vec<UsageRow>, theme: &Theme) -> impl IntoElement {
    let theme = theme.clone();
    v_flex()
        .w_full()
        .text_xs()
        .children(rows.into_iter().enumerate().map(move |(index, row)| {
            let hint = row.lines.join("\n");
            let value_tone = match row.tone {
                Tone::Error => theme.colors.error_foreground,
                Tone::Warning => theme.colors.warning_foreground,
                _ if row.fill.is_none() => theme.colors.muted_foreground,
                _ => theme.colors.foreground.opacity(0.8),
            };
            h_flex()
                .id((id, index))
                .h_6()
                .w_full()
                .gap_3()
                .px_2p5()
                .rounded(theme.sizes.radius_lg)
                .tab_index(0)
                .aria_label(row.name.clone())
                .hover(|style| style.bg(theme.colors.foreground.opacity(0.05)))
                .focus_visible(|style| style.border_1().border_color(theme.colors.ring))
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                .when(row.opens_usage, |line| {
                    line.role(Role::Link)
                        .cursor_pointer()
                        .on_click(|_, _, cx| crate::shell::navigate("/usage", cx))
                })
                .child(
                    div()
                        .max_w(px(LABEL_WIDTH))
                        .flex_shrink_0()
                        .truncate()
                        .text_color(theme.colors.muted_foreground)
                        .child(row.label.clone()),
                )
                .map(|line| match row.fill {
                    Some(fill) => line.child(bar(fill, &row, &theme)),
                    None => line.child(div().flex_1()),
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(value_tone)
                        .child(row.value),
                )
        }))
}

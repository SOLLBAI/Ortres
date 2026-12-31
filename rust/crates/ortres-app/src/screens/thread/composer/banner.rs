//! The cards that hang on the message box, from `ComposerBanner.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{Appearance, Theme};

/// `--chat-composer-drawer-inset`
pub const INSET: Pixels = px(22.);
/// How far the last card reaches under the message box: `--chat-composer-attachment-overlap`.
pub const OVERLAP: Pixels = px(17.);
const ICON_COLUMN: Pixels = px(24.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Neutral,
    Warning,
    Error,
}

/// `composer-glass` as it looks on the page: opaque, since the cards reach under the box.
pub fn fill(theme: &Theme) -> Hsla {
    let glass = match theme.appearance {
        Appearance::Light => theme.colors.card,
        Appearance::Dark => theme.colors.surface_raised,
    };
    let glass = glass.opacity(theme.sizes.glass_opacity);
    theme.colors.background.blend(glass)
}

/// `--chat-composer-outline`
pub fn outline(theme: &Theme) -> Hsla {
    theme.colors.foreground.opacity(match theme.appearance {
        Appearance::Light => 0.08,
        Appearance::Dark => 0.05,
    })
}

/// A card without its place: the top corners are up to the caller.
pub fn surface(id: impl Into<ElementId>, tone: Tone, cx: &App) -> Stateful<Div> {
    let theme = Theme::installed(cx);
    let (colors, fill) = (theme.colors, fill(theme));
    let (fill, line) = match tone {
        Tone::Neutral => (fill, outline(theme)),
        Tone::Warning => (
            fill.blend(colors.warning.opacity(0.08)),
            colors.warning.opacity(0.28),
        ),
        Tone::Error => (
            fill.blend(colors.error.opacity(0.08)),
            colors.error.opacity(0.32),
        ),
    };
    div()
        .id(id)
        .min_w_0()
        .px_1()
        .pt(px(5.))
        .pb(px(5.))
        .border_1()
        .border_color(line)
        .bg(fill)
        .text_xs()
        .line_height(px(16.))
        .text_color(colors.foreground)
}

/// A card that ends under the message box and starts above everything else.
pub fn drawer(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    surface(id, Tone::Neutral, cx)
        .rounded_t(Theme::installed(cx).sizes.radius_2xl)
        .pb(OVERLAP + px(5.))
}

pub struct Banner {
    id: SharedString,
    tone: Tone,
    content: AnyElement,
}

impl Banner {
    pub fn new(id: impl Into<SharedString>, tone: Tone, content: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            tone,
            content: content.into_any_element(),
        }
    }
}

/// The cards, joined edge to edge, with `badge` at their right.
pub fn dock(banners: Vec<Banner>, badge: Option<AnyElement>, cx: &App) -> Option<Div> {
    if banners.is_empty() && badge.is_none() {
        return None;
    }
    let radius = Theme::installed(cx).sizes.radius_2xl;
    let last = banners.len().saturating_sub(1);
    let cards = banners.into_iter().enumerate().map(|(index, banner)| {
        surface(banner.id, banner.tone, cx)
            .map(|card| {
                if index == 0 {
                    card.rounded_t(radius)
                } else {
                    card.border_t_0()
                }
            })
            .map(|card| {
                if index == last {
                    card.pb(OVERLAP + px(5.))
                } else {
                    card.border_b_0()
                }
            })
            .child(banner.content)
            .test_support()
    });
    let cards: Vec<_> = cards.collect();
    let dock = div()
        .flex()
        .items_end()
        .gap_1()
        .mx(INSET)
        .mb(-OVERLAP)
        .child(div().flex_1().min_w_0().flex().flex_col().children(cards))
        .children(badge);
    Some(dock)
}

/// `ComposerBanner.Icon`; an empty column without an icon.
pub fn icon(icon: Option<IconName>, cx: &App) -> Div {
    div()
        .flex_none()
        .w(ICON_COLUMN)
        .flex()
        .items_center()
        .justify_center()
        .text_color(Theme::installed(cx).colors.muted_foreground)
        .children(icon.map(|icon| Icon::new(icon).size(px(12.))))
}

/// `NoticeCard` of `ComposerBannerStack.tsx`: what happened, and what can be done about it.
pub struct NoticeCard {
    pub id: &'static str,
    pub icon: IconName,
    pub tone: Tone,
    pub title: SharedString,
    pub description: Option<SharedString>,
    pub actions: Vec<AnyElement>,
}

impl NoticeCard {
    pub fn banner(self, cx: &App) -> Banner {
        let muted = Theme::installed(cx).colors.muted_foreground;
        let is_alert = self.tone != Tone::Neutral;
        let row = div()
            .id("row")
            .role(if is_alert { Role::Alert } else { Role::Status })
            .aria_label(self.title.clone())
            .w_full()
            .min_h(ICON_COLUMN)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_1()
            .child(
                div()
                    .flex_1()
                    // Narrower than this, the actions take a line of their own.
                    .min_w(px(220.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(icon(Some(self.icon), cx))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .line_height(px(24.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.title),
                    )
                    .children(self.description.map(|description| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(muted)
                            .child(description)
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .children(self.actions),
            );
        Banner::new(self.id, self.tone, row)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::theme::{Contrast, DarkStyle, DiffColorScheme, FontPreferences};

    #[test]
    fn the_box_is_as_dark_as_the_web_draws_it() {
        for (style, expected) in [(DarkStyle::Oled, 0x0e), (DarkStyle::Gray, 0x16)] {
            let theme = Theme::resolve(
                Appearance::Dark,
                style,
                Contrast::default(),
                DiffColorScheme::Default,
                &FontPreferences::default(),
            );
            let color = Rgba::from(fill(&theme));
            for part in [color.r, color.g, color.b] {
                assert_eq!((part * 255.).round() as u32, expected);
            }
            assert_eq!(color.a, 1.);
        }
    }
}

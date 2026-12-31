use gpui_kit::*;

use crate::theme::{Appearance, Theme};

/// A badge tone from the web app's `Badge`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum BadgeVariant {
    #[default]
    Default,
    Destructive,
    Error,
    Info,
    Outline,
    Secondary,
    Success,
    Warning,
    Label,
}

/// A badge size from the web app's `Badge`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum BadgeSize {
    Sm,
    #[default]
    Default,
    Lg,
    Control,
}

/// A small label for a status or count, matching `Badge`.
#[derive(IntoElement)]
pub struct Badge {
    id: SharedString,
    label: SharedString,
    variant: BadgeVariant,
    size: BadgeSize,
}

impl Badge {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: BadgeVariant::Default,
            size: BadgeSize::Default,
        }
    }

    pub fn variant(mut self, variant: BadgeVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: BadgeSize) -> Self {
        self.size = size;
        self
    }

    fn colors(&self, cx: &App) -> (Hsla, Hsla, Hsla) {
        let theme = Theme::installed(cx);
        let colors = &theme.colors;
        let none = colors.transparent;
        let tint = |tone: Hsla| {
            tone.opacity(if theme.appearance == Appearance::Dark {
                0.16
            } else {
                0.08
            })
        };
        match self.variant {
            BadgeVariant::Default => (colors.primary, colors.primary_foreground, none),
            BadgeVariant::Secondary => (colors.secondary, colors.secondary_foreground, none),
            BadgeVariant::Destructive => (colors.destructive, colors.primary_foreground, none),
            BadgeVariant::Error => (
                tint(colors.destructive),
                colors.destructive_foreground,
                none,
            ),
            BadgeVariant::Info => (tint(colors.info), colors.info_foreground, none),
            BadgeVariant::Success => (tint(colors.success), colors.success_foreground, none),
            BadgeVariant::Warning => (tint(colors.warning), colors.warning_foreground, none),
            BadgeVariant::Outline | BadgeVariant::Label => {
                (colors.background, colors.foreground, colors.input)
            }
        }
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (background, foreground, border) = self.colors(cx);
        let (height, padding, text_size) = match self.size {
            BadgeSize::Sm => (px(16.), px(5.), px(10.)),
            BadgeSize::Lg => (px(24.), px(9.), px(13.)),
            BadgeSize::Control => (px(28.), px(10.), px(12.)),
            BadgeSize::Default => (px(20.), px(7.), px(11.)),
        };
        div()
            .id(ElementId::Name(self.id))
            .flex()
            .items_center()
            .justify_center()
            .h(height)
            .px(padding)
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .bg(background)
            .text_color(foreground)
            .text_size(text_size)
            .font_weight(FontWeight::MEDIUM)
            .child(self.label)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn builders_preserve_variant_and_size() {
        let badge = Badge::new("status", "Running")
            .variant(BadgeVariant::Success)
            .size(BadgeSize::Sm);
        assert_eq!(badge.label, "Running");
        assert_eq!(badge.variant, BadgeVariant::Success);
        assert_eq!(badge.size, BadgeSize::Sm);
    }
}

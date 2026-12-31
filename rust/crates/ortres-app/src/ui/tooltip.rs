use std::time::Duration;

use gpui_kit::component::tooltip::Tooltip as KitTooltip;
use gpui_kit::component::{ActiveTheme as _, Placement};
use gpui_kit::*;

/// The tooltip look.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum TooltipVariant {
    #[default]
    Default,
    Glass,
    Code,
}

/// The side a tooltip opens on.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum TooltipSide {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

/// A tooltip description. Controls embed this through their `tooltip` property; policy tooltips
/// attach it to a reset or information button.
pub struct Tooltip {
    text: SharedString,
    variant: TooltipVariant,
    side: TooltipSide,
    delay: Option<Duration>,
}

impl Tooltip {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            variant: TooltipVariant::Default,
            side: TooltipSide::Top,
            delay: None,
        }
    }

    pub fn variant(mut self, variant: TooltipVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn side(mut self, side: TooltipSide) -> Self {
        self.side = side;
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    pub fn text(&self) -> &SharedString {
        &self.text
    }

    pub fn delay_duration(&self) -> Option<Duration> {
        self.delay
    }

    pub fn placement(&self) -> Placement {
        match self.side {
            TooltipSide::Top => Placement::Top,
            TooltipSide::Bottom => Placement::Bottom,
            TooltipSide::Left => Placement::Left,
            TooltipSide::Right => Placement::Right,
        }
    }

    /// Build the gpui-component tooltip view used by the overlay.
    pub fn build(self, window: &mut Window, cx: &mut App) -> AnyView {
        let mut tooltip = KitTooltip::new(self.text);
        if self.variant == TooltipVariant::Code {
            tooltip = tooltip.bg(cx.theme().muted);
        }
        tooltip.build(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn tooltip_keeps_text_variant_side_and_delay() {
        let tooltip = Tooltip::new("Managed by your organization")
            .variant(TooltipVariant::Glass)
            .side(TooltipSide::Bottom)
            .delay(Duration::from_millis(200));
        assert_eq!(
            tooltip.text(),
            &SharedString::from("Managed by your organization")
        );
        assert_eq!(tooltip.variant, TooltipVariant::Glass);
        assert_eq!(tooltip.placement(), Placement::Bottom);
        assert_eq!(tooltip.delay_duration(), Some(Duration::from_millis(200)));
    }
}

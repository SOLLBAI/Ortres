use std::rc::Rc;

use gpui_kit::base::{Switch as BaseSwitch, SwitchThumb, SwitchTrack};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::Tooltip;

/// Switch size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SwitchSize {
    Sm,
    #[default]
    Default,
}

impl SwitchSize {
    /// The side of the thumb; the track is `2 * thumb + 2` wide and `thumb + 4` high.
    fn thumb(self) -> f32 {
        match self {
            Self::Sm => 12.,
            Self::Default => 14.,
        }
    }
}

type ChangeHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// A controlled switch with checked, unchecked, mixed, disabled and focus states.
#[derive(IntoElement)]
pub struct Switch {
    id: SharedString,
    label: Option<SharedString>,
    checked: bool,
    mixed: bool,
    size: SwitchSize,
    disabled: bool,
    tooltip: Option<SharedString>,
    aria_label: Option<SharedString>,
    on_change: Option<ChangeHandler>,
}

impl Switch {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: None,
            checked: false,
            mixed: false,
            size: SwitchSize::Default,
            disabled: false,
            tooltip: None,
            aria_label: None,
            on_change: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn mixed(mut self, mixed: bool) -> Self {
        self.mixed = mixed;
        self
    }

    pub fn size(mut self, size: SwitchSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_change(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The kit's theme, which a window has even where the app's own is not installed.
        let theme = cx.theme();
        let is_on = self.checked && !self.mixed;
        let thumb = self.size.thumb();
        let (width, height) = (2. * thumb + 2., thumb + 4.);
        let travel = width - thumb - 4.;
        let knob = if theme.is_dark() && !is_on {
            theme.muted_foreground
        } else {
            theme.background
        };
        let fill = if is_on { theme.primary } else { theme.input };
        let shift = if self.mixed {
            travel / 2.
        } else if is_on {
            travel
        } else {
            0.
        };
        let track = SwitchTrack::new(SharedString::from(format!("{}-track", self.id)))
            .flex()
            .items_center()
            .w(px(width))
            .h(px(height))
            .p(px(2.))
            .rounded_full()
            .bg(fill)
            .child(
                SwitchThumb::new(is_on)
                    .ml(px(shift))
                    .size(px(thumb))
                    .rounded_full()
                    .bg(knob)
                    .when(self.mixed, |knob| knob.opacity(0.7)),
            );
        let ring = BoxShadow {
            color: theme.ring,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        };
        let name = self.aria_label.or_else(|| self.label.clone());
        let mut switch = BaseSwitch::new(ElementId::Name(self.id.clone()))
            .checked(self.checked || self.mixed)
            .disabled(self.disabled)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .rounded_full()
            .focus_visible(move |style| style.shadow(vec![ring.clone()]))
            .when(!self.disabled, |it| it.cursor_pointer())
            .when(self.disabled, |it| it.opacity(0.64))
            .child(track)
            .children(self.label);
        if let Some(name) = name {
            switch = switch.accessibility_label(name);
        }
        if let Some(handler) = self.on_change {
            switch = switch.on_change(move |next, _, window, cx| handler(&next, window, cx));
        }
        let Some(tooltip) = self.tooltip else {
            return switch.into_any_element();
        };
        div()
            .id(SharedString::from(format!("{}-tip", self.id)))
            .child(switch)
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn a_switch_can_be_off_on_or_mixed() {
        let off = Switch::new("a");
        assert!(!off.checked && !off.mixed);
        let on = Switch::new("a").checked(true);
        assert!(on.checked && !on.mixed);
        let mixed = Switch::new("a").mixed(true).label("Partial");
        assert!(mixed.mixed);
        assert_eq!(mixed.label.as_deref(), Some("Partial"));
        assert_eq!(Switch::new("a").size(SwitchSize::Sm).size, SwitchSize::Sm);
    }
}

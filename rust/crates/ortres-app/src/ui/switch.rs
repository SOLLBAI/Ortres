use std::rc::Rc;

use gpui_kit::component::switch::Switch as KitSwitch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Switch size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SwitchSize {
    Sm,
    #[default]
    Default,
}

impl SwitchSize {
    fn kit_size(self) -> Size {
        match self {
            Self::Sm => Size::Small,
            Self::Default => Size::Medium,
        }
    }
}

type ChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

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

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let checked = if self.mixed { true } else { self.checked };
        let mut switch = KitSwitch::new(ElementId::Name(self.id))
            .checked(checked)
            .with_size(self.size.kit_size())
            .disabled(self.disabled);
        if let Some(label) = self.label {
            switch = switch.label(label);
        }
        if let Some(tooltip) = self.tooltip {
            switch = switch.tooltip(tooltip);
        }
        if let Some(label) = self.aria_label {
            switch = switch.accessibility_label(label);
        }
        if let Some(handler) = self.on_change {
            switch = switch.on_change(move |next, window, cx| handler(*next, window, cx));
        }
        switch.into_any_element()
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

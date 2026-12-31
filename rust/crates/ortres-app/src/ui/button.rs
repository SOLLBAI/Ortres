use std::rc::Rc;

use gpui_kit::component::button::{
    Button as KitButton, ButtonVariant as KitButtonVariant, ButtonVariants as _,
};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// A button style from the web app's `Button`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ButtonVariant {
    #[default]
    Default,
    Destructive,
    DestructiveOutline,
    Ghost,
    GhostMuted,
    GhostDestructive,
    Glass,
    Link,
    MediaClose,
    MediaNavigation,
    Outline,
    Overlay,
    Secondary,
    WarningOutline,
}

/// A button size from the web app's `Button`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ButtonSize {
    Xs,
    Sm,
    #[default]
    Default,
    Compact,
    Lg,
    Xl,
    Multiline,
    SmMultiline,
    Micro,
    Icon,
    IconXs,
    IconSm,
    IconLg,
    IconXl,
    IconMicro,
    IconTiny,
    IconSmPill,
}

impl ButtonSize {
    pub fn is_icon(self) -> bool {
        matches!(
            self,
            Self::Icon
                | Self::IconXs
                | Self::IconSm
                | Self::IconLg
                | Self::IconXl
                | Self::IconMicro
                | Self::IconTiny
                | Self::IconSmPill
        )
    }

    fn kit_size(self) -> Size {
        match self {
            Self::Xs | Self::Micro | Self::IconXs | Self::IconMicro | Self::IconTiny => {
                Size::XSmall
            }
            Self::Sm | Self::Compact | Self::SmMultiline | Self::IconSm | Self::IconSmPill => {
                Size::Small
            }
            Self::Lg | Self::Multiline => Size::Large,
            Self::Xl | Self::IconLg | Self::IconXl => Size::Size(px(40.)),
            _ => Size::Medium,
        }
    }
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A shared button with the web app's variants and sizes.
#[derive(IntoElement)]
pub struct Button {
    id: SharedString,
    label: Option<SharedString>,
    icon: Option<Icon>,
    variant: ButtonVariant,
    size: ButtonSize,
    disabled: bool,
    loading: bool,
    tooltip: Option<SharedString>,
    aria_label: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            variant: ButtonVariant::Default,
            size: ButtonSize::Default,
            disabled: false,
            loading: false,
            tooltip: None,
            aria_label: None,
            on_click: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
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

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    fn apply_variant(mut button: KitButton, variant: ButtonVariant) -> KitButton {
        button = match variant {
            ButtonVariant::Default => button.primary(),
            ButtonVariant::Destructive => button.danger(),
            ButtonVariant::DestructiveOutline => button.danger().outline(),
            ButtonVariant::Ghost | ButtonVariant::GhostMuted | ButtonVariant::GhostDestructive => {
                button.ghost()
            }
            ButtonVariant::Glass | ButtonVariant::Overlay => button.secondary(),
            ButtonVariant::Link => button.link(),
            ButtonVariant::MediaClose | ButtonVariant::MediaNavigation => button.secondary(),
            ButtonVariant::Outline => button.secondary().outline(),
            ButtonVariant::Secondary => button.secondary(),
            ButtonVariant::WarningOutline => button.warning().outline(),
        };
        if matches!(variant, ButtonVariant::GhostMuted) {
            button = button.with_variant(KitButtonVariant::Text);
        }
        button
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut button = KitButton::new(ElementId::Name(self.id));
        button = Self::apply_variant(button, self.variant)
            .with_size(self.size.kit_size())
            .disabled(self.disabled)
            .loading(self.loading);
        if self.size == ButtonSize::Compact {
            button = button.compact();
        }
        if let Some(label) = self.label {
            button = button.label(label);
        }
        if let Some(icon) = self.icon {
            button = button.icon(icon);
        }
        if let Some(tooltip) = self.tooltip {
            button = button.tooltip(tooltip);
        }
        if let Some(label) = self.aria_label {
            button = button.accessibility_label(label);
        }
        if let Some(handler) = self.on_click {
            button = button.on_click(move |event, window, cx| handler(event, window, cx));
        }
        button.into_any_element()
    }
}

/// An icon-only button (the web app draws these with `Button`'s `icon-*` sizes).
#[derive(IntoElement)]
pub struct IconButton {
    button: Button,
}

impl IconButton {
    pub fn new(id: impl Into<SharedString>, icon: impl Into<Icon>) -> Self {
        Self {
            button: Button::new(id).icon(icon).size(ButtonSize::Icon),
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.button = self.button.aria_label(label);
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.button = self.button.tooltip(tooltip);
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.button = self.button.variant(variant);
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.button = self.button.size(size);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.button = self.button.disabled(disabled);
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.button = self.button.loading(loading);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self.button, window, cx)
    }
}

/// The tone of an inline text button.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum InlineButtonTone {
    #[default]
    Default,
    Muted,
    Destructive,
    Picker,
}

/// Whether a compact touch target is padded to the coarse-pointer size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum InlineTouchTarget {
    #[default]
    None,
    Padded,
}

/// A text button that behaves like the web app's `InlineButton`.
#[derive(IntoElement)]
pub struct InlineButton {
    id: SharedString,
    label: SharedString,
    tone: InlineButtonTone,
    touch_target: InlineTouchTarget,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl InlineButton {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tone: InlineButtonTone::Default,
            touch_target: InlineTouchTarget::None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn tone(mut self, tone: InlineButtonTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn touch_target(mut self, touch_target: InlineTouchTarget) -> Self {
        self.touch_target = touch_target;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    fn color(&self, cx: &App) -> Hsla {
        if self.disabled {
            return cx.theme().muted_foreground.opacity(0.5);
        }
        match self.tone {
            InlineButtonTone::Default | InlineButtonTone::Picker => cx.theme().foreground,
            InlineButtonTone::Muted => cx.theme().muted_foreground,
            InlineButtonTone::Destructive => cx.theme().danger,
        }
    }
}

impl RenderOnce for InlineButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = self.color(cx);
        let mut element = div()
            .id(ElementId::Name(self.id))
            .flex()
            .items_center()
            .gap_1()
            .text_sm()
            .text_color(color)
            .when(self.touch_target == InlineTouchTarget::Padded, |this| {
                this.px_2().py_1()
            })
            .when(!self.disabled, |this| {
                this.hover(|style| style.text_color(cx.theme().foreground))
            })
            .child(self.label);
        if let Some(handler) = self.on_click
            && !self.disabled
        {
            element = element.on_click(move |event, window, cx| handler(event, window, cx));
        }
        element.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::IconName;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn sizes_report_icon_only_and_map_to_kit_sizes() {
        assert!(ButtonSize::Icon.is_icon());
        assert!(ButtonSize::IconMicro.is_icon());
        assert!(!ButtonSize::Default.is_icon());
        assert_eq!(ButtonSize::Xs.kit_size(), Size::XSmall);
        assert_eq!(ButtonSize::Default.kit_size(), Size::Medium);
        assert_eq!(ButtonSize::Lg.kit_size(), Size::Large);
    }

    #[test]
    fn builders_keep_their_state() {
        let button = Button::new("save")
            .label("Save")
            .variant(ButtonVariant::Destructive)
            .size(ButtonSize::Compact)
            .disabled(true)
            .loading(true)
            .tooltip("Save changes");
        assert_eq!(button.label.as_deref(), Some("Save"));
        assert_eq!(button.variant, ButtonVariant::Destructive);
        assert_eq!(button.size, ButtonSize::Compact);
        assert!(button.disabled);
        assert!(button.loading);
        assert_eq!(button.tooltip.as_deref(), Some("Save changes"));

        let icon = IconButton::new("search", IconName::Search).label("Search");
        assert_eq!(icon.button.size, ButtonSize::Icon);
        assert_eq!(icon.button.aria_label.as_deref(), Some("Search"));

        let inline = InlineButton::new("reset", "Reset")
            .tone(InlineButtonTone::Destructive)
            .touch_target(InlineTouchTarget::Padded);
        assert_eq!(inline.tone, InlineButtonTone::Destructive);
        assert_eq!(inline.touch_target, InlineTouchTarget::Padded);
    }
}

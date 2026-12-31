use std::rc::Rc;

use gpui_kit::base::h_flex;
use gpui_kit::component::button::{Button as KitButton, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Theme;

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
    /// The words of the title bar's menus: `compact` with larger text and the web's 8 px sides.
    Menubar,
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

    /// The web's height where the kit's own for this size is 4 px less.
    fn web_height(self) -> Option<Pixels> {
        match self {
            Self::Xs | Self::IconXs => Some(px(24.)),
            Self::Sm | Self::IconSm | Self::IconSmPill => Some(px(28.)),
            _ => None,
        }
    }

    fn kit_size(self) -> Size {
        match self {
            Self::Xs | Self::Micro | Self::IconXs | Self::IconMicro | Self::IconTiny => {
                Size::XSmall
            }
            Self::Sm
            | Self::Compact
            | Self::Menubar
            | Self::SmMultiline
            | Self::IconSm
            | Self::IconSmPill => Size::Small,
            Self::Lg | Self::Multiline => Size::Large,
            Self::Xl | Self::IconLg | Self::IconXl => Size::Size(px(40.)),
            _ => Size::Medium,
        }
    }
}

/// The fill and the edge of the web's outlined buttons and select triggers: `bg-popover` with
/// `border-input`, and in the dark a veil of the input colour.
pub(super) fn outlined(button: KitButton, cx: &App) -> KitButton {
    let theme = cx.theme();
    let fill = if theme.is_dark() {
        theme.input.opacity(0.32)
    } else {
        theme.popover
    };
    button.border_1().border_color(theme.input).bg(fill)
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A shared button with the web app's variants and sizes.
#[derive(IntoElement)]
pub struct Button {
    id: SharedString,
    label: Option<SharedString>,
    icon: Option<Icon>,
    own_icon_size: bool,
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
            own_icon_size: false,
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

    /// Muted words that take the text colour, or that of danger, under the pointer.
    fn muted_ghost(variant: ButtonVariant, cx: &App) -> ButtonCustomVariant {
        let colors = Theme::installed(cx).colors;
        let hover = if variant == ButtonVariant::GhostDestructive {
            colors.destructive
        } else {
            colors.foreground
        };
        ButtonCustomVariant::new(cx)
            .foreground(colors.muted_foreground)
            .hover_foreground(hover)
            .hover(colors.accent)
            .active(colors.accent)
    }

    fn apply_variant(button: KitButton, variant: ButtonVariant, cx: &App) -> KitButton {
        match variant {
            ButtonVariant::Default => button.primary(),
            ButtonVariant::Destructive => button.danger(),
            ButtonVariant::DestructiveOutline => {
                outlined(button.danger().outline(), cx).text_color(cx.theme().danger)
            }
            ButtonVariant::Ghost => button.ghost(),
            ButtonVariant::GhostMuted | ButtonVariant::GhostDestructive => {
                button.custom(Self::muted_ghost(variant, cx))
            }
            ButtonVariant::Glass | ButtonVariant::Overlay => button.secondary(),
            ButtonVariant::Link => button.link(),
            ButtonVariant::MediaClose | ButtonVariant::MediaNavigation => button.secondary(),
            ButtonVariant::Outline => outlined(button.ghost(), cx),
            ButtonVariant::Secondary => button.secondary(),
            ButtonVariant::WarningOutline => button.warning().outline(),
        }
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut button = KitButton::new(ElementId::Name(self.id));
        button = Self::apply_variant(button, self.variant, cx)
            .with_size(self.size.kit_size())
            .disabled(self.disabled)
            .loading(self.loading);
        if let Some(height) = self.size.web_height() {
            button = if self.size.is_icon() {
                button.size(height)
            } else {
                // The web pads 8 and 10 px, its border counted.
                button
                    .h(height)
                    .px(px(if self.size == ButtonSize::Xs { 7. } else { 9. }))
            };
        }
        let mut label = self.label;
        let mut icon = self.icon;
        let is_menu = self.size == ButtonSize::Menubar;
        let is_compact = is_menu || self.size == ButtonSize::Compact;
        if is_compact && !self.loading && label.is_some() {
            // The web's `compact`: 28 px high, small text and a 14 px icon.
            let text = label.take().unwrap_or_default();
            if self.aria_label.is_none() {
                button = button.accessibility_label(text.clone());
            }
            button = button.compact().h_7();
            if is_menu {
                button = button.px_2();
            }
            button = button.child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .when(is_menu, |this| this.text_size(rems(0.8125)))
                    .font_weight(FontWeight::MEDIUM)
                    .children(icon.take().map(|icon| icon.size_3p5()))
                    .child(text),
            );
        } else if is_compact {
            button = button.compact();
        }
        if self.own_icon_size && !self.loading && label.is_none() {
            // The kit sets `.icon()` back to its own size and pads a button with children.
            let side = self.size.web_height().unwrap_or(px(32.));
            button = button.size(side).p_0().children(icon.take());
        }
        if let Some(label) = label {
            button = button.label(label);
        }
        if let Some(icon) = icon {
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

    /// Draws the icon in the size it was given instead of the button's.
    pub fn own_icon_size(mut self) -> Self {
        self.button.own_icon_size = true;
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

/// A text button that behaves like the web app's `InlineButton`: it takes the size of the text
/// around it.
#[derive(IntoElement)]
pub struct InlineButton {
    id: SharedString,
    label: SharedString,
    tone: InlineButtonTone,
    touch_target: InlineTouchTarget,
    icon: Option<Icon>,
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
            icon: None,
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

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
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
        let foreground = cx.theme().foreground;
        let ring = BoxShadow {
            color: cx.theme().ring,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        };
        let is_muted = self.tone == InlineButtonTone::Muted;
        let mut element = div()
            .id(ElementId::Name(self.id))
            .role(Role::Button)
            .aria_label(self.label.clone())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(Theme::installed(cx).sizes.radius_sm)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .text_color(color)
            .when(self.touch_target == InlineTouchTarget::Padded, |this| {
                this.px_2().py_1()
            })
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                this.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| {
                        let style = style.text_decoration_1();
                        if is_muted {
                            style.text_color(foreground)
                        } else {
                            style
                        }
                    })
                    .focus_visible(move |style| style.shadow(vec![ring.clone()]))
            })
            .children(self.icon.map(|icon| icon.size(px(12.))))
            .child(self.label);
        if let Some(handler) = self.on_click
            && !self.disabled
        {
            element = element.on_click(move |event, window, cx| handler(event, window, cx));
        }
        element.test_support().into_any_element()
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

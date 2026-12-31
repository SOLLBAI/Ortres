use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::{Button, ButtonSize, ButtonVariant};
use super::closing_positioner::{ClosingPositioner, PopupAlign, PopupPlacement, PopupSide};
use super::control::Control as _;
use super::loading::{Spinner, SpinnerSize, SpinnerTone};
use super::tooltip::{Tooltip, TooltipSide};
use crate::theme::Theme;

type MenuClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type OpenChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MenuWidth {
    #[default]
    Default,
    Content,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MenuItemVariant {
    #[default]
    Default,
    Destructive,
    Ghost,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MenuDensity {
    #[default]
    Default,
    Touch,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MenuCheckboxVariant {
    #[default]
    Default,
    Icon,
    Switch,
}

/// The menu popup's positioner props, with the retained placement used while closing.
#[derive(Clone, Debug, Default)]
pub struct MenuPopupState {
    pub open: bool,
    pub placement: PopupPlacement,
    pub closing: ClosingPositioner,
}

impl MenuPopupState {
    pub fn new(placement: PopupPlacement) -> Self {
        Self {
            open: false,
            placement,
            closing: ClosingPositioner::new(),
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub fn effective_placement(&mut self) -> PopupPlacement {
        self.closing.placement_for(self.open, self.placement)
    }
}

pub struct Menu {
    id: SharedString,
    open: bool,
    on_open_change: Option<OpenChange>,
}

impl Menu {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            open: false,
            on_open_change: None,
        }
    }

    pub fn id(&self) -> &SharedString {
        &self.id
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        if let Some(handler) = &self.on_open_change {
            handler(false, window, cx);
        }
        true
    }
}

#[derive(IntoElement)]
pub struct MenuTrigger {
    button: Button,
}

impl MenuTrigger {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            button: Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm),
        }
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

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }
}

impl RenderOnce for MenuTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self.button, window, cx)
    }
}

/// The glass popup used by menus and submenus (`menu.tsx`: `sideOffset = 4`, `align = center`,
/// `side = bottom`, width min `10rem`, max height from the available height).
#[derive(IntoElement)]
pub struct MenuPopup {
    id: SharedString,
    children: Vec<AnyElement>,
    placement: PopupPlacement,
    keep_mounted: bool,
    width: MenuWidth,
    open: bool,
}

impl MenuPopup {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            children: Vec::new(),
            placement: PopupPlacement::default(),
            keep_mounted: false,
            width: MenuWidth::Default,
            open: true,
        }
    }

    pub fn placement(mut self, placement: PopupPlacement) -> Self {
        self.placement = placement;
        self
    }

    pub fn side(mut self, side: PopupSide) -> Self {
        self.placement.side = side;
        self
    }

    pub fn align(mut self, align: PopupAlign) -> Self {
        self.placement.align = align;
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.placement.side_offset = offset;
        self
    }

    pub fn align_offset(mut self, offset: f32) -> Self {
        self.placement.align_offset = offset;
        self
    }

    pub fn keep_mounted(mut self, keep_mounted: bool) -> Self {
        self.keep_mounted = keep_mounted;
        self
    }

    pub fn width(mut self, width: MenuWidth) -> Self {
        self.width = width;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn placement_value(&self) -> PopupPlacement {
        self.placement
    }
}

impl RenderOnce for MenuPopup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.open && !self.keep_mounted {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let mut popup = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .p_1()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_color(theme.foreground)
            .max_h(px(360.))
            .overflow_y_scroll()
            .when(self.width == MenuWidth::Default, |this| {
                this.min_w(px(160.))
            })
            .when(!self.open, |this| this.opacity(0.0));
        for child in self.children {
            popup = popup.child(child);
        }
        popup.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuSearchInput {
    id: SharedString,
    placeholder: Option<SharedString>,
    query: SharedString,
    busy: bool,
}

impl MenuSearchInput {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            placeholder: None,
            query: SharedString::default(),
            busy: false,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn query(mut self, query: impl Into<SharedString>) -> Self {
        self.query = query.into();
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }
}

impl RenderOnce for MenuSearchInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.7))
            .text_sm();
        row = row.child(if self.busy {
            Spinner::new("menu-search-spinner")
                .size(SpinnerSize::Xs)
                .tone(SpinnerTone::Muted)
        } else {
            Spinner::new("menu-search-icon").visible(false)
        });
        row = row.child(
            div()
                .flex_1()
                .text_color(if self.query.is_empty() {
                    theme.muted_foreground
                } else {
                    theme.foreground
                })
                .child(self.placeholder.unwrap_or_else(|| "Search".into())),
        );
        row
    }
}

#[derive(IntoElement)]
pub struct MenuGroup {
    id: SharedString,
    children: Vec<AnyElement>,
}

impl MenuGroup {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            children: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for MenuGroup {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut group = div().id(ElementId::Name(self.id)).flex().flex_col();
        for child in self.children {
            group = group.child(child);
        }
        group
    }
}

#[derive(IntoElement)]
pub struct MenuItem {
    id: SharedString,
    label: SharedString,
    icon: Option<IconName>,
    shortcut: Option<SharedString>,
    detail: Option<SharedString>,
    inset: bool,
    density: MenuDensity,
    variant: MenuItemVariant,
    disabled: bool,
    selected: bool,
    tooltip: Option<SharedString>,
    warning: bool,
    on_click: Option<MenuClick>,
}

impl MenuItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            shortcut: None,
            detail: None,
            inset: false,
            density: MenuDensity::Default,
            variant: MenuItemVariant::Default,
            disabled: false,
            selected: false,
            tooltip: None,
            warning: false,
            on_click: None,
        }
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// A warning sign at the end, with `why` under the pointer.
    pub fn warning(mut self, why: impl Into<SharedString>) -> Self {
        self.warning = true;
        self.tooltip(why)
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn density(mut self, density: MenuDensity) -> Self {
        self.density = density;
        self
    }

    pub fn variant(mut self, variant: MenuItemVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    pub fn label_text(&self) -> &SharedString {
        &self.label
    }
}

impl RenderOnce for MenuItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = match self.variant {
            MenuItemVariant::Destructive => theme.danger,
            _ => theme.foreground,
        };
        let mut row = div()
            .id(ElementId::Name(self.id))
            .role(Role::MenuItem)
            .aria_label(self.label.clone())
            .aria_selected(self.selected)
            .flex()
            .items_center()
            .gap_2()
            .rounded_sm()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(color)
            .when(self.density == MenuDensity::Touch, |this| {
                this.min_h(px(40.))
            })
            .when(self.density == MenuDensity::Default, |this| {
                this.min_h(px(28.))
            })
            .when(self.inset, |this| this.pl_8())
            .when(self.selected, |this| this.bg(theme.accent))
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                let accent = theme.accent;
                this.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.bg(accent))
                    .focus_visible(move |style| style.bg(accent))
            })
            .when_some(self.tooltip, |this, why| {
                this.tooltip(move |window, cx| {
                    let tooltip = Tooltip::new(why.clone()).side(TooltipSide::Right);
                    tooltip.build(window, cx)
                })
            });
        if let Some(icon) = self.icon {
            row = row.child(Icon::new(icon).text_color(theme.muted_foreground));
        }
        row = row.child(div().min_w_0().flex_1().truncate().child(self.label));
        if self.warning {
            let color = Theme::installed(cx).colors.warning;
            row = row.child(
                Icon::new(IconName::TriangleAlert)
                    .size(px(14.))
                    .text_color(color),
            );
        }
        if let Some(detail) = self.detail {
            row = row.child(
                div()
                    .flex_none()
                    .pl_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(detail),
            );
        }
        if let Some(shortcut) = self.shortcut {
            row = row.child(
                div()
                    .ml_auto()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(shortcut),
            );
        }
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuItemLabel {
    label: SharedString,
}

impl MenuItemLabel {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for MenuItemLabel {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div().min_w_0().truncate().child(self.label)
    }
}

#[derive(IntoElement)]
pub struct MenuCheckboxItem {
    id: SharedString,
    label: SharedString,
    checked: bool,
    variant: MenuCheckboxVariant,
    disabled: bool,
    on_click: Option<MenuClick>,
}

impl MenuCheckboxItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked,
            variant: MenuCheckboxVariant::Default,
            disabled: false,
            on_click: None,
        }
    }

    pub fn variant(mut self, variant: MenuCheckboxVariant) -> Self {
        self.variant = variant;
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

    pub fn checked_value(&self) -> bool {
        self.checked
    }
}

impl RenderOnce for MenuCheckboxItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id))
            .role(Role::MenuItemCheckBox)
            .aria_label(self.label.clone())
            .aria_toggled(Toggled::from(self.checked))
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(28.))
            .rounded_sm()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(theme.foreground)
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                let accent = theme.accent;
                this.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.bg(accent))
                    .focus_visible(move |style| style.bg(accent))
            });
        if self.variant == MenuCheckboxVariant::Switch {
            row = row.child(div().flex_1().child(self.label));
            let track = div()
                .w(px(28.))
                .h(px(16.))
                .rounded_full()
                .p(px(2.))
                .bg(if self.checked {
                    theme.foreground
                } else {
                    theme.muted
                });
            row = row.child(
                track.child(
                    div()
                        .size(px(12.))
                        .rounded_full()
                        .bg(theme.background)
                        .when(self.checked, |this| this.ml_auto()),
                ),
            );
        } else {
            row = row.child(
                div()
                    .w(px(16.))
                    .flex()
                    .justify_center()
                    .child(if self.checked {
                        Icon::new(IconName::Check).text_color(theme.foreground)
                    } else {
                        Icon::new(IconName::Check).opacity(0.0)
                    }),
            );
            row = row.child(div().flex_1().truncate().child(self.label));
        }
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuRadioGroup {
    id: SharedString,
    value: SharedString,
    children: Vec<AnyElement>,
}

impl MenuRadioGroup {
    pub fn new(id: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            value: value.into(),
            children: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn checked(&self, id: &str) -> bool {
        self.value == id
    }
}

impl RenderOnce for MenuRadioGroup {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut group = div().id(ElementId::Name(self.id)).flex().flex_col();
        for child in self.children {
            group = group.child(child);
        }
        group
    }
}

#[derive(IntoElement)]
pub struct MenuRadioItem {
    id: SharedString,
    label: SharedString,
    checked: bool,
    hide_indicator: bool,
    disabled: bool,
    on_click: Option<MenuClick>,
}

impl MenuRadioItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked,
            hide_indicator: false,
            disabled: false,
            on_click: None,
        }
    }

    pub fn hide_indicator(mut self, hide_indicator: bool) -> Self {
        self.hide_indicator = hide_indicator;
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

    pub fn checked_value(&self) -> bool {
        self.checked
    }
}

impl RenderOnce for MenuRadioItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id))
            .role(Role::MenuItemRadio)
            .aria_label(self.label.clone())
            .aria_toggled(Toggled::from(self.checked))
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(28.))
            .rounded_sm()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(theme.foreground)
            .when(self.checked, |this| this.bg(theme.foreground.opacity(0.08)))
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                let accent = theme.accent;
                this.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.bg(accent))
                    .focus_visible(move |style| style.bg(accent))
            });
        row = row.child(div().min_w_0().flex_1().child(self.label));
        if !self.hide_indicator {
            row = row.child(MenuRadioItemIndicator::new(self.checked));
        }
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuRadioItemIndicator {
    checked: bool,
    label: Option<SharedString>,
}

impl MenuRadioItemIndicator {
    pub fn new(checked: bool) -> Self {
        Self {
            checked,
            label: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }
}

impl RenderOnce for MenuRadioItemIndicator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_none()
            .size(px(14.))
            .text_color(theme.foreground)
            .when(self.checked, |this| {
                this.child(Icon::new(IconName::Check))
                    .when_some(self.label, |this, label| this.child(label))
            })
            .into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuGroupLabel {
    label: SharedString,
    inset: bool,
}

impl MenuGroupLabel {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            inset: false,
        }
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }
}

impl RenderOnce for MenuGroupLabel {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .when(self.inset, |this| this.pl_8())
            .child(self.label)
    }
}

#[derive(IntoElement)]
pub struct MenuSeparator {
    id: SharedString,
}

impl MenuSeparator {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self { id: id.into() }
    }
}

impl RenderOnce for MenuSeparator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .id(ElementId::Name(self.id))
            .mx_2()
            .my_1()
            .h_px()
            .bg(cx.theme().border)
    }
}

#[derive(IntoElement)]
pub struct MenuShortcut {
    label: SharedString,
}

impl MenuShortcut {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }

    pub fn label_text(&self) -> &SharedString {
        &self.label
    }
}

impl RenderOnce for MenuShortcut {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .ml_auto()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(self.label)
    }
}

#[derive(IntoElement)]
pub struct MenuItemDetail {
    label: SharedString,
}

impl MenuItemDetail {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }

    pub fn label_text(&self) -> &SharedString {
        &self.label
    }
}

impl RenderOnce for MenuItemDetail {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .ml_auto()
            .flex_none()
            .pl_4()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.label)
    }
}

/// A submenu root; its trigger opens the nested popup.
#[derive(IntoElement)]
pub struct MenuSub {
    id: SharedString,
    open: bool,
    on_open_change: Option<OpenChange>,
    children: Vec<AnyElement>,
}

impl MenuSub {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            open: false,
            on_open_change: None,
            children: Vec::new(),
        }
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        if let Some(handler) = &self.on_open_change {
            handler(false, window, cx);
        }
        true
    }
}

impl RenderOnce for MenuSub {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut root = div().id(ElementId::Name(self.id)).flex().flex_col();
        for child in self.children {
            root = root.child(child);
        }
        root
    }
}

#[derive(IntoElement)]
pub struct MenuSubTrigger {
    id: SharedString,
    label: SharedString,
    inset: bool,
    density: MenuDensity,
    disabled: bool,
    open: bool,
    on_click: Option<MenuClick>,
}

impl MenuSubTrigger {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            inset: false,
            density: MenuDensity::Default,
            disabled: false,
            open: false,
            on_click: None,
        }
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn density(mut self, density: MenuDensity) -> Self {
        self.density = density;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for MenuSubTrigger {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id))
            .role(Role::MenuItem)
            .aria_label(self.label.clone())
            .aria_expanded(self.open)
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(28.))
            .rounded_sm()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(theme.foreground)
            .when(self.density == MenuDensity::Touch, |this| {
                this.min_h(px(40.))
            })
            .when(self.inset, |this| this.pl_8())
            .when(self.open, |this| this.bg(theme.accent))
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                let accent = theme.accent;
                this.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.bg(accent))
                    .focus_visible(move |style| style.bg(accent))
            })
            .child(div().flex_1().truncate().child(self.label))
            .child(
                div()
                    .ml_auto()
                    .text_color(theme.muted_foreground)
                    .child("›"),
            );
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct MenuSubPopup {
    popup: MenuPopup,
}

impl MenuSubPopup {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            popup: MenuPopup::new(id)
                .placement(PopupPlacement::submenu_default())
                .width(MenuWidth::Default),
        }
    }

    pub fn align(mut self, align: PopupAlign) -> Self {
        self.popup = self.popup.align(align);
        self
    }

    pub fn align_offset(mut self, offset: f32) -> Self {
        self.popup = self.popup.align_offset(offset);
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.popup = self.popup.side_offset(offset);
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.popup = self.popup.child(child);
        self
    }

    pub fn placement_value(&self) -> PopupPlacement {
        self.popup.placement_value()
    }
}

impl RenderOnce for MenuSubPopup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self.popup, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn menu_popup_defaults_and_submenu_placement() {
        let popup = MenuPopup::new("menu")
            .side(PopupSide::Bottom)
            .align(PopupAlign::Center)
            .side_offset(4.0)
            .width(MenuWidth::Content);
        let placement = popup.placement_value();
        assert_eq!(placement.side, PopupSide::Bottom);
        assert_eq!(placement.align, PopupAlign::Center);
        assert_eq!(placement.side_offset, 4.0);
        assert_eq!(popup.width, MenuWidth::Content);

        let submenu = MenuSubPopup::new("sub").align_offset(-5.0);
        assert_eq!(submenu.placement_value().side, PopupSide::InlineEnd);
        assert_eq!(submenu.placement_value().align, PopupAlign::Start);
        assert_eq!(submenu.placement_value().align_offset, -5.0);
    }

    #[test]
    fn popup_state_retains_placement_while_closing() {
        let mut state = MenuPopupState::new(
            PopupPlacement::default()
                .side(PopupSide::Top)
                .align(PopupAlign::End),
        );
        state.set_open(true);
        let open_placement = state.effective_placement();
        assert_eq!(open_placement.side, PopupSide::Top);
        state.placement = PopupPlacement::default();
        state.set_open(false);
        assert_eq!(state.effective_placement().side, PopupSide::Top);
        assert_eq!(state.effective_placement().align, PopupAlign::End);
    }

    #[test]
    fn menu_items_keep_web_props() {
        let item = MenuItem::new("item", "Delete")
            .variant(MenuItemVariant::Destructive)
            .inset(true)
            .density(MenuDensity::Touch)
            .disabled(true)
            .shortcut("⌘⌫")
            .detail("Now")
            .on_click(|_, _, _| {});
        assert_eq!(item.label_text(), "Delete");
        assert_eq!(item.variant, MenuItemVariant::Destructive);
        assert!(item.inset);
        assert_eq!(item.density, MenuDensity::Touch);
        assert!(item.disabled);
        assert_eq!(item.shortcut.as_deref(), Some("⌘⌫"));
        assert_eq!(item.detail.as_deref(), Some("Now"));
        assert!(item.on_click.is_some());

        let checkbox = MenuCheckboxItem::new("check", "Show archived", true)
            .variant(MenuCheckboxVariant::Switch);
        assert!(checkbox.checked_value());
        assert_eq!(checkbox.variant, MenuCheckboxVariant::Switch);
        let radio = MenuRadioItem::new("radio", "Weekly", true).hide_indicator(true);
        assert!(radio.checked_value());
        assert!(radio.hide_indicator);
        let group = MenuRadioGroup::new("group", "weekly")
            .child(MenuRadioItem::new("weekly", "Weekly", true));
        assert!(group.checked("weekly"));
        assert!(!group.checked("daily"));
    }

    #[test]
    fn shortcut_detail_and_subtrigger_keep_copy() {
        assert_eq!(MenuShortcut::new("⌘K").label_text(), "⌘K");
        assert_eq!(MenuItemDetail::new("09:30").label_text(), "09:30");
        let trigger = MenuSubTrigger::new("more", "More")
            .inset(true)
            .density(MenuDensity::Touch)
            .open(true);
        assert!(trigger.open);
        assert!(trigger.inset);
        assert_eq!(trigger.density, MenuDensity::Touch);
        assert!(
            MenuGroup::new("g")
                .child(MenuGroupLabel::new("Label").inset(true))
                .children
                .len()
                == 1
        );
        assert!(MenuSeparator::new("sep").id == "sep");
        assert!(
            Menu::new("menu")
                .open(true)
                .on_open_change(|_, _, _| {})
                .open
        );
    }
}

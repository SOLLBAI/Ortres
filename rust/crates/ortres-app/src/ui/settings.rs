use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::{Button, ButtonSize, ButtonVariant};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Where a settings value currently comes from.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum InheritanceState {
    #[default]
    Default,
    Environment,
    Project,
    ConfigFile,
    Mixed,
}

impl InheritanceState {
    pub fn is_override(self) -> bool {
        matches!(self, Self::Project | Self::Mixed)
    }

    pub fn shows_marker(self) -> bool {
        matches!(self, Self::Project | Self::ConfigFile | Self::Mixed)
    }
}

/// The outer page wrapper for a settings screen.
#[derive(IntoElement)]
pub struct SettingsPageContainer {
    id: SharedString,
    children: Vec<AnyElement>,
    measure: Option<ScrollHandle>,
}

impl SettingsPageContainer {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            children: Vec::new(),
            measure: None,
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn len(&self) -> usize {
        self.children.len()
    }

    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// Lets `handle` tell where each child lies, to scroll to one.
    pub fn measured(mut self, handle: &ScrollHandle) -> Self {
        self.measure = Some(handle.clone());
        self
    }
}

impl RenderOnce for SettingsPageContainer {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_8()
            .w_full()
            .max_w(px(896.))
            .mx_auto()
            .px_6()
            .pt_6()
            .pb_12()
            .when_some(self.measure.as_ref(), |page, handle| {
                page.track_scroll(handle)
            })
            .children(self.children)
            .into_any_element()
    }
}

/// Section presentation.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SettingsSectionVariant {
    #[default]
    Grouped,
    Plain,
}

/// A titled settings section.
#[derive(IntoElement)]
pub struct SettingsSection {
    id: SharedString,
    title: SharedString,
    hide_title: bool,
    variant: SettingsSectionVariant,
    collapsible: bool,
    open: bool,
    icon: Option<IconName>,
    title_action: Option<AnyElement>,
    header_action: Option<AnyElement>,
    children: Vec<AnyElement>,
}

/// The bordered card that holds settings rows, with a line between them.
fn grouped(children: Vec<AnyElement>, divided: bool, cx: &App) -> Div {
    let line = cx.theme().border.opacity(0.5);
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(cx.theme().border.opacity(0.6))
        .bg(cx.theme().popover.opacity(0.4))
        .children(children.into_iter().enumerate().map(move |(index, child)| {
            div()
                .w_full()
                .when(divided && index > 0, |this| {
                    this.border_t_1().border_color(line)
                })
                .child(child)
        }))
}

impl SettingsSection {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            hide_title: false,
            variant: SettingsSectionVariant::Grouped,
            collapsible: false,
            open: true,
            icon: None,
            title_action: None,
            header_action: None,
            children: Vec::new(),
        }
    }

    pub fn hide_title(mut self, hide_title: bool) -> Self {
        self.hide_title = hide_title;
        self
    }

    pub fn variant(mut self, variant: SettingsSectionVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn collapsible(mut self, collapsible: bool) -> Self {
        self.collapsible = collapsible;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Right after the title.
    pub fn title_action(mut self, action: impl IntoElement) -> Self {
        self.title_action = Some(action.into_any_element());
        self
    }

    /// A control at the right end of the title line.
    pub fn header_action(mut self, action: impl IntoElement) -> Self {
        self.header_action = Some(action.into_any_element());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for SettingsSection {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut section = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full();
        if !self.hide_title {
            let mut heading = div().flex().items_center().gap_2().min_h_7().px_4();
            if let Some(icon) = self.icon {
                heading = heading.child(gpui_kit::component::Icon::new(icon));
            }
            heading = heading.child(
                div()
                    .text_base()
                    .line_height(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(self.title),
            );
            heading = heading.children(self.title_action);
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(heading)
                    .when_some(self.header_action, |this, action| {
                        this.child(div().flex_none().pr_4().child(action))
                    }),
            );
        }
        if !self.collapsible || self.open {
            let body = if self.variant == SettingsSectionVariant::Grouped {
                grouped(self.children, true, cx)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w_full()
                    .children(self.children)
            };
            section = section.child(body);
        }
        section.into_any_element()
    }
}

/// Settings group presentation.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SettingsGroupVariant {
    #[default]
    Grouped,
    Plain,
}

/// A group of settings rows.
#[derive(IntoElement)]
pub struct SettingsGroup {
    id: SharedString,
    variant: SettingsGroupVariant,
    divided: bool,
    children: Vec<AnyElement>,
}

impl SettingsGroup {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            variant: SettingsGroupVariant::Grouped,
            divided: true,
            children: Vec::new(),
        }
    }

    pub fn variant(mut self, variant: SettingsGroupVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn divided(mut self, divided: bool) -> Self {
        self.divided = divided;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for SettingsGroup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let group = if self.variant == SettingsGroupVariant::Grouped {
            grouped(self.children, self.divided, cx)
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .children(self.children)
        };
        group.id(ElementId::Name(self.id)).into_any_element()
    }
}

/// A message shown above controls that cannot be changed right now.
#[derive(IntoElement)]
pub struct SettingsUnavailableGroup {
    id: SharedString,
    message: SharedString,
    children: Vec<AnyElement>,
}

impl SettingsUnavailableGroup {
    pub fn new(id: impl Into<SharedString>, message: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            children: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for SettingsUnavailableGroup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .child(self.message),
            )
            .child(div().opacity(0.6).children(self.children))
            .into_any_element()
    }
}

/// One settings row: title, description, status, control and reset affordance.
#[derive(IntoElement)]
pub struct SettingsRow {
    id: SharedString,
    title: SharedString,
    title_prefix: Option<AnyElement>,
    title_suffix: Option<AnyElement>,
    description: Option<SharedString>,
    status: Option<SharedString>,
    control: Option<AnyElement>,
    reset_action: Option<AnyElement>,
    inheritance: InheritanceState,
    managed: bool,
    managed_tooltip: Option<SharedString>,
    mixed: bool,
    unavailable: bool,
    nested: Vec<AnyElement>,
    below: Vec<AnyElement>,
}

impl SettingsRow {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            title_prefix: None,
            title_suffix: None,
            description: None,
            status: None,
            control: None,
            reset_action: None,
            inheritance: InheritanceState::Default,
            managed: false,
            managed_tooltip: None,
            mixed: false,
            unavailable: false,
            nested: Vec::new(),
            below: Vec::new(),
        }
    }

    /// Shown on the title line after the title, such as a version number.
    /// A mark before the title; the description is indented to line up with the title.
    pub fn title_prefix(mut self, prefix: impl IntoElement) -> Self {
        self.title_prefix = Some(prefix.into_any_element());
        self
    }

    pub fn title_suffix(mut self, suffix: impl IntoElement) -> Self {
        self.title_suffix = Some(suffix.into_any_element());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn status(mut self, status: impl Into<SharedString>) -> Self {
        self.status = Some(status.into());
        self
    }

    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }

    pub fn reset_action(mut self, action: impl IntoElement) -> Self {
        self.reset_action = Some(action.into_any_element());
        self
    }

    pub fn inheritance(mut self, inheritance: InheritanceState) -> Self {
        self.inheritance = inheritance;
        self
    }

    pub fn managed(mut self, managed: bool, tooltip: Option<impl Into<SharedString>>) -> Self {
        self.managed = managed;
        self.managed_tooltip = tooltip.map(Into::into);
        self
    }

    pub fn mixed(mut self, mixed: bool) -> Self {
        self.mixed = mixed;
        self
    }

    pub fn unavailable(mut self, unavailable: bool) -> Self {
        self.unavailable = unavailable;
        self
    }

    /// Content under the row across its width, such as a list the row manages.
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.below.push(child.into_any_element());
        self
    }

    /// Rows that belong to this setting, set off under it by a line.
    pub fn nested(mut self, child: impl IntoElement) -> Self {
        self.nested.push(child.into_any_element());
        self
    }

    pub fn shows_reset(&self) -> bool {
        !self.managed && !self.unavailable && self.reset_action.is_some()
    }
}

impl RenderOnce for SettingsRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let shows_reset = self.shows_reset();
        let shows_marker = self.inheritance.shows_marker() || self.mixed;
        let managed = self.managed;
        // Below this width the control moves under the text.
        // No basis of its own, or a long description would push the control under the text.
        let mut text = div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .flex_basis(px(0.))
            .min_w(px(200.));
        let indented = self.title_prefix.is_some();
        let mut title = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h_5()
            .text_sm()
            .line_height(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().foreground)
            .children(self.title_prefix)
            .child(self.title)
            .children(self.title_suffix);
        if shows_marker {
            title = title.child(
                div()
                    .rounded(px(4.))
                    .px(px(4.))
                    .py(px(1.))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .bg(cx.theme().muted)
                    .child(format!("{:?}", self.inheritance).to_lowercase()),
            );
        }
        if shows_reset && let Some(reset) = self.reset_action {
            title = title.child(reset);
        }
        text = text.child(title);
        if let Some(description) = self.description {
            text = text.child(
                div()
                    .max_w(px(672.))
                    .when(indented, |it| it.pl(px(22.)))
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(cx.theme().muted_foreground)
                    .child(description),
            );
        }
        if let Some(status) = self.status {
            text = text.child(
                div()
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            );
        }
        let mut right = div().flex().flex_none().max_w_full().items_center().gap_2();
        if let Some(control) = self.control {
            right = right.child(div().when(managed, |this| this.opacity(0.5)).child(control));
        }
        if managed {
            let mut lock = Button::new(format!("{}-managed", self.id))
                .label("Managed")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm);
            if let Some(tooltip) = self.managed_tooltip {
                lock = lock.tooltip(tooltip);
            }
            right = right.child(lock);
        }
        div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_8()
            .gap_y_3()
            .w_full()
            .px_4()
            .py_3()
            .when(self.unavailable, |this| this.opacity(0.6))
            .child(text)
            .child(right)
            .when(!self.below.is_empty(), |this| {
                this.child(div().w_full().children(self.below))
            })
            .when(!self.nested.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .border_l_2()
                        .border_color(cx.theme().border.opacity(0.6))
                        .children(self.nested),
                )
            })
            .into_any_element()
    }
}

/// The reset control shown for an overridden setting.
#[derive(IntoElement)]
pub struct SettingResetButton {
    id: SharedString,
    aria_label: SharedString,
    disabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl SettingResetButton {
    pub fn new(id: impl Into<SharedString>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            disabled: false,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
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

impl RenderOnce for SettingResetButton {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut button = Button::new(self.id)
            .icon(IconName::Undo2)
            .aria_label(self.aria_label)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconMicro)
            .disabled(self.disabled)
            .tooltip(self.tooltip.unwrap_or_else(|| "Reset to default".into()));
        if let Some(handler) = self.on_click {
            button = button.on_click(move |event, window, cx| handler(event, window, cx));
        }
        button.into_any_element()
    }
}

/// A small information control that explains an organization-managed policy.
#[derive(IntoElement)]
pub struct PolicyTooltip {
    id: SharedString,
    tooltip: SharedString,
    label: SharedString,
}

impl PolicyTooltip {
    pub fn new(id: impl Into<SharedString>, tooltip: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            tooltip: tooltip.into(),
            label: "Policy".into(),
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }
}

impl RenderOnce for PolicyTooltip {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        Button::new(self.id)
            .label(self.label)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Sm)
            .tooltip(self.tooltip)
            .into_any_element()
    }
}

/// A collapsible group of settings with a one-line summary while folded.
#[derive(IntoElement)]
pub struct FoldedSettingsSection {
    id: SharedString,
    title: SharedString,
    summary: Option<SharedString>,
    open: bool,
    children: Vec<AnyElement>,
    collapsed_content: Option<AnyElement>,
}

impl FoldedSettingsSection {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            summary: None,
            open: false,
            children: Vec::new(),
            collapsed_content: None,
        }
    }

    pub fn summary(mut self, summary: impl Into<SharedString>) -> Self {
        self.summary = Some(summary.into());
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

    pub fn collapsed_content(mut self, content: impl IntoElement) -> Self {
        self.collapsed_content = Some(content.into_any_element());
        self
    }
}

impl RenderOnce for FoldedSettingsSection {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut section = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title),
                    )
                    .when_some(self.summary, |this, summary| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(summary),
                        )
                    }),
            );
        if self.open {
            section = section.children(self.children);
        } else if let Some(collapsed) = self.collapsed_content {
            section = section.child(collapsed);
        }
        section.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn inheritance_decides_marker_and_reset() {
        assert!(!InheritanceState::Default.is_override());
        assert!(!InheritanceState::Default.shows_marker());
        assert!(InheritanceState::Project.is_override());
        assert!(InheritanceState::Project.shows_marker());
        assert!(InheritanceState::ConfigFile.shows_marker());
        assert!(InheritanceState::Mixed.is_override());

        let row = SettingsRow::new("theme", "Theme")
            .inheritance(InheritanceState::Project)
            .reset_action(SettingResetButton::new("reset-theme", "Reset theme"));
        assert!(row.shows_reset());
        let managed = row.managed(true, Some("Managed by your organization"));
        assert!(!managed.shows_reset());
        let unavailable = SettingsRow::new("disabled", "Disabled").unavailable(true);
        assert!(!unavailable.shows_reset());
        let changed = SettingsRow::new("order", "Order")
            .reset_action(SettingResetButton::new("reset-order", "Reset order"));
        assert!(changed.shows_reset(), "a changed preference can be reset");
    }

    #[test]
    fn sections_and_groups_keep_children_and_open_state() {
        let section = SettingsSection::new("general", "General")
            .collapsible(true)
            .open(false)
            .variant(SettingsSectionVariant::Plain);
        assert!(section.collapsible && !section.open);
        assert_eq!(section.variant, SettingsSectionVariant::Plain);

        let group = SettingsGroup::new("g")
            .divided(false)
            .variant(SettingsGroupVariant::Plain);
        assert!(!group.divided);

        let folded = FoldedSettingsSection::new("advanced", "Advanced")
            .summary("3 settings")
            .open(true);
        assert!(folded.open);
        assert_eq!(folded.summary.as_deref(), Some("3 settings"));
    }
}

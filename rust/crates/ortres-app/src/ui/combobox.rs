use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::closing_positioner::{ClosingPositioner, PopupAlign, PopupPlacement, PopupSide};
use super::control::Control as _;

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ComboboxSize {
    Sm,
    #[default]
    Default,
    Lg,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComboboxOption {
    pub value: SharedString,
    pub label: SharedString,
    pub description: Option<SharedString>,
    pub disabled: bool,
}

impl ComboboxOption {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description: None,
            disabled: false,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// The web combobox filter: case-insensitive label/description match over the option label.
pub fn combobox_filter<'a>(options: &'a [ComboboxOption], query: &str) -> Vec<&'a ComboboxOption> {
    let needle = query.trim().to_lowercase();
    options
        .iter()
        .filter(|option| needle.is_empty() || option.label.to_lowercase().contains(&needle))
        .collect()
}

/// Selection, query and open state shared by the combobox parts.
#[derive(Clone, Debug)]
pub struct ComboboxState {
    pub options: Vec<ComboboxOption>,
    pub value: Option<SharedString>,
    pub values: BTreeSet<SharedString>,
    pub query: SharedString,
    pub open: bool,
    pub multiple: bool,
    pub highlighted: Option<SharedString>,
    pub placement: PopupPlacement,
    pub closing: ClosingPositioner,
}

impl ComboboxState {
    pub fn single(options: Vec<ComboboxOption>, value: Option<SharedString>) -> Self {
        Self {
            options,
            value,
            values: BTreeSet::new(),
            query: SharedString::default(),
            open: false,
            multiple: false,
            highlighted: None,
            placement: PopupPlacement::default().align(PopupAlign::Start),
            closing: ClosingPositioner::new(),
        }
    }

    pub fn multiple(options: Vec<ComboboxOption>, values: BTreeSet<SharedString>) -> Self {
        Self {
            values,
            multiple: true,
            ..Self::single(options, None)
        }
    }

    pub fn filtered(&self) -> Vec<&ComboboxOption> {
        combobox_filter(&self.options, &self.query)
    }

    pub fn is_selected(&self, value: &str) -> bool {
        if self.multiple {
            self.values
                .iter()
                .any(|selected| selected.as_ref() == value)
        } else {
            self.value.as_deref() == Some(value)
        }
    }

    pub fn select(&mut self, value: &str) {
        let Some(option) = self
            .options
            .iter()
            .find(|option| option.value.as_ref() == value)
        else {
            return;
        };
        if option.disabled {
            return;
        }
        if self.multiple {
            let key: SharedString = option.value.clone();
            if !self.values.remove(&key) {
                self.values.insert(key);
            }
        } else {
            self.value = Some(option.value.clone());
            self.open = false;
        }
        self.query = SharedString::default();
    }

    pub fn clear(&mut self) {
        self.value = None;
        self.values.clear();
        self.query = SharedString::default();
    }

    pub fn effective_placement(&mut self) -> PopupPlacement {
        self.closing.placement_for(self.open, self.placement)
    }

    pub fn highlighted_label(&self) -> Option<&SharedString> {
        let value = self.highlighted.as_ref()?;
        self.options
            .iter()
            .find(|option| &option.value == value)
            .map(|option| &option.label)
    }
}

#[derive(IntoElement)]
pub struct Combobox {
    id: SharedString,
    children: Vec<AnyElement>,
}

impl Combobox {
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

impl RenderOnce for Combobox {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut root = div().id(ElementId::Name(self.id)).flex().flex_col();
        for child in self.children {
            root = root.child(child);
        }
        root
    }
}

#[derive(IntoElement)]
pub struct ComboboxInput {
    id: SharedString,
    query: SharedString,
    placeholder: Option<SharedString>,
    show_trigger: bool,
    show_clear: bool,
    size: ComboboxSize,
    disabled: bool,
}

impl ComboboxInput {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            query: SharedString::default(),
            placeholder: None,
            show_trigger: true,
            show_clear: false,
            size: ComboboxSize::Default,
            disabled: false,
        }
    }

    pub fn query(mut self, query: impl Into<SharedString>) -> Self {
        self.query = query.into();
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn show_trigger(mut self, show: bool) -> Self {
        self.show_trigger = show;
        self
    }

    pub fn show_clear(mut self, show: bool) -> Self {
        self.show_clear = show;
        self
    }

    pub fn size(mut self, size: ComboboxSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for ComboboxInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut field = div()
            .id(ElementId::Name(self.id))
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .px_2()
            .when(self.size == ComboboxSize::Sm, |this| this.py_1())
            .when(self.size != ComboboxSize::Sm, |this| this.py_2())
            .when(self.disabled, |this| this.opacity(0.64))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(if self.query.is_empty() {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    })
                    .child(if self.query.is_empty() {
                        self.placeholder.unwrap_or_default()
                    } else {
                        self.query
                    }),
            );
        if self.show_clear {
            field = field.child(Icon::new(IconName::Close).text_color(theme.muted_foreground));
        }
        if self.show_trigger {
            field = field.child(Icon::new(IconName::Search).text_color(theme.muted_foreground));
        }
        field
    }
}

#[derive(IntoElement)]
pub struct ComboboxSearchInput {
    input: ComboboxInput,
}

impl ComboboxSearchInput {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            input: ComboboxInput::new(id)
                .show_trigger(false)
                .size(ComboboxSize::Sm),
        }
    }

    pub fn query(mut self, query: impl Into<SharedString>) -> Self {
        self.input = self.input.query(query);
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.input = self.input.placeholder(placeholder);
        self
    }
}

impl RenderOnce for ComboboxSearchInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self.input, window, cx)
    }
}

#[derive(IntoElement)]
pub struct ComboboxPopup {
    id: SharedString,
    placement: PopupPlacement,
    open: bool,
    children: Vec<AnyElement>,
}

impl ComboboxPopup {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            placement: PopupPlacement::default().align(PopupAlign::Start),
            open: true,
            children: Vec::new(),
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

impl RenderOnce for ComboboxPopup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let mut popup = div()
            .id(ElementId::Name(self.id))
            .relative()
            .flex()
            .flex_col()
            .max_h(px(368.))
            .overflow_y_scroll()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_color(theme.foreground)
            .p_1();
        for child in self.children {
            popup = popup.child(child);
        }
        popup.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct ComboboxTrigger {
    id: SharedString,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl ComboboxTrigger {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            disabled: false,
            on_click: None,
        }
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
}

impl RenderOnce for ComboboxTrigger {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut trigger = div()
            .id(ElementId::Name(self.id))
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_color(cx.theme().muted_foreground)
            .when(self.disabled, |this| this.opacity(0.64))
            .child(Icon::new(IconName::Search));
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            trigger = trigger.on_click(move |event, window, cx| handler(event, window, cx));
        }
        trigger
    }
}

#[derive(IntoElement)]
pub struct ComboboxItem {
    id: SharedString,
    label: SharedString,
    selected: bool,
    disabled: bool,
    selected_fill: bool,
    hide_indicator: bool,
    on_click: Option<ClickHandler>,
}

impl ComboboxItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            selected: false,
            disabled: false,
            selected_fill: true,
            hide_indicator: false,
            on_click: None,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn selected_fill(mut self, selected_fill: bool) -> Self {
        self.selected_fill = selected_fill;
        self
    }

    pub fn hide_indicator(mut self, hide_indicator: bool) -> Self {
        self.hide_indicator = hide_indicator;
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

impl RenderOnce for ComboboxItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id))
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(28.))
            .rounded_sm()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(theme.foreground)
            .when(self.selected && self.selected_fill, |this| {
                this.bg(theme.foreground.opacity(0.06))
            })
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(theme.foreground.opacity(0.09)))
            })
            .when(!self.disabled, |this| {
                this.control(Role::ListBoxOption, self.label.clone(), cx)
            })
            .aria_selected(self.selected)
            .child(div().min_w_0().flex_1().truncate().child(self.label));
        if self.selected && !self.hide_indicator {
            row = row.child(Icon::new(IconName::Check).text_color(theme.muted_foreground));
        }
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[derive(IntoElement)]
pub struct ComboboxEmpty {
    label: SharedString,
}

impl ComboboxEmpty {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for ComboboxEmpty {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .p_2()
            .text_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(self.label)
    }
}

#[derive(IntoElement)]
pub struct ComboboxList {
    id: SharedString,
    children: Vec<AnyElement>,
}

impl ComboboxList {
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

impl RenderOnce for ComboboxList {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut list = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .px_1()
            .py_1();
        for child in self.children {
            list = list.child(child);
        }
        list
    }
}

#[derive(IntoElement)]
pub struct ComboboxClear {
    id: SharedString,
    on_click: Option<ClickHandler>,
}

impl ComboboxClear {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            on_click: None,
        }
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ComboboxClear {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut button = div()
            .id(ElementId::Name(self.id))
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(IconName::Close));
        if let Some(handler) = self.on_click {
            button = button.on_click(move |event, window, cx| handler(event, window, cx));
        }
        button
    }
}

#[derive(IntoElement)]
pub struct ComboboxStatus {
    label: SharedString,
}

impl ComboboxStatus {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for ComboboxStatus {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(self.label)
    }
}

/// Alias used by the web file.
pub fn use_combobox_filter<'a>(
    options: &'a [ComboboxOption],
    query: &str,
) -> Vec<&'a ComboboxOption> {
    combobox_filter(options, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn options() -> Vec<ComboboxOption> {
        vec![
            ComboboxOption::new("github", "GitHub"),
            ComboboxOption::new("gitlab", "GitLab").description("self hosted"),
            ComboboxOption::new("gitea", "Gitea").disabled(true),
        ]
    }

    #[test]
    fn filter_matches_case_insensitively() {
        let options = options();
        assert_eq!(combobox_filter(&options, "").len(), 3);
        assert_eq!(combobox_filter(&options, "  GIT ").len(), 3);
        assert_eq!(combobox_filter(&options, "lab")[0].value, "gitlab");
        assert_eq!(use_combobox_filter(&options, "te").len(), 1);
        assert!(combobox_filter(&options, "missing").is_empty());
    }

    #[test]
    fn single_selection_closes_and_ignores_disabled() {
        let mut state = ComboboxState::single(options(), None);
        state.open = true;
        state.select("gitea");
        assert_eq!(state.value, None);
        state.select("ghost");
        assert_eq!(state.value, None);
        state.query = "git".into();
        state.select("gitlab");
        assert_eq!(state.value.as_deref(), Some("gitlab"));
        assert!(!state.open);
        assert_eq!(state.query, "");
        assert!(state.is_selected("gitlab"));
        assert!(!state.is_selected("github"));
        state.clear();
        assert_eq!(state.value, None);
    }

    #[test]
    fn multiple_selection_toggles_and_stays_open() {
        let mut initial = BTreeSet::new();
        initial.insert(SharedString::from("github"));
        let mut state = ComboboxState::multiple(options(), initial);
        assert!(state.is_selected("github"));
        state.open = true;
        state.select("gitlab");
        assert!(state.values.contains(&SharedString::from("gitlab")));
        assert!(state.open);
        state.select("github");
        assert!(!state.values.contains(&SharedString::from("github")));
        state.select("gitea");
        assert!(!state.values.contains(&SharedString::from("gitea")));
        state.clear();
        assert!(state.values.is_empty());
    }

    #[test]
    fn placement_and_highlight_keep_web_defaults() {
        let mut state = ComboboxState::single(options(), None);
        assert_eq!(state.placement.side, PopupSide::Bottom);
        assert_eq!(state.placement.align, PopupAlign::Start);
        assert_eq!(state.placement.side_offset, 4.0);
        state.open = true;
        assert_eq!(state.effective_placement(), state.placement);
        state.placement.side = PopupSide::Top;
        assert_eq!(state.effective_placement().side, PopupSide::Top);
        state.open = false;
        state.placement = PopupPlacement::default();
        assert_eq!(state.effective_placement().side, PopupSide::Top);
        state.highlighted = Some("gitlab".into());
        assert_eq!(
            state.highlighted_label().map(|s| s.as_ref()),
            Some("GitLab")
        );
    }

    #[test]
    fn builders_keep_props() {
        let input = ComboboxInput::new("search")
            .query("git")
            .placeholder("Choose…")
            .show_trigger(false)
            .show_clear(true)
            .size(ComboboxSize::Sm)
            .disabled(true);
        assert!(input.show_clear);
        assert!(!input.show_trigger);
        assert!(input.disabled);
        let item = ComboboxItem::new("opt", "GitHub")
            .selected(true)
            .selected_fill(false)
            .hide_indicator(true);
        assert!(item.selected);
        assert!(!item.selected_fill);
        assert!(item.hide_indicator);
        let popup = ComboboxPopup::new("popup")
            .side(PopupSide::Top)
            .align(PopupAlign::End);
        assert_eq!(popup.placement_value().side, PopupSide::Top);
        assert_eq!(popup.placement_value().align, PopupAlign::End);
        assert_eq!(ComboboxEmpty::new("Nothing found").label, "Nothing found");
        assert_eq!(ComboboxStatus::new("Loading…").label, "Loading…");
    }
}

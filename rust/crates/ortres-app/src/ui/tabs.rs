use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::control::Control as _;

type ChangeHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

fn tab_click(
    handler: &Option<ChangeHandler>,
    id: &str,
    event: &ClickEvent,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(handler) = handler {
        handler(id, window, cx);
    }
    let _ = event;
}

/// The underline tabs from `TrackerTabs.tsx` (`role="tablist"`, active border and label colours).
#[derive(IntoElement)]
pub struct Tabs {
    id: SharedString,
    tabs: Vec<TabItem>,
    active: SharedString,
    aria_label: Option<SharedString>,
    on_change: Option<ChangeHandler>,
}

#[derive(Clone)]
pub struct TabItem {
    pub id: SharedString,
    pub label: SharedString,
    pub icon: Option<Icon>,
}

impl TabItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
        }
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }
}

impl Tabs {
    pub fn new(
        id: impl Into<SharedString>,
        tabs: Vec<TabItem>,
        active: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            tabs,
            active: active.into(),
            aria_label: None,
            on_change: None,
        }
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_change(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    pub fn active(&self) -> &SharedString {
        &self.active
    }

    pub fn tabs(&self) -> &[TabItem] {
        &self.tabs
    }

    pub fn aria_label_text(&self) -> Option<&SharedString> {
        self.aria_label.as_ref()
    }
}

impl RenderOnce for Tabs {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut row = div()
            .id(ElementId::Name(self.id.clone()))
            .flex()
            .items_stretch()
            .gap_5()
            .self_stretch()
            .role(Role::TabList);
        if let Some(label) = self.aria_label {
            row = row.aria_label(label);
        }
        let base_id = self.id.clone();
        for (index, tab) in self.tabs.into_iter().enumerate() {
            let active = tab.id == self.active;
            let click_id = tab.id.clone();
            let handler = self.on_change.clone();
            let mut button = div()
                .id(ElementId::Name(
                    format!("{}-{}-{}", base_id, tab.id, index).into(),
                ))
                .flex()
                .items_center()
                .gap_2()
                .px_1()
                .border_b_2()
                .cursor_pointer()
                .text_sm()
                .whitespace_nowrap()
                .when(active, |this| {
                    this.border_color(theme.foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                })
                .control(Role::Tab, tab.label.clone(), cx)
                .aria_selected(active)
                .when(!active, |this| {
                    this.border_color(transparent_black())
                        .text_color(theme.muted_foreground)
                        .hover(|style| {
                            style
                                .border_color(theme.border)
                                .text_color(theme.foreground)
                        })
                })
                .on_click(move |event, window, cx| {
                    tab_click(&handler, &click_id, event, window, cx);
                });
            if let Some(icon) = tab.icon {
                button = button.child(icon.size_4());
            }
            button = button.child(tab.label);
            row = row.child(button);
        }
        row.into_any_element()
    }
}

/// The segmented pill tabs from `WorkspaceChrome.tsx`.
#[derive(IntoElement)]
pub struct SegmentedTabs {
    id: SharedString,
    tabs: Vec<SegmentedTab>,
    value: SharedString,
    fit: bool,
    compact: bool,
    aria_label: Option<SharedString>,
    on_change: Option<ChangeHandler>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SegmentedTab {
    pub id: SharedString,
    pub label: SharedString,
    pub badge: Option<SharedString>,
}

impl SegmentedTab {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            badge: None,
        }
    }

    pub fn badge(mut self, badge: impl Into<SharedString>) -> Self {
        self.badge = Some(badge.into());
        self
    }
}

impl SegmentedTabs {
    pub fn new(
        id: impl Into<SharedString>,
        tabs: Vec<SegmentedTab>,
        value: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            tabs,
            value: value.into(),
            fit: false,
            compact: false,
            aria_label: None,
            on_change: None,
        }
    }

    pub fn fit(mut self, fit: bool) -> Self {
        self.fit = fit;
        self
    }

    /// The workspace's own: 26 px high with 10 px words.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_change(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    pub fn value(&self) -> &SharedString {
        &self.value
    }

    pub fn fit_value(&self) -> bool {
        self.fit
    }
}

impl RenderOnce for SegmentedTabs {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut list = div()
            .id(ElementId::Name(self.id.clone()))
            .flex()
            .items_center()
            .gap(px(if self.compact { 2. } else { 4. }))
            .rounded_lg()
            .bg(theme.muted.opacity(if self.compact { 0.45 } else { 0.6 }))
            .p(px(if self.compact { 2. } else { 4. }))
            .when(!self.fit, |this| this.w_full())
            .role(Role::TabList);
        if let Some(label) = self.aria_label {
            list = list.aria_label(label);
        }
        let base_id = self.id.clone();
        for (index, tab) in self.tabs.into_iter().enumerate() {
            let active = tab.id == self.value;
            let click_id = tab.id.clone();
            let handler = self.on_change.clone();
            let mut button = div()
                .id(ElementId::Name(format!("{}-{}", base_id, index).into()))
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .px_2()
                .rounded_md()
                .whitespace_nowrap()
                .map(|this| {
                    if self.compact {
                        this.h(px(22.)).text_size(px(10.)).line_height(px(14.))
                    } else {
                        this.py_1().text_xs()
                    }
                })
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(theme.background)
                        .text_color(theme.foreground)
                        .shadow_sm()
                })
                .when(!active, |this| {
                    this.text_color(theme.muted_foreground)
                        .hover(|style| style.text_color(theme.foreground))
                })
                .control(Role::Tab, tab.label.clone(), cx)
                .aria_selected(active)
                .on_click(move |event, window, cx| {
                    tab_click(&handler, &click_id, event, window, cx);
                })
                .child(tab.label);
            if let Some(badge) = tab.badge {
                button = button.child(
                    div()
                        .rounded_full()
                        .bg(theme.muted)
                        .map(|this| {
                            if self.compact {
                                this.px(px(6.)).text_size(px(8.)).line_height(px(8.))
                            } else {
                                this.px_2().text_xs()
                            }
                        })
                        .text_color(theme.muted_foreground)
                        .child(badge),
                );
            }
            list = list.child(button.test_support());
        }
        div()
            .flex()
            .min_w_0()
            .max_w_full()
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::IconName;

    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn underline_tabs_keep_active_and_items() {
        let tabs = Tabs::new(
            "tracker-tabs",
            vec![
                TabItem::new("pull-requests", "Pull requests").icon(IconName::Search),
                TabItem::new("issues", "Issues"),
            ],
            "issues",
        )
        .aria_label("Pull requests and issues")
        .on_change(|_, _, _| {});
        assert_eq!(tabs.active(), "issues");
        assert_eq!(tabs.tabs().len(), 2);
        assert_eq!(tabs.tabs()[0].label, "Pull requests");
        assert!(tabs.tabs()[0].icon.is_some());
        assert_eq!(
            tabs.aria_label_text().map(|s| s.as_ref()),
            Some("Pull requests and issues")
        );
        assert!(tabs.on_change.is_some());
    }

    #[test]
    fn segmented_tabs_keep_fit_badge_and_value() {
        let tabs = SegmentedTabs::new(
            "segmented",
            vec![
                SegmentedTab::new("one", "One").badge("3"),
                SegmentedTab::new("two", "Two"),
            ],
            "one",
        )
        .fit(true)
        .on_change(|_, _, _| {});
        assert_eq!(tabs.value(), "one");
        assert!(tabs.fit_value());
        assert_eq!(tabs.tabs[0].badge.as_deref(), Some("3"));
        assert_eq!(tabs.tabs[1].badge, None);
        assert!(tabs.on_change.is_some());
    }
}

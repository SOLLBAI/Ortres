use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Button, ButtonSize};

/// The look and meaning of a toast.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ToastType {
    #[default]
    Default,
    Error,
    Info,
    Success,
    Warning,
    Loading,
}

/// Where the toast stack sits.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ToastPosition {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

impl ToastPosition {
    pub fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopCenter | Self::TopRight)
    }
}

/// An action on a toast.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ToastAction {
    pub label: SharedString,
    pub destructive: bool,
}

impl ToastAction {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            destructive: false,
        }
    }

    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }
}

/// The data of one toast.
#[derive(Clone, Debug)]
pub struct ToastData {
    pub id: SharedString,
    pub type_: ToastType,
    pub title: SharedString,
    pub description: Option<SharedString>,
    pub position: ToastPosition,
    pub timeout: Option<Duration>,
    pub dismiss_after_visible_ms: Option<u64>,
    pub thread_id: Option<SharedString>,
    pub hide_copy_button: bool,
    pub copy_text: Option<SharedString>,
    pub action: Option<ToastAction>,
    pub secondary_action: Option<ToastAction>,
    pub expandable_content: Option<SharedString>,
    pub expanded: bool,
    pub visible_ms: u64,
    pub visible: bool,
}

impl ToastData {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            type_: ToastType::Default,
            title: title.into(),
            description: None,
            position: ToastPosition::BottomRight,
            timeout: Some(Duration::from_secs(5)),
            dismiss_after_visible_ms: None,
            thread_id: None,
            hide_copy_button: false,
            copy_text: None,
            action: None,
            secondary_action: None,
            expandable_content: None,
            expanded: false,
            visible_ms: 0,
            visible: true,
        }
    }

    pub fn type_(mut self, type_: ToastType) -> Self {
        self.type_ = type_;
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn position(mut self, position: ToastPosition) -> Self {
        self.position = position;
        self
    }

    pub fn thread_id(mut self, thread_id: impl Into<SharedString>) -> Self {
        self.thread_id = Some(thread_id.into());
        self
    }

    pub fn action(mut self, action: ToastAction) -> Self {
        self.action = Some(action);
        self
    }

    pub fn secondary_action(mut self, action: ToastAction) -> Self {
        self.secondary_action = Some(action);
        self
    }

    pub fn expandable(mut self, content: impl Into<SharedString>) -> Self {
        self.expandable_content = Some(content.into());
        self
    }

    pub fn description_is_long(&self) -> bool {
        self.description
            .as_ref()
            .is_some_and(|description| description.chars().count() > 180)
    }

    pub fn can_copy(&self) -> bool {
        !self.hide_copy_button && self.copy_text.is_some()
    }

    pub fn should_auto_dismiss(&self) -> bool {
        self.type_ != ToastType::Loading
    }
}

/// The computed position of one toast in a stack.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ToastLayout {
    pub offset_y: f32,
    pub visible_index: usize,
    pub height: f32,
    pub collapsed: bool,
}

/// Computes the web app's stacked layout for toasts of the given heights.
pub fn layout_stack(heights: &[f32], frontmost_height: f32) -> Vec<ToastLayout> {
    heights
        .iter()
        .enumerate()
        .map(|(index, height)| {
            let offset_y = if index == 0 {
                match heights.first() {
                    Some(first) if *first > frontmost_height => *first - frontmost_height,
                    _ => 0.,
                }
            } else {
                let sum: f32 = heights[..index].iter().sum();
                sum - frontmost_height
            };
            ToastLayout {
                offset_y: offset_y.max(0.),
                visible_index: index,
                height: *height,
                collapsed: index > 0,
            }
        })
        .collect()
}

/// The shown toast content hides its body when collapsed in a stack.
pub fn should_hide_collapsed_content(visible_index: usize, collapsed: bool) -> bool {
    collapsed && visible_index > 0
}

/// A toast belongs to a thread only when that thread is the active one.
pub fn should_show_for_thread(toast_thread: Option<&str>, active_thread: Option<&str>) -> bool {
    match toast_thread {
        Some(thread) => active_thread == Some(thread),
        None => true,
    }
}

/// Owns the toast list, visibility pause and auto-dismiss timers.
#[derive(Default)]
pub struct ToastManager {
    toasts: Vec<ToastData>,
    expanded: bool,
    visible: bool,
}

impl ToastManager {
    pub fn new() -> Self {
        Self {
            toasts: Vec::new(),
            expanded: false,
            visible: true,
        }
    }

    pub fn push(&mut self, toast: ToastData) {
        self.toasts.retain(|existing| existing.id != toast.id);
        self.toasts.push(toast);
    }

    pub fn dismiss(&mut self, id: &str) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|toast| toast.id != id);
        self.toasts.len() != before
    }

    pub fn clear(&mut self) {
        self.toasts.clear();
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn tick(&mut self, elapsed: Duration) {
        if self.visible {
            for toast in &mut self.toasts {
                toast.visible_ms += elapsed.as_millis() as u64;
            }
        }
        self.toasts.retain(|toast| {
            if !toast.should_auto_dismiss() {
                return true;
            }
            if let Some(ms) = toast.dismiss_after_visible_ms {
                return toast.visible_ms < ms;
            }
            match toast.timeout {
                Some(timeout) => Duration::from_millis(toast.visible_ms) < timeout,
                None => true,
            }
        });
    }

    pub fn toasts(&self) -> &[ToastData] {
        &self.toasts
    }

    pub fn toasts_for_thread(&self, active_thread: Option<&str>) -> Vec<&ToastData> {
        self.toasts
            .iter()
            .filter(|toast| should_show_for_thread(toast.thread_id.as_deref(), active_thread))
            .collect()
    }

    pub fn layout(&self, heights: &[f32], frontmost_height: f32) -> Vec<ToastLayout> {
        let mut layouts = layout_stack(heights, frontmost_height);
        if self.expanded {
            let mut running = 0.;
            for layout in &mut layouts {
                layout.offset_y = 0.;
                layout.collapsed = false;
                running += layout.height;
                let _ = running;
            }
        }
        layouts
    }
}

type ActionHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// One toast view.
#[derive(IntoElement)]
pub struct Toast {
    data: ToastData,
    on_action: Option<ActionHandler>,
}

impl Toast {
    pub fn new(data: ToastData) -> Self {
        Self {
            data,
            on_action: None,
        }
    }

    /// Makes the toast's action a button.
    pub fn on_action(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_action = Some(Rc::new(handler));
        self
    }

    pub fn data(&self) -> &ToastData {
        &self.data
    }

    fn icon(&self) -> Option<IconName> {
        match self.data.type_ {
            ToastType::Error => Some(IconName::Info),
            ToastType::Warning => Some(IconName::Info),
            ToastType::Success => Some(IconName::Check),
            ToastType::Loading | ToastType::Info | ToastType::Default => None,
        }
    }

    fn accent(&self, cx: &App) -> Hsla {
        match self.data.type_ {
            ToastType::Error => cx.theme().danger,
            ToastType::Warning => cx.theme().warning,
            ToastType::Success => cx.theme().success,
            ToastType::Info | ToastType::Loading | ToastType::Default => cx.theme().foreground,
        }
    }
}

impl RenderOnce for Toast {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let accent = self.accent(cx);
        let mut row = div()
            .id(ElementId::Name(self.data.id.clone()))
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .w(px(360.))
            .p_3()
            .rounded(px(10.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground);
        if let Some(icon) = self.icon() {
            row = row.child(Icon::new(icon).text_color(accent));
        }
        let mut body = div().flex().flex_col().gap_1().flex_1();
        body = body.child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(self.data.title.clone()),
        );
        if let Some(description) = self.data.description.clone() {
            if !self.data.expanded && self.data.description_is_long() {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{}…",
                            description.chars().take(180).collect::<String>()
                        )),
                );
            } else {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(description),
                );
            }
        }
        row = row.child(body);
        if let Some(action) = self.data.action {
            if let Some(handler) = self.on_action {
                return row
                    .child(
                        Button::new(format!("{}-action", self.data.id))
                            .label(action.label)
                            .size(ButtonSize::Xs)
                            .on_click(move |event, window, cx| handler(event, window, cx)),
                    )
                    .into_any_element();
            }
            row = row.child(
                div()
                    .text_sm()
                    .text_color(if action.destructive {
                        cx.theme().danger
                    } else {
                        cx.theme().foreground
                    })
                    .child(action.label),
            );
        }
        row.into_any_element()
    }
}

/// A stack of toasts at one position.
#[derive(IntoElement)]
pub struct ToastStack {
    id: SharedString,
    toasts: Vec<ToastData>,
    position: ToastPosition,
    expanded: bool,
}

impl ToastStack {
    pub fn new(id: impl Into<SharedString>, position: ToastPosition) -> Self {
        Self {
            id: id.into(),
            toasts: Vec::new(),
            position,
            expanded: false,
        }
    }

    pub fn toast(mut self, toast: ToastData) -> Self {
        self.toasts.push(toast);
        self
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }
}

impl RenderOnce for ToastStack {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut stack = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_2()
            .when(self.position.is_top(), |this| this.flex_col_reverse());
        if self.expanded {
            for toast in self.toasts {
                stack = stack.child(Toast::new(toast));
            }
        } else if let Some(toast) = self.toasts.into_iter().next_back() {
            stack = stack.child(Toast::new(toast));
        }
        stack.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn timers_pause_while_hidden_and_loading_never_expires() {
        let mut manager = ToastManager::new();
        let mut toast = ToastData::new("saved", "Saved");
        toast.timeout = Some(Duration::from_secs(2));
        manager.push(toast);
        manager.push(ToastData::new("working", "Working").type_(ToastType::Loading));
        manager.set_visible(false);
        manager.tick(Duration::from_secs(10));
        assert_eq!(manager.toasts().len(), 2);
        manager.set_visible(true);
        manager.tick(Duration::from_secs(3));
        assert_eq!(manager.toasts().len(), 1);
        assert_eq!(manager.toasts()[0].id, "working");
    }

    #[test]
    fn thread_scoped_toasts_only_show_for_their_thread() {
        let mut manager = ToastManager::new();
        manager.push(ToastData::new("global", "Global"));
        manager.push(ToastData::new("a", "Thread A").thread_id("a"));
        assert_eq!(manager.toasts_for_thread(Some("b")).len(), 1);
        assert_eq!(manager.toasts_for_thread(Some("a")).len(), 2);
    }

    #[test]
    fn collapsed_content_hides_after_the_frontmost_toast() {
        assert!(!should_hide_collapsed_content(0, true));
        assert!(should_hide_collapsed_content(1, true));
        assert!(!should_hide_collapsed_content(1, false));

        let layouts = layout_stack(&[80., 80., 80.], 80.);
        assert_eq!(layouts[0].offset_y, 0.);
        assert_eq!(layouts[1].offset_y, 0.);
        assert_eq!(layouts[2].offset_y, 80.);
        assert_eq!(layouts[2].visible_index, 2);
    }

    #[test]
    fn description_clamp_copy_and_actions_work() {
        let long = "x".repeat(200);
        let toast = ToastData::new("error", "Request failed")
            .type_(ToastType::Error)
            .description(long)
            .action(ToastAction::new("Retry"))
            .secondary_action(ToastAction::new("Dismiss").destructive(true));
        assert!(toast.description_is_long());
        assert!(!toast.can_copy());
        assert!(toast.action.is_some() && toast.secondary_action.is_some());
    }
}

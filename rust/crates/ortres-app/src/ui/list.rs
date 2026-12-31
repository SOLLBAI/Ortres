use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::control::Control as _;

pub type RowClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The bordered discovery list container from `discovery-list.tsx`.
#[derive(IntoElement)]
pub struct List {
    id: SharedString,
    children: Vec<AnyElement>,
}

impl List {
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

/// Alias matching the web name.
pub type DiscoveryList = List;

impl RenderOnce for List {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut list = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_xl()
            .border_1()
            .border_color(theme.border.opacity(0.7))
            .bg(theme.background);
        for (index, child) in self.children.into_iter().enumerate() {
            if index > 0 {
                list = list.child(div().h_px().w_full().bg(theme.border.opacity(0.6)));
            }
            list = list.child(child);
        }
        list.into_any_element()
    }
}

/// A full-width row from `DiscoveryListRow`: icon, title, description, optional action.
#[derive(IntoElement)]
pub struct ListRow {
    id: SharedString,
    icon: Option<IconName>,
    title: SharedString,
    description: Option<SharedString>,
    action: Option<AnyElement>,
    disabled: bool,
    on_click: Option<RowClickHandler>,
}

impl ListRow {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon: None,
            title: title.into(),
            description: None,
            action: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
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

    pub fn title_text(&self) -> &SharedString {
        &self.title
    }

    pub fn disabled_value(&self) -> bool {
        self.disabled
    }
}

/// Alias matching the web name.
pub type DiscoveryListRow = ListRow;

impl RenderOnce for ListRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let title = self.title.clone();
        let clicked = self.on_click.is_some() && !self.disabled;
        let mut row = div()
            .id(ElementId::Name(self.id))
            .flex()
            .w_full()
            .items_center()
            .gap_3()
            .px_3()
            .py_3()
            .when(self.disabled, |this| this.opacity(0.64))
            .when(!self.disabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(theme.accent.opacity(0.4)))
            })
            .when(clicked, |this| this.control(Role::Button, title, cx));
        if let Some(icon) = self.icon {
            row = row.child(Icon::new(icon).text_color(theme.muted_foreground));
        }
        let mut text = div().flex().flex_col().min_w_0().flex_1().child(
            div()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(self.title),
        );
        if let Some(description) = self.description {
            text = text.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(description),
            );
        }
        row = row.child(text);
        if let Some(action) = self.action {
            row = row.child(action);
        }
        if let Some(handler) = self.on_click.filter(|_| !self.disabled) {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn list_row_keeps_content_and_disabled_state() {
        let row = ListRow::new("row", "Git")
            .icon(IconName::Search)
            .description("Available")
            .disabled(true)
            .on_click(|_, _, _| {});
        assert_eq!(row.title_text(), "Git");
        assert!(row.disabled_value());
        assert_eq!(row.description.as_deref(), Some("Available"));
        assert!(matches!(row.icon, Some(IconName::Search)));
        assert!(row.on_click.is_some());

        let list = List::new("list")
            .child(ListRow::new("a", "Alpha"))
            .child(ListRow::new("b", "Beta"));
        assert_eq!(list.children.len(), 2);
    }
}

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::{Button, ButtonSize, ButtonVariant};

/// Alert tone.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum AlertVariant {
    #[default]
    Default,
    Sidebar,
    Error,
    Info,
    Success,
    Warning,
}

/// Alert surface.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum AlertSurface {
    #[default]
    Default,
    Glass,
}

/// A notice surface matching the web app's `Alert`.
#[derive(IntoElement)]
pub struct Alert {
    id: SharedString,
    variant: AlertVariant,
    surface: AlertSurface,
    title: Option<SharedString>,
    description: Option<SharedString>,
    icon: Option<IconName>,
    action: Option<AnyElement>,
}

impl Alert {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            variant: AlertVariant::Default,
            surface: AlertSurface::Default,
            title: None,
            description: None,
            icon: None,
            action: None,
        }
    }

    pub fn error(id: impl Into<SharedString>) -> Self {
        Self::new(id).variant(AlertVariant::Error)
    }

    pub fn variant(mut self, variant: AlertVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn surface(mut self, surface: AlertSurface) -> Self {
        self.surface = surface;
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    fn default_icon(&self) -> Option<IconName> {
        self.icon.clone().or(match self.variant {
            AlertVariant::Error => Some(IconName::Close),
            AlertVariant::Warning => Some(IconName::Info),
            AlertVariant::Success => Some(IconName::Check),
            AlertVariant::Info | AlertVariant::Default | AlertVariant::Sidebar => None,
        })
    }

    fn colors(&self, cx: &App) -> (Hsla, Hsla, Hsla) {
        let theme = cx.theme();
        match self.variant {
            AlertVariant::Error => (theme.danger.opacity(0.12), theme.danger, theme.danger),
            AlertVariant::Warning => (theme.warning.opacity(0.12), theme.warning, theme.warning),
            AlertVariant::Success => (theme.success.opacity(0.12), theme.success, theme.success),
            AlertVariant::Info => (theme.info.opacity(0.12), theme.info, theme.info),
            AlertVariant::Default => (theme.background, theme.foreground, theme.border),
            AlertVariant::Sidebar => (
                theme.sidebar,
                theme.sidebar_foreground,
                theme.sidebar_border,
            ),
        }
    }
}

impl RenderOnce for Alert {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (background, foreground, border) = self.colors(cx);
        let background = if self.surface == AlertSurface::Glass {
            background.opacity(0.82)
        } else {
            background
        };
        let mut row = div()
            .id(ElementId::Name(self.id.clone()))
            .flex()
            .flex_row()
            .items_start()
            .gap_3()
            .w_full()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(background)
            .text_color(foreground);
        if let Some(icon) = self.default_icon() {
            row = row.child(Icon::new(icon).text_color(foreground));
        }
        let mut content = div().flex().flex_col().gap_1().flex_1();
        if let Some(title) = self.title {
            content = content.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
        }
        if let Some(description) = self.description {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(description),
            );
        }
        row = row.child(content);
        if let Some(action) = self.action {
            row = row.child(action);
        }
        row.into_any_element()
    }
}

/// The shared failed state: an error alert with an optional retry action.
#[derive(IntoElement)]
pub struct Failed {
    id: SharedString,
    title: SharedString,
    description: Option<SharedString>,
    retry_label: SharedString,
    on_retry: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
}

impl Failed {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: None,
            retry_label: "Try again".into(),
            on_retry: None,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn retry_label(mut self, label: impl Into<SharedString>) -> Self {
        self.retry_label = label.into();
        self
    }

    pub fn on_retry(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_retry = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Failed {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut alert = Alert::error(self.id).title(self.title);
        if let Some(description) = self.description {
            alert = alert.description(description);
        }
        if let Some(handler) = self.on_retry {
            let retry = Button::new("failed-retry")
                .label(self.retry_label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .on_click(move |event, window, cx| handler(event, window, cx));
            alert = alert.action(retry);
        }
        alert.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn failed_state_uses_an_error_alert_and_keeps_retry() {
        let failed = Failed::new("load-error", "Could not load settings")
            .description("Check your connection and try again.")
            .retry_label("Retry")
            .on_retry(|_, _, _| {});
        assert_eq!(failed.title, "Could not load settings");
        assert_eq!(failed.retry_label, "Retry");
        assert!(failed.on_retry.is_some());

        let alert = Alert::error("notice").title("Error");
        assert_eq!(alert.variant, AlertVariant::Error);
        assert_eq!(alert.title.as_deref(), Some("Error"));
    }
}

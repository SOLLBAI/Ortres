use std::rc::Rc;

use gpui_kit::component::{Icon, IconName};
use gpui_kit::*;

use crate::theme::Theme;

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
    below: Option<AnyElement>,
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
            below: None,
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

    /// Actions that go under the description instead of beside it.
    pub fn below(mut self, below: impl IntoElement) -> Self {
        self.below = Some(below.into_any_element());
        self
    }

    fn default_icon(&self) -> Option<IconName> {
        self.icon.clone().or(match self.variant {
            AlertVariant::Error => Some(IconName::CircleX),
            AlertVariant::Warning => Some(IconName::TriangleAlert),
            AlertVariant::Success => Some(IconName::Check),
            AlertVariant::Info | AlertVariant::Default | AlertVariant::Sidebar => None,
        })
    }

    fn colors(&self, cx: &App) -> AlertColors {
        let colors = &Theme::installed(cx).colors;
        let toned = |tone: Hsla, background: Hsla, text: Option<Hsla>| AlertColors {
            background,
            border: tone.opacity(0.32),
            icon: tone,
            title: text.unwrap_or(colors.foreground),
            description: text.map_or(colors.muted_foreground, |text| text.opacity(0.8)),
        };
        match self.variant {
            AlertVariant::Error => toned(
                colors.error,
                colors.error_surface,
                Some(colors.error_foreground),
            ),
            AlertVariant::Warning => toned(
                colors.warning,
                colors.warning_surface,
                Some(colors.warning_foreground),
            ),
            AlertVariant::Success => toned(colors.success, colors.success.opacity(0.04), None),
            AlertVariant::Info => toned(colors.info, colors.info.opacity(0.04), None),
            AlertVariant::Default => AlertColors {
                background: colors.transparent,
                border: colors.border,
                icon: colors.muted_foreground,
                title: colors.foreground,
                description: colors.muted_foreground,
            },
            AlertVariant::Sidebar => AlertColors {
                background: colors.sidebar_control_surface,
                border: colors.sidebar_border,
                icon: colors.sidebar_foreground,
                title: colors.sidebar_foreground,
                description: colors.sidebar_muted_foreground,
            },
        }
    }
}

struct AlertColors {
    background: Hsla,
    border: Hsla,
    icon: Hsla,
    title: Hsla,
    description: Hsla,
}

impl RenderOnce for Alert {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = self.colors(cx);
        let background = if self.surface == AlertSurface::Glass {
            colors.background.opacity(0.82)
        } else {
            colors.background
        };
        let mut row = div()
            .id(ElementId::Name(self.id.clone()))
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .w_full()
            .px(px(14.))
            .py_3()
            .rounded(Theme::installed(cx).sizes.radius_xl)
            .border_1()
            .border_color(colors.border)
            .bg(background)
            .text_color(colors.title);
        if let Some(icon) = self.default_icon() {
            let icon = Icon::new(icon).size(px(16.)).text_color(colors.icon);
            row = row.child(div().h_5().flex().flex_none().items_center().child(icon));
        }
        let mut content = div().flex().flex_col().gap(px(2.)).flex_1().min_w_0();
        if let Some(title) = self.title {
            content = content.child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title));
        }
        if let Some(description) = self.description {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(colors.description)
                    .child(description),
            );
        }
        if let Some(below) = self.below {
            content = content.child(div().pt_2().child(below));
        }
        row = row.child(content);
        if let Some(action) = self.action {
            row = row.child(action);
        }
        row.test_support().into_any_element()
    }
}

type RetryHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The shared failed state: an error alert with an optional retry action.
#[derive(IntoElement)]
pub struct Failed {
    id: SharedString,
    title: SharedString,
    description: Option<SharedString>,
    retry_label: SharedString,
    on_retry: Option<RetryHandler>,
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

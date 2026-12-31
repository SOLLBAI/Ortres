//! Settings → General (F8), following the web panel at `_chat.settings.general.tsx` /
//! `SettingsPanels.tsx:GeneralSettingsPanel`. It is the sample screen for later screens: state is
//! recorded in this folder, every change is a single settings patch sent through the mutation
//! callback (the F4 `server.updateSettings` call), and colours, text sizes and radii come from
//! `Theme` (F2). Controls below follow the F3 `src/ui/` contract (#4145); until F3 lands they are
//! private to this screen so the screen stays testable.

pub mod strings;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::live::{Live, save_preferences};
use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct GeneralSettings {
    pub notification_mode: String,
    pub in_app_notifications_enabled: bool,
    pub sidebar_project_grouping_mode: String,
    pub sidebar_project_sort_order: String,
    pub sidebar_working_shelf_enabled: bool,
    pub confirm_thread_unpin: bool,
    pub confirm_thread_archive: bool,
    pub confirm_thread_delete: bool,
    pub confirm_terminal_close: bool,
    pub confirm_quit: String,
    pub language: String,
    pub timestamp_format: String,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            notification_mode: "off".to_owned(),
            in_app_notifications_enabled: false,
            sidebar_project_grouping_mode: "repository".to_owned(),
            sidebar_project_sort_order: "updated_at".to_owned(),
            sidebar_working_shelf_enabled: true,
            confirm_thread_unpin: false,
            confirm_thread_archive: false,
            confirm_thread_delete: true,
            confirm_terminal_close: true,
            confirm_quit: "hold".to_owned(),
            language: "en".to_owned(),
            timestamp_format: "locale".to_owned(),
        }
    }
}

impl GeneralSettings {
    fn from_json(value: &Value) -> Self {
        let defaults = Self::default();
        let text = |key: &str, fallback: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let flag =
            |key: &str, fallback: bool| value.get(key).and_then(Value::as_bool).unwrap_or(fallback);
        Self {
            notification_mode: text("notificationMode", &defaults.notification_mode),
            in_app_notifications_enabled: flag(
                "inAppNotificationsEnabled",
                defaults.in_app_notifications_enabled,
            ),
            sidebar_project_grouping_mode: text(
                "sidebarProjectGroupingMode",
                &defaults.sidebar_project_grouping_mode,
            ),
            sidebar_project_sort_order: text(
                "sidebarProjectSortOrder",
                &defaults.sidebar_project_sort_order,
            ),
            sidebar_working_shelf_enabled: flag(
                "sidebarWorkingShelfEnabled",
                defaults.sidebar_working_shelf_enabled,
            ),
            confirm_thread_unpin: flag("confirmThreadUnpin", defaults.confirm_thread_unpin),
            confirm_thread_archive: flag("confirmThreadArchive", defaults.confirm_thread_archive),
            confirm_thread_delete: flag("confirmThreadDelete", defaults.confirm_thread_delete),
            confirm_terminal_close: flag("confirmTerminalClose", defaults.confirm_terminal_close),
            confirm_quit: text("confirmQuit", &defaults.confirm_quit),
            language: text("language", &defaults.language),
            timestamp_format: text("timestampFormat", &defaults.timestamp_format),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GeneralModel {
    pub settings: GeneralSettings,
    pub defaults: GeneralSettings,
    pub locales: Vec<String>,
    pub managed_organization: Option<String>,
    pub can_write: bool,
    pub desktop: bool,
}

impl GeneralModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let defaults = GeneralSettings::default();
        Self {
            settings: GeneralSettings::from_json(&settings),
            defaults,
            locales: value
                .get("locales")
                .and_then(Value::as_array)
                .map(|locales| {
                    locales
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_else(|| vec!["en".to_owned()]),
            managed_organization: value
                .get("managedOrganization")
                .and_then(Value::as_str)
                .map(str::to_owned),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            desktop: value
                .get("desktop")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// The stored preferences; this app has the quit shortcut and is written in English only.
    pub fn from_live(cx: &App) -> Self {
        let settings = Live::get(cx)
            .map(|live| live.preferences().values().clone())
            .unwrap_or_default();
        Self::from_fixture(&json!({ "settings": settings, "desktop": true }))
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    /// The one mutation path: changes the local model and hands the patch to F4.
    pub fn mutate(&mut self, changes: &[(&str, Value)], on_mutation: &OnMutation) {
        if !self.can_write {
            return;
        }
        for (key, value) in changes {
            let _ = apply(&mut self.settings, key, value);
        }
        on_mutation(changes);
    }

    pub fn notification_mode_options(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("off", copy::OFF),
            ("notifications", copy::NOTIFICATIONS_ONLY),
            ("sound", copy::SOUND_ONLY),
            ("notifications-and-sound", copy::NOTIFICATIONS_WITH_SOUND),
        ]
    }

    pub fn project_order_options(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("updated_at", copy::LAST_USER_MESSAGE),
            ("created_at", copy::CREATED_AT),
            ("manual", copy::MANUAL),
        ]
    }

    pub fn quit_options(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("direct", copy::DIRECT),
            ("hold", copy::HOLD),
            ("double-click", copy::DOUBLE_PRESS),
        ]
    }

    pub fn timestamp_options(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("locale", copy::SYSTEM_DEFAULT),
            ("12-hour", copy::HOUR_12),
            ("24-hour", copy::HOUR_24),
        ]
    }

    pub fn flag(&self, key: &str) -> Option<bool> {
        Some(match key {
            "inAppNotificationsEnabled" => self.settings.in_app_notifications_enabled,
            "sidebarProjectGroupingMode" => {
                self.settings.sidebar_project_grouping_mode != "separate"
            }
            "sidebarWorkingShelfEnabled" => self.settings.sidebar_working_shelf_enabled,
            "confirmThreadUnpin" => self.settings.confirm_thread_unpin,
            "confirmThreadArchive" => self.settings.confirm_thread_archive,
            "confirmThreadDelete" => self.settings.confirm_thread_delete,
            "confirmTerminalClose" => self.settings.confirm_terminal_close,
            _ => return None,
        })
    }

    pub fn selection(&self, key: &str) -> Option<&str> {
        Some(match key {
            "notificationMode" => &self.settings.notification_mode,
            "sidebarProjectSortOrder" => &self.settings.sidebar_project_sort_order,
            "confirmQuit" => &self.settings.confirm_quit,
            "language" => &self.settings.language,
            "timestampFormat" => &self.settings.timestamp_format,
            _ => return None,
        })
    }

    pub fn reset_value(&self, key: &str) -> Option<Value> {
        Some(match key {
            "sidebarProjectGroupingMode" => json!(self.defaults.sidebar_project_grouping_mode),
            "sidebarProjectSortOrder" => json!(self.defaults.sidebar_project_sort_order),
            "sidebarWorkingShelfEnabled" => json!(self.defaults.sidebar_working_shelf_enabled),
            "confirmThreadUnpin" => json!(self.defaults.confirm_thread_unpin),
            "confirmThreadArchive" => json!(self.defaults.confirm_thread_archive),
            "confirmThreadDelete" => json!(self.defaults.confirm_thread_delete),
            "confirmTerminalClose" => json!(self.defaults.confirm_terminal_close),
            "confirmQuit" => json!(self.defaults.confirm_quit),
            _ => return None,
        })
    }

    pub fn is_default(&self, key: &str) -> bool {
        self.reset_value(key).is_some_and(|default| match key {
            "sidebarProjectGroupingMode" => {
                json!(self.settings.sidebar_project_grouping_mode) == default
            }
            "sidebarProjectSortOrder" => json!(self.settings.sidebar_project_sort_order) == default,
            "sidebarWorkingShelfEnabled" => {
                json!(self.settings.sidebar_working_shelf_enabled) == default
            }
            "confirmThreadUnpin" => json!(self.settings.confirm_thread_unpin) == default,
            "confirmThreadArchive" => json!(self.settings.confirm_thread_archive) == default,
            "confirmThreadDelete" => json!(self.settings.confirm_thread_delete) == default,
            "confirmTerminalClose" => json!(self.settings.confirm_terminal_close) == default,
            "confirmQuit" => json!(self.settings.confirm_quit) == default,
            _ => true,
        })
    }
}

fn apply(settings: &mut GeneralSettings, key: &str, value: &Value) -> Result<(), ()> {
    match key {
        "notificationMode" => settings.notification_mode = value.as_str().ok_or(())?.to_owned(),
        "inAppNotificationsEnabled" => {
            settings.in_app_notifications_enabled = value.as_bool().ok_or(())?
        }
        "sidebarProjectGroupingMode" => {
            settings.sidebar_project_grouping_mode = value.as_str().ok_or(())?.to_owned()
        }
        "sidebarProjectSortOrder" => {
            settings.sidebar_project_sort_order = value.as_str().ok_or(())?.to_owned()
        }
        "sidebarWorkingShelfEnabled" => {
            settings.sidebar_working_shelf_enabled = value.as_bool().ok_or(())?
        }
        "confirmThreadUnpin" => settings.confirm_thread_unpin = value.as_bool().ok_or(())?,
        "confirmThreadArchive" => settings.confirm_thread_archive = value.as_bool().ok_or(())?,
        "confirmThreadDelete" => settings.confirm_thread_delete = value.as_bool().ok_or(())?,
        "confirmTerminalClose" => settings.confirm_terminal_close = value.as_bool().ok_or(())?,
        "confirmQuit" => settings.confirm_quit = value.as_str().ok_or(())?.to_owned(),
        "language" => settings.language = value.as_str().ok_or(())?.to_owned(),
        "timestampFormat" => settings.timestamp_format = value.as_str().ok_or(())?.to_owned(),
        _ => return Err(()),
    }
    Ok(())
}

pub struct GeneralScreen {
    theme: Theme,
    model: GeneralModel,
    on_mutation: OnMutation,
    error: Option<SharedString>,
    live: Option<Subscription>,
}

impl GeneralScreen {
    pub fn new(theme: Theme, model: GeneralModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            error: None,
            live: None,
        }
    }

    /// The screen on the stored preferences, which it follows and saves.
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::new(theme, GeneralModel::from_live(cx), Arc::new(|_| {}));
        screen.live = Some(cx.observe_global::<Live>(|this, cx| {
            let model = GeneralModel::from_live(cx);
            if this.model != model {
                this.model = model;
                cx.notify();
            }
        }));
        screen
    }

    pub fn model(&self) -> &GeneralModel {
        &self.model
    }

    fn patch(&mut self, changes: Vec<(&'static str, Value)>, cx: &mut Context<Self>) {
        let mut pairs = Vec::new();
        for (key, value) in changes {
            pairs.push((key, value));
        }
        self.model.mutate(&pairs, &self.on_mutation);
        if self.live.is_some() {
            self.error = save_preferences(cx, &pairs)
                .err()
                .map(|error| error.to_string().into());
        }
        cx.notify();
    }

    fn toggle(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(current) = self.model.flag(key) else {
            return;
        };
        if key == "sidebarProjectGroupingMode" {
            let next = if current { "separate" } else { "repository" };
            self.patch(vec![(key, json!(next))], cx);
        } else {
            self.patch(vec![(key, json!(!current))], cx);
        }
    }

    fn cycle(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let options: Vec<&str> = match key {
            "notificationMode" => vec!["off", "notifications", "sound", "notifications-and-sound"],
            "sidebarProjectSortOrder" => vec!["updated_at", "created_at", "manual"],
            "confirmQuit" => vec!["direct", "hold", "double-click"],
            "timestampFormat" => vec!["locale", "12-hour", "24-hour"],
            "language" => {
                let mut options: Vec<&str> =
                    self.model.locales.iter().map(String::as_str).collect();
                if !options.contains(&"system") {
                    options.insert(0, "system");
                }
                options
            }
            _ => return,
        };
        let current = self.model.selection(key).unwrap_or_default();
        let next = options
            .iter()
            .position(|option| *option == current)
            .map(|index| options[(index + 1) % options.len()])
            .unwrap_or(options[0]);
        self.patch(vec![(key, json!(next))], cx);
    }

    fn reset(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if let Some(value) = self.model.reset_value(key) {
            self.patch(vec![(key, value)], cx);
        }
    }
}

impl Render for GeneralScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let title_size = theme.typography.interface_size;
        let body_size = theme.typography.interface_size;

        let row = |title: &'static str,
                   description: &'static str,
                   control: AnyElement,
                   _: &mut Context<Self>|
         -> AnyElement {
            let row = div()
                .flex()
                .flex_col()
                .gap_1()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_4()
                        .child(div().text_color(theme.colors.foreground).child(title))
                        .child(control),
                );
            if description.is_empty() {
                row.into_any_element()
            } else {
                row.child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(muted)
                        .child(description),
                )
                .into_any_element()
            }
        };

        let toggle = |key: &'static str, _label: &'static str, cx: &mut Context<Self>| {
            let checked = self.model.flag(key).unwrap_or(false);
            div()
                .id(SharedString::from(format!("toggle-{key}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(if checked {
                    theme.colors.accent
                } else {
                    theme.colors.muted
                })
                .text_color(if checked {
                    theme.colors.accent_foreground
                } else {
                    theme.colors.muted_foreground
                })
                .child(if checked { "On" } else { "Off" })
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.toggle(key, cx);
                    }),
                )
                .into_any_element()
        };

        let cycle = |key: &'static str, _label: &'static str, cx: &mut Context<Self>| {
            let value = self.model.selection(key).unwrap_or("").to_owned();
            div()
                .id(SharedString::from(format!("select-{key}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .child(value)
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.cycle(key, cx);
                    }),
                )
                .into_any_element()
        };

        let reset = |key: &'static str, _label: &'static str, cx: &mut Context<Self>| {
            if self.model.is_default(key) {
                return div().into_any_element();
            }
            div()
                .id(SharedString::from(format!("reset-{key}")))
                .px_1()
                .text_size(theme.typography.text_2xs)
                .text_color(muted)
                .child("Reset")
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.reset(key, cx);
                    }),
                )
                .into_any_element()
        };

        let mut sections: Vec<AnyElement> = Vec::new();

        let notifications = vec![
            row(
                copy::THREAD_NOTIFICATIONS,
                copy::THREAD_NOTIFICATIONS_DESCRIPTION,
                cycle("notificationMode", copy::THREAD_NOTIFICATIONS, cx),
                cx,
            ),
            row(
                copy::IN_APP_NOTIFICATIONS,
                copy::IN_APP_NOTIFICATIONS_DESCRIPTION,
                toggle("inAppNotificationsEnabled", copy::IN_APP_NOTIFICATIONS, cx),
                cx,
            ),
        ];
        sections.push(section(&theme, copy::NOTIFICATIONS, notifications, cx));

        let sidebar = vec![
            row(
                copy::PROJECT_GROUPING,
                copy::PROJECT_GROUPING_DESCRIPTION,
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(toggle(
                        "sidebarProjectGroupingMode",
                        copy::PROJECT_GROUPING,
                        cx,
                    ))
                    .child(reset(
                        "sidebarProjectGroupingMode",
                        copy::RESET_PROJECT_GROUPING,
                        cx,
                    ))
                    .into_any_element(),
                cx,
            ),
            row(
                copy::PROJECT_ORDER,
                copy::PROJECT_ORDER_DESCRIPTION,
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(cycle("sidebarProjectSortOrder", copy::PROJECT_ORDER, cx))
                    .child(reset(
                        "sidebarProjectSortOrder",
                        copy::RESET_PROJECT_ORDER,
                        cx,
                    ))
                    .into_any_element(),
                cx,
            ),
            row(
                copy::WORKING_SECTION,
                "",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(toggle(
                        "sidebarWorkingShelfEnabled",
                        copy::WORKING_SECTION,
                        cx,
                    ))
                    .child(reset(
                        "sidebarWorkingShelfEnabled",
                        copy::RESET_WORKING_SECTION,
                        cx,
                    ))
                    .into_any_element(),
                cx,
            ),
        ];
        sections.push(section(&theme, copy::SIDEBAR, sidebar, cx));

        let mut confirmations = vec![
            confirmation_row(
                &theme,
                copy::UNPIN_CONFIRMATION,
                copy::UNPIN_CONFIRMATION_DESCRIPTION,
                "confirmThreadUnpin",
                copy::RESET_UNPIN,
                toggle("confirmThreadUnpin", copy::UNPIN_CONFIRMATION, cx),
                reset("confirmThreadUnpin", copy::RESET_UNPIN, cx),
                cx,
            ),
            confirmation_row(
                &theme,
                copy::ARCHIVE_CONFIRMATION,
                "",
                "confirmThreadArchive",
                copy::RESET_ARCHIVE,
                toggle("confirmThreadArchive", copy::ARCHIVE_CONFIRMATION, cx),
                reset("confirmThreadArchive", copy::RESET_ARCHIVE, cx),
                cx,
            ),
            confirmation_row(
                &theme,
                copy::DELETE_CONFIRMATION,
                copy::DELETE_CONFIRMATION_DESCRIPTION,
                "confirmThreadDelete",
                copy::RESET_DELETE,
                toggle("confirmThreadDelete", copy::DELETE_CONFIRMATION, cx),
                reset("confirmThreadDelete", copy::RESET_DELETE, cx),
                cx,
            ),
            confirmation_row(
                &theme,
                copy::TERMINAL_CLOSE_CONFIRMATION,
                copy::TERMINAL_CLOSE_CONFIRMATION_DESCRIPTION,
                "confirmTerminalClose",
                copy::RESET_TERMINAL,
                toggle(
                    "confirmTerminalClose",
                    copy::TERMINAL_CLOSE_CONFIRMATION,
                    cx,
                ),
                reset("confirmTerminalClose", copy::RESET_TERMINAL, cx),
                cx,
            ),
        ];
        if self.model.desktop {
            confirmations.push(confirmation_row(
                &theme,
                copy::QUIT_SHORTCUT_BEHAVIOR,
                copy::QUIT_SHORTCUT_BEHAVIOR_DESCRIPTION,
                "confirmQuit",
                copy::RESET_QUIT,
                cycle("confirmQuit", copy::QUIT_SHORTCUT_BEHAVIOR, cx),
                reset("confirmQuit", copy::RESET_QUIT, cx),
                cx,
            ));
        }
        sections.push(section(&theme, copy::CONFIRMATIONS, confirmations, cx));

        let display = vec![
            row(
                copy::LANGUAGE,
                "",
                cycle("language", copy::LANGUAGE, cx),
                cx,
            ),
            row(
                copy::TIME_FORMAT,
                "",
                cycle("timestampFormat", copy::TIME_FORMAT, cx),
                cx,
            ),
        ];
        sections.push(section(&theme, copy::DISPLAY, display, cx));

        let heading = self
            .model
            .managed_organization
            .as_ref()
            .map(|organization| {
                div()
                    .text_size(title_size)
                    .text_color(theme.colors.warning)
                    .child(format!("Managed by {organization}."))
            });

        let error = self
            .error
            .clone()
            .map(|error| div().text_color(theme.colors.destructive).child(error));

        div()
            .id("settings-general")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .child(
                div()
                    .max_w(px(760.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::GENERAL))
                    .children(heading)
                    .children(error)
                    .children(sections),
            )
    }
}

fn section(
    theme: &Theme,
    title: &'static str,
    rows: Vec<AnyElement>,
    _cx: &mut Context<GeneralScreen>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(title),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn confirmation_row(
    theme: &Theme,
    title: &'static str,
    description: &'static str,
    _key: &'static str,
    _reset_label: &'static str,
    control: AnyElement,
    reset: AnyElement,
    _cx: &mut Context<GeneralScreen>,
) -> AnyElement {
    let row = div()
        .flex()
        .flex_col()
        .gap_1()
        .py_3()
        .border_b_1()
        .border_color(theme.colors.border)
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .child(div().child(title))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(control)
                        .child(reset),
                ),
        );
    if description.is_empty() {
        row.into_any_element()
    } else {
        row.child(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(description),
        )
        .into_any_element()
    }
}

/// Opens a window showing the screen with the recorded fixture; returns the window and screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: GeneralModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<GeneralScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| GeneralScreen::new(theme, model, on_mutation))
    })
}

/// The mutation payload shape for `server.updateSettings`: one object map.
pub fn patch_value(changes: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in changes {
        map.insert((*key).to_owned(), value.clone());
    }
    Value::Object(map)
}

pub const SCREEN_ID: &str = "F8";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        GeneralScreen::live(theme, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;

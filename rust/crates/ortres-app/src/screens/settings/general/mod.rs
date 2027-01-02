//! Settings → General (F8), following the web panel at `_chat.settings.general.tsx` /
//! `SettingsPanels.tsx:GeneralSettingsPanel`. It is the sample screen for later screens: state is
//! recorded in this folder, every change is a single settings patch sent through the mutation
//! callback, and the page is built from the shared controls in `crate::ui`.

pub mod strings;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::live::{Live, save_preferences};
use crate::theme::Theme;
use crate::ui::{
    Choice, SettingResetButton, SettingsPageContainer, SettingsRow, SettingsSection, Switch,
};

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
    pub keep_running_in_background: bool,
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
            keep_running_in_background: true,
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
            keep_running_in_background: flag(
                "keepRunningInBackground",
                defaults.keep_running_in_background,
            ),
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
    /// The tray icon is there to reopen or quit by; macOS has no such choice.
    pub tray: bool,
    /// Linux without a system tray: the choice is shown, off and out of reach.
    pub no_tray: bool,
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
            tray: value.get("tray").and_then(Value::as_bool).unwrap_or(false),
            no_tray: value
                .get("noTray")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// The stored preferences; this app has the quit shortcut and is written in English only.
    pub fn from_live(cx: &App) -> Self {
        let settings = Live::get(cx)
            .map(|live| live.preferences().values().clone())
            .unwrap_or_default();
        let shown = crate::app::tray::is_shown(cx);
        let tray = shown && !cfg!(target_os = "macos");
        let no_tray = !shown && cfg!(target_os = "linux");
        Self::from_fixture(
            &json!({ "settings": settings, "desktop": true, "tray": tray, "noTray": no_tray }),
        )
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
            "keepRunningInBackground" => self.settings.keep_running_in_background,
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
            "keepRunningInBackground" => json!(self.defaults.keep_running_in_background),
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
            "keepRunningInBackground" => json!(self.settings.keep_running_in_background) == default,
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
        "keepRunningInBackground" => {
            settings.keep_running_in_background = value.as_bool().ok_or(())?
        }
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

    fn choose(&mut self, key: &'static str, value: &str, cx: &mut Context<Self>) {
        if self.model.selection(key) != Some(value) {
            self.patch(vec![(key, json!(value))], cx);
        }
    }

    fn reset(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if let Some(value) = self.model.reset_value(key) {
            self.patch(vec![(key, value)], cx);
        }
    }
}

fn choice_options(key: &str, locales: &[String]) -> Vec<(String, String)> {
    let known: &[(&str, &str)] = match key {
        "notificationMode" => &[
            ("off", copy::OFF),
            ("notifications", copy::NOTIFICATIONS_ONLY),
            ("sound", copy::SOUND_ONLY),
            ("notifications-and-sound", copy::NOTIFICATIONS_WITH_SOUND),
        ],
        "sidebarProjectSortOrder" => &[
            ("updated_at", copy::LAST_USER_MESSAGE),
            ("created_at", copy::CREATED_AT),
            ("manual", copy::MANUAL),
        ],
        "confirmQuit" => &[
            ("direct", copy::DIRECT),
            ("hold", copy::HOLD),
            ("double-click", copy::DOUBLE_PRESS),
        ],
        "language" => &[("system", copy::SYSTEM_DEFAULT)],
        "timestampFormat" => &[
            ("locale", copy::SYSTEM_DEFAULT),
            ("12-hour", copy::HOUR_12),
            ("24-hour", copy::HOUR_24),
        ],
        _ => &[],
    };
    let mut options: Vec<(String, String)> = known
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect();
    if key == "language" {
        options.extend(
            locales
                .iter()
                .filter(|locale| *locale != "system")
                .map(|locale| (locale.clone(), native_language_name(locale).to_owned())),
        );
    }
    options
}

/// Each language in its own words, as `nativeLanguageName` in `packages/client-runtime` has them.
fn native_language_name(locale: &str) -> &str {
    match locale {
        "en" => "English",
        "de" => "Deutsch",
        "es" => "Español",
        "fr" => "Français",
        "ja" => "日本語",
        "ko" => "한국어",
        "pt-BR" => "Português (Brasil)",
        "ru" => "Русский",
        "sv" => "Svenska",
        "zh" => "中文（简体）",
        _ => locale,
    }
}

impl GeneralScreen {
    fn switch(&self, key: &'static str, label: &'static str, cx: &mut Context<Self>) -> Switch {
        Switch::new(format!("toggle-{key}"))
            .checked(self.model.flag(key).unwrap_or(false))
            .disabled(!self.model.can_write)
            .aria_label(label)
            .on_change(cx.listener(move |this, _: &bool, _: &mut Window, cx| this.toggle(key, cx)))
    }

    fn choice(&self, key: &'static str, label: &'static str, cx: &mut Context<Self>) -> Choice {
        Choice::new(
            format!("select-{key}"),
            self.model.selection(key).unwrap_or_default().to_owned(),
        )
        .options(choice_options(key, &self.model.locales))
        .width(match key {
            "notificationMode" => 224.,
            "sidebarProjectSortOrder" => 176.,
            _ => 160.,
        })
        .disabled(!self.model.can_write)
        .aria_label(label)
        .on_pick(
            cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                this.choose(key, value, cx);
            }),
        )
    }

    fn row(
        &self,
        key: &'static str,
        title: &'static str,
        description: &'static str,
        reset_label: Option<&'static str>,
        control: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let row = SettingsRow::new(format!("row-{key}"), title)
            .description(description)
            .control(control);
        match reset_label.filter(|_| self.model.can_write && !self.model.is_default(key)) {
            Some(label) => row.reset_action(
                SettingResetButton::new(format!("reset-{key}"), label).on_click(cx.listener(
                    move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.reset(key, cx);
                    },
                )),
            ),
            None => row,
        }
    }

    fn switch_row(
        &self,
        key: &'static str,
        title: &'static str,
        description: &'static str,
        reset_label: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let control = self.switch(key, title, cx);
        self.row(key, title, description, reset_label, control, cx)
    }

    fn choice_row(
        &self,
        key: &'static str,
        title: &'static str,
        description: &'static str,
        reset_label: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let control = self.choice(key, title, cx);
        self.row(key, title, description, reset_label, control, cx)
    }
}

impl Render for GeneralScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let notifications = SettingsSection::new("notifications", copy::NOTIFICATIONS)
            .child(self.choice_row(
                "notificationMode",
                copy::THREAD_NOTIFICATIONS,
                copy::THREAD_NOTIFICATIONS_DESCRIPTION,
                None,
                cx,
            ))
            .child(self.switch_row(
                "inAppNotificationsEnabled",
                copy::IN_APP_NOTIFICATIONS,
                copy::IN_APP_NOTIFICATIONS_DESCRIPTION,
                None,
                cx,
            ));
        let sidebar = SettingsSection::new("sidebar", copy::SIDEBAR)
            .child(self.switch_row(
                "sidebarProjectGroupingMode",
                copy::PROJECT_GROUPING,
                copy::PROJECT_GROUPING_DESCRIPTION,
                Some(copy::RESET_PROJECT_GROUPING),
                cx,
            ))
            .child(self.choice_row(
                "sidebarProjectSortOrder",
                copy::PROJECT_ORDER,
                copy::PROJECT_ORDER_DESCRIPTION,
                Some(copy::RESET_PROJECT_ORDER),
                cx,
            ))
            .child(self.switch_row(
                "sidebarWorkingShelfEnabled",
                copy::WORKING_SECTION,
                copy::WORKING_SECTION_DESCRIPTION,
                Some(copy::RESET_WORKING_SECTION),
                cx,
            ));
        let mut confirmations = SettingsSection::new("confirmations", copy::CONFIRMATIONS);
        for (key, title, description, reset) in [
            (
                "confirmThreadUnpin",
                copy::UNPIN_CONFIRMATION,
                copy::UNPIN_CONFIRMATION_DESCRIPTION,
                copy::RESET_UNPIN,
            ),
            (
                "confirmThreadArchive",
                copy::ARCHIVE_CONFIRMATION,
                copy::ARCHIVE_CONFIRMATION_DESCRIPTION,
                copy::RESET_ARCHIVE,
            ),
            (
                "confirmThreadDelete",
                copy::DELETE_CONFIRMATION,
                copy::DELETE_CONFIRMATION_DESCRIPTION,
                copy::RESET_DELETE,
            ),
            (
                "confirmTerminalClose",
                copy::TERMINAL_CLOSE_CONFIRMATION,
                copy::TERMINAL_CLOSE_CONFIRMATION_DESCRIPTION,
                copy::RESET_TERMINAL,
            ),
        ] {
            confirmations =
                confirmations.child(self.switch_row(key, title, description, Some(reset), cx));
        }
        if self.model.desktop {
            confirmations = confirmations.child(self.choice_row(
                "confirmQuit",
                copy::QUIT_SHORTCUT_BEHAVIOR,
                copy::QUIT_SHORTCUT_BEHAVIOR_DESCRIPTION,
                Some(copy::RESET_QUIT),
                cx,
            ));
        }
        if self.model.tray {
            confirmations = confirmations.child(self.switch_row(
                "keepRunningInBackground",
                copy::KEEP_RUNNING,
                copy::KEEP_RUNNING_DESCRIPTION,
                None,
                cx,
            ));
        } else if self.model.no_tray {
            let key = "keepRunningInBackground";
            let control = self.switch(key, copy::KEEP_RUNNING, cx);
            confirmations = confirmations.child(self.row(
                key,
                copy::KEEP_RUNNING,
                copy::KEEP_RUNNING_NO_TRAY,
                None,
                control.checked(false).disabled(true),
                cx,
            ));
        }
        let display = SettingsSection::new("display", copy::DISPLAY)
            .child(self.choice_row(
                "language",
                copy::LANGUAGE,
                copy::LANGUAGE_DESCRIPTION,
                None,
                cx,
            ))
            .child(self.choice_row(
                "timestampFormat",
                copy::TIME_FORMAT,
                copy::TIME_FORMAT_DESCRIPTION,
                None,
                cx,
            ));

        let mut page = SettingsPageContainer::new("settings-general-page");
        if let Some(organization) = &self.model.managed_organization {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(theme.colors.warning)
                    .child(format!("Managed by {organization}.")),
            );
        }
        if let Some(error) = self.error.clone() {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(theme.colors.destructive)
                    .child(error),
            );
        }
        div()
            .id("settings-general")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(
                page.child(notifications)
                    .child(sidebar)
                    .child(confirmations)
                    .child(display),
            )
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

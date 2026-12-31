//! Settings → Labs and Beta: both routes show the Beta section of labs settings.
//! Follows `LabsSettingsPanel.tsx` and the `/settings/beta` redirect.

pub mod strings;

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, SettingResetButton, SettingsPageContainer, SettingsRow,
    SettingsSection, Switch,
};

pub use strings as copy;

pub const DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT: u64 = 500;
pub const MAX_WORKFLOW_SKIPPED_RUNS_KEPT: u64 = 10_000;

pub type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;
pub type OnNavigate = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Labs,
    Beta,
}

impl Page {
    /// `/settings/beta` redirects old links to `/settings/labs`; both pages show the same rows.
    pub fn canonical(self) -> Self {
        Self::Labs
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionPhase {
    Connected,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenState {
    Loading,
    Disconnected,
    Failed,
    NoPermission,
    Empty,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabsSettings {
    pub boring_sidebar_enabled: bool,
    pub boring_sidebar_multiline_rows: bool,
    pub guest_sharing_enabled: bool,
    pub linked_environments_enabled: bool,
    pub workflows_enabled: bool,
    pub workflow_skipped_runs_kept: u64,
    pub prompt_suggestions_enabled: bool,
    pub simlock_device_hosts_enabled: bool,
    pub fast_worktree_checkout: bool,
}

impl Default for LabsSettings {
    fn default() -> Self {
        Self {
            boring_sidebar_enabled: false,
            boring_sidebar_multiline_rows: false,
            guest_sharing_enabled: false,
            linked_environments_enabled: false,
            workflows_enabled: false,
            workflow_skipped_runs_kept: DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT,
            prompt_suggestions_enabled: false,
            simlock_device_hosts_enabled: false,
            fast_worktree_checkout: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LabsModel {
    pub environment_label: String,
    pub connection: ConnectionPhase,
    pub can_write: bool,
    pub loading: bool,
    pub failed: bool,
    pub cloud_configured: bool,
    pub signed_in: Option<bool>,
    pub scope_kind: String,
    pub all_macs: bool,
    pub mixed_skipped_runs: bool,
    pub managed_denial: Option<String>,
    pub settings: LabsSettings,
    pub skipped_runs_draft: String,
    pub selected_row: usize,
    pub notice: Option<String>,
}

impl LabsModel {
    pub fn from_fixture(value: &Value) -> Self {
        let environment = value
            .get("environment")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let flag = |key: &str| settings.get(key).and_then(Value::as_bool).unwrap_or(false);
        let model = Self {
            environment_label: environment
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("This machine")
                .to_owned(),
            connection: if environment
                .get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                ConnectionPhase::Connected
            } else {
                ConnectionPhase::Disconnected
            },
            can_write: environment
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            loading: value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            failed: value
                .get("failed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cloud_configured: value
                .get("cloudConfigured")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            signed_in: value.get("signedIn").and_then(Value::as_bool),
            scope_kind: value
                .get("scopeKind")
                .and_then(Value::as_str)
                .unwrap_or("environment")
                .to_owned(),
            all_macs: value
                .get("allMacs")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            mixed_skipped_runs: value
                .get("mixedSkippedRuns")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            managed_denial: value
                .get("managedDenial")
                .and_then(Value::as_str)
                .map(str::to_owned),
            settings: LabsSettings {
                boring_sidebar_enabled: flag("boringSidebarEnabled"),
                boring_sidebar_multiline_rows: flag("boringSidebarMultilineRows"),
                guest_sharing_enabled: flag("guestSharingEnabled"),
                linked_environments_enabled: flag("linkedEnvironmentsEnabled"),
                workflows_enabled: flag("workflowsEnabled"),
                workflow_skipped_runs_kept: settings
                    .get("workflowSkippedRunsKept")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT),
                prompt_suggestions_enabled: flag("promptSuggestionsEnabled"),
                simlock_device_hosts_enabled: flag("simlockDeviceHostsEnabled"),
                fast_worktree_checkout: flag("fastWorktreeCheckout"),
            },
            skipped_runs_draft: String::new(),
            selected_row: 0,
            notice: None,
        };
        let mut model = model;
        model.skipped_runs_draft = if model.mixed_skipped_runs {
            String::new()
        } else {
            model.settings.workflow_skipped_runs_kept.to_string()
        };
        model
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn page_state(&self) -> ScreenState {
        if self.loading {
            ScreenState::Loading
        } else if self.connection == ConnectionPhase::Disconnected {
            ScreenState::Disconnected
        } else if self.failed {
            ScreenState::Failed
        } else if !self.can_write {
            ScreenState::NoPermission
        } else if self.visible_rows().is_empty() {
            ScreenState::Empty
        } else {
            ScreenState::Ready
        }
    }

    pub fn read_only(&self) -> bool {
        !self.can_write
    }

    pub fn guest_links_sign_in(&self) -> bool {
        self.cloud_configured && self.signed_in == Some(false)
    }

    pub fn fast_worktree_visible(&self) -> bool {
        self.scope_kind != "project" && self.scope_kind != "checkout" && self.all_macs
    }

    pub fn guest_links_denied(&self) -> Option<&str> {
        if self.settings.guest_sharing_enabled {
            None
        } else {
            self.managed_denial.as_deref()
        }
    }

    /// The rows in the Beta section, in the web order, dropping conditional rows that do not show.
    pub fn visible_rows(&self) -> Vec<&'static str> {
        let mut rows = vec![
            "boringSidebarEnabled",
            "guestSharingEnabled",
            "linkedEnvironmentsEnabled",
            "workflowsEnabled",
        ];
        if self.settings.workflows_enabled {
            rows.push("workflowSkippedRunsKept");
        }
        rows.push("promptSuggestionsEnabled");
        rows.push("simlockDeviceHostsEnabled");
        if self.fast_worktree_visible() {
            rows.push("fastWorktreeCheckout");
        }
        rows
    }

    pub fn visible_range(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        visible_range(scroll_top, viewport_height, 56.0, self.visible_rows().len())
    }

    /// The one mutation path: one settings patch per action.
    pub fn set_flag(&mut self, key: &str, value: bool, on_mutation: &OnMutation) {
        if self.read_only() {
            return;
        }
        if self.guest_links_sign_in() && key == "guestSharingEnabled" {
            return;
        }
        let target = match key {
            "boringSidebarEnabled" => &mut self.settings.boring_sidebar_enabled,
            "boringSidebarMultilineRows" => &mut self.settings.boring_sidebar_multiline_rows,
            "guestSharingEnabled" => &mut self.settings.guest_sharing_enabled,
            "linkedEnvironmentsEnabled" => &mut self.settings.linked_environments_enabled,
            "workflowsEnabled" => &mut self.settings.workflows_enabled,
            "promptSuggestionsEnabled" => &mut self.settings.prompt_suggestions_enabled,
            "simlockDeviceHostsEnabled" => &mut self.settings.simlock_device_hosts_enabled,
            "fastWorktreeCheckout" => &mut self.settings.fast_worktree_checkout,
            _ => return,
        };
        if *target == value {
            return;
        }
        *target = value;
        on_mutation(&[("settings", json!({ key: value }))]);
    }

    pub fn commit_skipped_runs(&mut self, raw: &str, on_mutation: &OnMutation) {
        if self.read_only() {
            return;
        }
        let trimmed = raw.trim();
        let Ok(value) = trimmed.parse::<u64>() else {
            return;
        };
        if value > MAX_WORKFLOW_SKIPPED_RUNS_KEPT {
            return;
        }
        if !self.mixed_skipped_runs && value == self.settings.workflow_skipped_runs_kept {
            return;
        }
        self.settings.workflow_skipped_runs_kept = value;
        self.mixed_skipped_runs = false;
        self.skipped_runs_draft = value.to_string();
        on_mutation(&[("settings", json!({ "workflowSkippedRunsKept": value }))]);
    }

    pub fn reset_skipped_runs(&mut self, on_mutation: &OnMutation) {
        if self.read_only() {
            return;
        }
        self.settings.workflow_skipped_runs_kept = DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT;
        self.mixed_skipped_runs = false;
        self.skipped_runs_draft = DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT.to_string();
        on_mutation(&[(
            "settings",
            json!({ "workflowSkippedRunsKept": DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT }),
        )]);
    }

    pub fn move_selection(&mut self, delta: i32) {
        let len = self.visible_rows().len();
        if len == 0 {
            self.selected_row = 0;
            return;
        }
        self.selected_row = ((self.selected_row as i32 + delta).clamp(0, len as i32 - 1)) as usize;
    }

    pub fn activate_selected(&mut self, on_mutation: &OnMutation) {
        let Some(key) = self.visible_rows().get(self.selected_row).copied() else {
            return;
        };
        if key == "workflowSkippedRunsKept" {
            return;
        }
        let current = match key {
            "boringSidebarEnabled" => self.settings.boring_sidebar_enabled,
            "boringSidebarMultilineRows" => self.settings.boring_sidebar_multiline_rows,
            "guestSharingEnabled" => self.settings.guest_sharing_enabled,
            "linkedEnvironmentsEnabled" => self.settings.linked_environments_enabled,
            "workflowsEnabled" => self.settings.workflows_enabled,
            "promptSuggestionsEnabled" => self.settings.prompt_suggestions_enabled,
            "simlockDeviceHostsEnabled" => self.settings.simlock_device_hosts_enabled,
            "fastWorktreeCheckout" => self.settings.fast_worktree_checkout,
            _ => return,
        };
        self.set_flag(key, !current, on_mutation);
    }
}

pub fn visible_range(
    scroll_top: f32,
    viewport_height: f32,
    row_height: f32,
    total: usize,
) -> Range<usize> {
    if total == 0 || viewport_height <= 0.0 || row_height <= 0.0 {
        return 0..0;
    }
    let first = ((scroll_top / row_height).floor().max(0.0) as usize).min(total);
    let visible = (viewport_height / row_height).ceil().max(1.0) as usize;
    first..(first + visible).min(total)
}

pub struct LabsScreen {
    theme: Theme,
    page: Page,
    model: LabsModel,
    on_mutation: OnMutation,
    on_navigate: OnNavigate,
}

impl LabsScreen {
    pub fn new(
        theme: Theme,
        page: Page,
        model: LabsModel,
        on_mutation: OnMutation,
        on_navigate: OnNavigate,
    ) -> Self {
        Self {
            theme,
            page,
            model,
            on_mutation,
            on_navigate,
        }
    }

    pub fn page(&self) -> Page {
        self.page
    }

    pub fn model(&self) -> &LabsModel {
        &self.model
    }

    fn toggle(
        &self,
        key: &'static str,
        label: &'static str,
        checked: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("labs-toggle-{key}"))
            .checked(checked)
            .disabled(disabled)
            .aria_label(label)
            .on_change(
                cx.listener(move |this, checked: &bool, _: &mut Window, cx| {
                    let on_mutation = Arc::clone(&this.on_mutation);
                    this.model.set_flag(key, *checked, &on_mutation);
                    cx.notify();
                }),
            )
    }

    fn row(&self, key: &'static str, cx: &mut Context<Self>) -> SettingsRow {
        let settings = &self.model.settings;
        let read_only = self.model.read_only();
        let (title, description, checked) = match key {
            "boringSidebarEnabled" => (
                copy::BORING_SIDEBAR,
                copy::BORING_SIDEBAR_DESCRIPTION.to_owned(),
                settings.boring_sidebar_enabled,
            ),
            "guestSharingEnabled" => (
                copy::GUEST_LINKS,
                if self.model.guest_links_sign_in() {
                    copy::GUEST_LINKS_SIGN_IN_DESCRIPTION.to_owned()
                } else {
                    format!(
                        "{} {}. {}",
                        copy::GUEST_LINKS_DESCRIPTION_1,
                        copy::SHARING_ACCESS,
                        copy::GUEST_LINKS_DESCRIPTION_2
                    )
                },
                settings.guest_sharing_enabled,
            ),
            "linkedEnvironmentsEnabled" => (
                copy::LINKED_ENVIRONMENTS,
                format!(
                    "{} {}. {}",
                    copy::LINKED_ENVIRONMENTS_DESCRIPTION_1,
                    copy::CONNECTIONS,
                    copy::LINKED_ENVIRONMENTS_DESCRIPTION_2
                ),
                settings.linked_environments_enabled,
            ),
            "workflowsEnabled" => (
                copy::WORKFLOWS,
                copy::WORKFLOWS_DESCRIPTION.to_owned(),
                settings.workflows_enabled,
            ),
            "workflowSkippedRunsKept" => return self.skipped_runs_row(cx),
            "promptSuggestionsEnabled" => (
                copy::SUGGEST_NEXT_PROMPT,
                copy::PROMPT_SUGGESTIONS_DESCRIPTION.to_owned(),
                settings.prompt_suggestions_enabled,
            ),
            "simlockDeviceHostsEnabled" => (
                copy::SIMLOCK_HOSTS,
                format!(
                    "{} {} {} {}. {}",
                    copy::SIMLOCK_DESCRIPTION_1,
                    copy::SIMLOCK,
                    copy::SIMLOCK_POOL,
                    copy::DEVICES,
                    copy::SIMLOCK_DESCRIPTION_2
                ),
                settings.simlock_device_hosts_enabled,
            ),
            _ => (
                copy::FAST_WORKTREE,
                copy::FAST_WORKTREE_DESCRIPTION.to_owned(),
                settings.fast_worktree_checkout,
            ),
        };
        let mut row = SettingsRow::new(format!("labs-{key}"), title).description(description);
        if key == "guestSharingEnabled" {
            if let Some(denial) = self.model.guest_links_denied() {
                row = row.status(denial.to_owned());
            }
            if self.model.guest_links_sign_in() {
                let on_navigate = Arc::clone(&self.on_navigate);
                return row.control(
                    Button::new("labs-sign-in")
                        .label(copy::SIGN_IN)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, _| on_navigate("/settings/access")),
                );
            }
        }
        row = row.control(self.toggle(key, title, checked, read_only, cx));
        if key == "boringSidebarEnabled" && checked {
            row = row.nested(
                SettingsRow::new("labs-multiline", copy::BORING_SIDEBAR_MULTILINE)
                    .description(copy::BORING_SIDEBAR_MULTILINE_DESCRIPTION)
                    .control(self.toggle(
                        "boringSidebarMultilineRows",
                        copy::BORING_SIDEBAR_MULTILINE,
                        settings.boring_sidebar_multiline_rows,
                        read_only,
                        cx,
                    )),
            );
        }
        row
    }

    fn skipped_runs_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let kept = self.model.settings.workflow_skipped_runs_kept;
        let row = SettingsRow::new("labs-skipped-runs", copy::SKIPPED_RUNS_KEPT)
            .description(copy::SKIPPED_RUNS_DESCRIPTION)
            .control(div().text_sm().child(if self.model.mixed_skipped_runs {
                copy::MIXED.to_owned()
            } else {
                kept.to_string()
            }));
        if self.model.read_only()
            || (kept == DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT && !self.model.mixed_skipped_runs)
        {
            return row;
        }
        row.reset_action(
            SettingResetButton::new("labs-reset-skipped", copy::RESET_SKIPPED_RUNS).on_click(
                cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                    let on_mutation = Arc::clone(&this.on_mutation);
                    this.model.reset_skipped_runs(&on_mutation);
                    cx.notify();
                }),
            ),
        )
    }
}

impl Render for LabsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let notice = match self.model.page_state() {
            ScreenState::Loading => Some(copy::LOADING),
            ScreenState::Disconnected => Some(copy::DISCONNECTED),
            ScreenState::Failed => Some(copy::FAILED),
            ScreenState::NoPermission => Some(copy::NO_PERMISSION),
            ScreenState::Empty | ScreenState::Ready => None,
        };
        let mut page = SettingsPageContainer::new("settings-labs-page");
        if let Some(notice) = notice {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(notice),
            );
        } else {
            let mut section = SettingsSection::new("beta", copy::BETA);
            for key in self.model.visible_rows() {
                section = section.child(self.row(key, cx));
            }
            page = page.child(section);
        }
        div()
            .id("settings-labs")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(page)
    }
}

/// Opens a window showing the screen with the recorded fixture; returns the window and screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    page: Page,
    model: LabsModel,
    on_mutation: OnMutation,
    on_navigate: OnNavigate,
) -> Task<Result<(AnyWindowHandle, Entity<LabsScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        let on_navigate = Arc::clone(&on_navigate);
        cx.new(move |_| LabsScreen::new(theme, page, model, on_mutation, on_navigate))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S17";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;

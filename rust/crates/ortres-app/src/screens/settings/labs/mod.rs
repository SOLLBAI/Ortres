//! Settings → Labs and Beta: both routes show the Beta section of labs settings.
//! Follows `LabsSettingsPanel.tsx` and the `/settings/beta` redirect. Colours, sizes and fonts come
//! from `crate::theme::Theme` (F2). Controls are private to this screen until the F3 `crate::ui`
//! controls land, matching the F8 General screen.

pub mod strings;

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::Theme;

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
        checked: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        div()
            .id(SharedString::from(format!("labs-toggle-{key}")))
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
            .text_size(theme.typography.text_2xs)
            .child(if checked { copy::ON } else { copy::OFF })
            .opacity(if disabled { 0.5 } else { 1.0 })
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    let on_mutation = Arc::clone(&this.on_mutation);
                    this.model.set_flag(key, !checked, &on_mutation);
                    cx.notify();
                }),
            )
            .into_any_element()
    }
}

impl Render for LabsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let state = self.model.page_state();
        let read_only = self.model.read_only();
        let mut rows: Vec<AnyElement> = Vec::new();

        if state == ScreenState::Ready || state == ScreenState::Empty {
            let keys = self.model.visible_rows();
            let visible = visible_range(0.0, 900.0, 56.0, keys.len());
            for key in &keys[visible] {
                let (title, description, checked, disabled) = match *key {
                    "boringSidebarEnabled" => (
                        copy::BORING_SIDEBAR,
                        copy::BORING_SIDEBAR_DESCRIPTION,
                        self.model.settings.boring_sidebar_enabled,
                        read_only,
                    ),
                    "workflowSkippedRunsKept" => {
                        let kept = if self.model.mixed_skipped_runs {
                            copy::MIXED.to_owned()
                        } else {
                            self.model.settings.workflow_skipped_runs_kept.to_string()
                        };
                        rows.push(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .gap_4()
                                .py_3()
                                .border_b_1()
                                .border_color(theme.colors.border)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(copy::SKIPPED_RUNS_DESCRIPTION)
                                        .child(
                                            div()
                                                .text_size(theme.typography.text_2xs)
                                                .text_color(theme.colors.muted_foreground)
                                                .child(kept),
                                        ),
                                )
                                .child(div().flex().gap_1().child(copy::SKIPPED_RUNS_KEPT).child(
                                    if self.model.settings.workflow_skipped_runs_kept
                                        != DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT
                                        || self.model.mixed_skipped_runs
                                    {
                                        div()
                                            .id("labs-reset-skipped")
                                            .cursor_pointer()
                                            .child(copy::RESET)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _: &mut Window, cx| {
                                                    let on_mutation = Arc::clone(&this.on_mutation);
                                                    this.model.reset_skipped_runs(&on_mutation);
                                                    cx.notify();
                                                },
                                            ))
                                            .into_any_element()
                                    } else {
                                        div().into_any_element()
                                    },
                                ))
                                .into_any_element(),
                        );
                        continue;
                    }
                    "guestSharingEnabled" => (
                        copy::GUEST_LINKS,
                        if self.model.guest_links_sign_in() {
                            copy::GUEST_LINKS_SIGN_IN_DESCRIPTION
                        } else {
                            copy::GUEST_LINKS_DESCRIPTION_1
                        },
                        self.model.settings.guest_sharing_enabled,
                        read_only || self.model.guest_links_sign_in(),
                    ),
                    "linkedEnvironmentsEnabled" => (
                        copy::LINKED_ENVIRONMENTS,
                        copy::LINKED_ENVIRONMENTS_DESCRIPTION_1,
                        self.model.settings.linked_environments_enabled,
                        read_only,
                    ),
                    "workflowsEnabled" => (
                        copy::WORKFLOWS,
                        copy::WORKFLOWS_DESCRIPTION,
                        self.model.settings.workflows_enabled,
                        read_only,
                    ),
                    "promptSuggestionsEnabled" => (
                        copy::SUGGEST_NEXT_PROMPT,
                        copy::PROMPT_SUGGESTIONS_DESCRIPTION,
                        self.model.settings.prompt_suggestions_enabled,
                        read_only,
                    ),
                    "simlockDeviceHostsEnabled" => (
                        copy::SIMLOCK_HOSTS,
                        copy::SIMLOCK_DESCRIPTION_2,
                        self.model.settings.simlock_device_hosts_enabled,
                        read_only,
                    ),
                    _ => (
                        copy::FAST_WORKTREE,
                        copy::FAST_WORKTREE_DESCRIPTION,
                        self.model.settings.fast_worktree_checkout,
                        read_only,
                    ),
                };
                let control = if *key == "guestSharingEnabled" && self.model.guest_links_sign_in() {
                    let on_navigate = Arc::clone(&self.on_navigate);
                    div()
                        .id("labs-sign-in")
                        .px_3()
                        .py_1()
                        .rounded(theme.sizes.radius_sm)
                        .border_1()
                        .border_color(theme.colors.border)
                        .text_size(theme.typography.text_2xs)
                        .cursor_pointer()
                        .child(copy::SIGN_IN)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _: &mut Window, _| {
                            on_navigate("/settings/access");
                        }))
                        .into_any_element()
                } else {
                    self.toggle(key, checked, disabled, cx)
                };
                let mut row = div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(
                        div().flex().flex_col().gap_1().child(title).child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(description),
                        ),
                    )
                    .child(control);
                if let Some(denial) = self.model.guest_links_denied() {
                    if *key == "guestSharingEnabled" {
                        row = row.child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(theme.colors.warning)
                                .child(denial.to_owned()),
                        );
                    }
                }
                if *key == "boringSidebarEnabled" && checked {
                    row = row.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pl_3()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child(copy::BORING_SIDEBAR_MULTILINE)
                                    .child(self.toggle(
                                        "boringSidebarMultilineRows",
                                        self.model.settings.boring_sidebar_multiline_rows,
                                        read_only,
                                        cx,
                                    )),
                            )
                            .into_any_element(),
                    );
                }
                rows.push(row.into_any_element());
            }
        }

        let body = match state {
            ScreenState::Loading => div().child(copy::LOADING).into_any_element(),
            ScreenState::Disconnected => div().child(copy::DISCONNECTED).into_any_element(),
            ScreenState::Failed => div()
                .text_color(theme.colors.error)
                .child(copy::FAILED)
                .into_any_element(),
            ScreenState::NoPermission => div()
                .text_color(theme.colors.muted_foreground)
                .child(copy::NO_PERMISSION)
                .into_any_element(),
            ScreenState::Empty => div().child(copy::BETA).into_any_element(),
            ScreenState::Ready => div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows)
                .into_any_element(),
        };

        div()
            .id("settings-labs")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_size(px(20.0)).child(copy::BETA))
                    .child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(self.model.environment_label.clone()),
                    )
                    .child(body),
            )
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

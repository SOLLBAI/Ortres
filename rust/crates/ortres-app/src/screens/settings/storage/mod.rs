//! Settings → Storage / Maintenance (S18, #4182): agent history, updates, cleanup with its
//! confirmation and last run, database reclaim notice and uninstall from `StorageSettings.tsx`,
//! `DatabaseStorageNotice.tsx`, `UninstallSettingsSection.tsx` and `MaintenanceSettingsPanel`.
//! Recorded fixture data, one mutation callback (F4 server commands), F2 theme tokens and private
//! controls per F3 #4145 until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct CleanupCounts {
    pub removed: u32,
    pub kept: u32,
    pub failed: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CleanupReport {
    pub bytes_freed: u64,
    pub counts: CleanupCounts,
    pub finished_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DatabaseNotice {
    pub amount_bytes: u64,
    pub compact_command: String,
    pub restart_minutes: u32,
    pub reclaim_failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UninstallPlan {
    pub cli_command_path: String,
    pub confirmation_phrase: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CleanupState {
    Idle,
    Running,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StorageModel {
    pub state: LoadState,
    pub can_write: bool,
    pub enable_agent_history_import: bool,
    pub enable_provider_update_checks: bool,
    pub continue_threads_after_server_update: bool,
    pub browser_artifacts_after_days: Option<u32>,
    pub logs_after_days: Option<u32>,
    pub environment_label: String,
    pub cleanup_state: CleanupState,
    pub report: Option<CleanupReport>,
    pub report_loading: bool,
    pub report_failed: bool,
    pub database: Option<DatabaseNotice>,
    pub reclaim_confirm_open: bool,
    pub uninstall_open: bool,
    pub uninstall_confirm_text: String,
    pub uninstall_plan: Option<UninstallPlan>,
    pub uninstall_running: bool,
}

impl Default for StorageModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            enable_agent_history_import: false,
            enable_provider_update_checks: true,
            continue_threads_after_server_update: false,
            browser_artifacts_after_days: Some(30),
            logs_after_days: Some(14),
            environment_label: String::new(),
            cleanup_state: CleanupState::Idle,
            report: None,
            report_loading: false,
            report_failed: false,
            database: None,
            reclaim_confirm_open: false,
            uninstall_open: false,
            uninstall_confirm_text: String::new(),
            uninstall_plan: None,
            uninstall_running: false,
        }
    }
}

impl StorageModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let cleanup = settings
            .get("storageCleanup")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canWrite").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let report = value.get("cleanupReport").map(|report| CleanupReport {
            bytes_freed: report
                .get("bytesFreed")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            counts: CleanupCounts {
                removed: report
                    .get("counts")
                    .and_then(|counts| counts.get("removed"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32,
                kept: report
                    .get("counts")
                    .and_then(|counts| counts.get("kept"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32,
                failed: report
                    .get("counts")
                    .and_then(|counts| counts.get("failed"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32,
            },
            finished_at: report
                .get("finishedAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
        let database = value.get("database").map(|database| DatabaseNotice {
            amount_bytes: database
                .get("amountBytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            compact_command: database
                .get("compactCommand")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            restart_minutes: database
                .get("restartMinutes")
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32,
            reclaim_failure: database
                .get("reclaimFailure")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
        let uninstall_plan = value.get("uninstall").map(|plan| UninstallPlan {
            cli_command_path: plan
                .get("cliCommandPath")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            confirmation_phrase: plan
                .get("confirmationPhrase")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
        Self {
            state,
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            enable_agent_history_import: settings
                .get("enableAgentHistoryImport")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            enable_provider_update_checks: settings
                .get("enableProviderUpdateChecks")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            continue_threads_after_server_update: settings
                .get("continueThreadsAfterServerUpdate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            browser_artifacts_after_days: cleanup
                .get("browserArtifactsAfterDays")
                .and_then(Value::as_u64)
                .map(|days| days as u32),
            logs_after_days: cleanup
                .get("logsAfterDays")
                .and_then(Value::as_u64)
                .map(|days| days as u32),
            environment_label: value
                .get("environmentLabel")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            report: report.filter(|_| {
                !value
                    .get("reportMissing")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            }),
            report_loading: value
                .get("reportLoading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            report_failed: value
                .get("reportFailed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            database,
            uninstall_plan,
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn uninstall_confirmed(&self) -> bool {
        self.uninstall_plan.as_ref().is_some_and(|plan| {
            plan.confirmation_phrase
                .eq_ignore_ascii_case(self.uninstall_confirm_text.trim())
        })
    }

    pub fn cleanup_summary(&self) -> String {
        if self.report_failed {
            return copy::COULD_NOT_LOAD_LAST_RUN.to_owned();
        }
        if self.report_loading {
            return copy::LOADING_LAST_RUN.to_owned();
        }
        let Some(report) = &self.report else {
            return copy::CLEANUP_NOT_RUN.to_owned();
        };
        format!(
            "{} removed, {} kept{}",
            report.counts.removed,
            report.counts.kept,
            if report.counts.failed > 0 {
                format!(", {} failed", report.counts.failed)
            } else {
                String::new()
            }
        )
    }

    /// The one mutation path; callbacks receive the F4 server command payload.
    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("setAgentHistoryImport") => {
                let Some(value) = action.get("value").and_then(Value::as_bool) else {
                    return;
                };
                self.enable_agent_history_import = value;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "enableAgentHistoryImport": value } }),
                );
            }
            Some("setProviderUpdateChecks") => {
                let Some(value) = action.get("value").and_then(Value::as_bool) else {
                    return;
                };
                self.enable_provider_update_checks = value;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "enableProviderUpdateChecks": value } }),
                );
            }
            Some("setContinueThreadsAfterServerUpdate") => {
                let Some(value) = action.get("value").and_then(Value::as_bool) else {
                    return;
                };
                self.continue_threads_after_server_update = value;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "continueThreadsAfterServerUpdate": value } }),
                );
            }
            Some("runCleanup") => {
                self.cleanup_state = CleanupState::Running;
                on_mutation(&json!({ "type": "runStorageCleanup" }));
            }
            Some("cleanupFinished") => {
                self.cleanup_state = CleanupState::Idle;
                self.report = action.get("report").map(|report| CleanupReport {
                    bytes_freed: report
                        .get("bytesFreed")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    counts: CleanupCounts {
                        removed: report
                            .get("counts")
                            .and_then(|counts| counts.get("removed"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        kept: report
                            .get("counts")
                            .and_then(|counts| counts.get("kept"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        failed: report
                            .get("counts")
                            .and_then(|counts| counts.get("failed"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                    },
                    finished_at: report
                        .get("finishedAt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
                on_mutation(&json!({ "type": "cleanupFinished" }));
            }
            Some("cleanupFailed") => {
                self.cleanup_state = CleanupState::Failed;
                on_mutation(&json!({ "type": "cleanupFailed" }));
            }
            Some("openReclaimConfirm") => self.reclaim_confirm_open = true,
            Some("closeReclaimConfirm") => self.reclaim_confirm_open = false,
            Some("confirmReclaim") => {
                self.reclaim_confirm_open = false;
                if let Some(database) = &mut self.database {
                    database.reclaim_failure = None;
                }
                on_mutation(&json!({ "type": "reclaimDatabaseSpace" }));
            }
            Some("openUninstall") => self.uninstall_open = true,
            Some("closeUninstall") => {
                self.uninstall_open = false;
                self.uninstall_confirm_text.clear();
            }
            Some("setConfirmPhrase") => {
                if let Some(text) = action.get("value").and_then(Value::as_str) {
                    self.uninstall_confirm_text = text.to_owned();
                }
            }
            Some("confirmUninstall") => {
                if !self.uninstall_confirmed() || self.uninstall_running {
                    return;
                }
                self.uninstall_running = true;
                on_mutation(&json!({ "type": "uninstallOrtres" }));
            }
            _ => return,
        }
    }
}

pub struct StorageScreen {
    theme: Theme,
    model: StorageModel,
    on_mutation: OnMutation,
}

impl StorageScreen {
    pub fn new(theme: Theme, model: StorageModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &StorageModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        cx.notify();
    }
}

impl Render for StorageScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String,
                      label: &'static str,
                      action: Value,
                      disabled: bool,
                      cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled && !disabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.dispatch(action.clone(), cx);
                        },
                    ))
                })
                .child(label)
                .into_any_element()
        };
        let row = |title: String, description: String, control: AnyElement| {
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
                        .child(div().child(title))
                        .when(!description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(description),
                            )
                        }),
                )
                .child(control)
                .into_any_element()
        };
        let toggle = |key: &'static str, value: bool, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("storage-toggle-{key}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(if value {
                    theme.colors.accent
                } else {
                    theme.colors.muted
                })
                .text_color(if value {
                    theme.colors.accent_foreground
                } else {
                    theme.colors.muted_foreground
                })
                .child(if value { "On" } else { "Off" })
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.dispatch(json!({ "type": key, "value": !value }), cx);
                        },
                    ))
                })
                .into_any_element()
        };
        let card = |rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows)
                .into_any_element()
        };
        let section = |title: &'static str, rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(muted)
                        .child(title),
                )
                .child(card(rows))
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div().text_color(muted).child("Loading…").into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child("An error occurred.")
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::COULD_NOT_LOAD_LAST_RUN)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::SOMETHING_WRONG)
                .into_any_element(),
            LoadState::Ready => {
                let mut sections = Vec::new();
                sections.push(section(
                    copy::AGENT_HISTORY,
                    vec![row(
                        copy::AGENT_HISTORY_IMPORT.to_owned(),
                        copy::AGENT_HISTORY_DESCRIPTION.to_owned(),
                        toggle(
                            "setAgentHistoryImport",
                            self.model.enable_agent_history_import,
                            cx,
                        ),
                    )],
                ));
                sections.push(section(
                    copy::UPDATES,
                    vec![
                        row(
                            copy::CHECK_PROVIDER_VERSIONS.to_owned(),
                            copy::PROVIDER_CHECKS_DESCRIPTION.to_owned(),
                            toggle(
                                "setProviderUpdateChecks",
                                self.model.enable_provider_update_checks,
                                cx,
                            ),
                        ),
                        row(
                            "Continue threads after server update".to_owned(),
                            copy::CONTINUE_THREADS.to_owned(),
                            toggle(
                                "setContinueThreadsAfterServerUpdate",
                                self.model.continue_threads_after_server_update,
                                cx,
                            ),
                        ),
                    ],
                ));
                let running = self.model.cleanup_state == CleanupState::Running;
                sections.push(section(
                    copy::CLEANUP,
                    vec![
                        row(
                            copy::DELETE_NOW.to_owned(),
                            copy::DELETE_NOW_DESCRIPTION.to_owned(),
                            button(
                                "storage-cleanup-now".to_owned(),
                                if running {
                                    copy::DELETING
                                } else {
                                    copy::DELETE_NOW
                                },
                                json!({ "type": "runCleanup" }),
                                running,
                                cx,
                            ),
                        ),
                        row(
                            copy::LAST_RUN.to_owned(),
                            self.model.cleanup_summary(),
                            button(
                                "storage-refresh-report".to_owned(),
                                copy::LAST_RUN,
                                json!({ "type": "noop" }),
                                false,
                                cx,
                            ),
                        ),
                    ],
                ));
                if let Some(database) = &self.model.database {
                    sections.push(section(
                        copy::DATABASE,
                        vec![row(
                            copy::RECLAIM_DATABASE_SPACE.to_owned(),
                            format!(
                                "{} · {}",
                                copy::DATABASE_HOLD_SPACE,
                                database.compact_command
                            ),
                            button(
                                "storage-reclaim".to_owned(),
                                copy::RESTART_AND_RECLAIM,
                                json!({ "type": "openReclaimConfirm" }),
                                false,
                                cx,
                            ),
                        )],
                    ));
                }
                if let Some(plan) = &self.model.uninstall_plan {
                    sections.push(section(
                        copy::DANGER,
                        vec![row(
                            copy::UNINSTALL.to_owned(),
                            format!("{} {}", copy::CLI_COMMAND, plan.cli_command_path),
                            button(
                                "storage-uninstall".to_owned(),
                                copy::UNINSTALL,
                                json!({ "type": "openUninstall" }),
                                false,
                                cx,
                            ),
                        )],
                    ));
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(sections)
                    .into_any_element()
            }
        };
        div()
            .id("settings-storage")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child("Storage & maintenance"))
                    .when(self.model.reclaim_confirm_open, |el| {
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.popover)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(copy::RECLAIM_DATABASE_SPACE)
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "storage-reclaim-cancel".to_owned(),
                                            copy::CANCEL,
                                            json!({ "type": "closeReclaimConfirm" }),
                                            false,
                                            cx,
                                        ))
                                        .child(button(
                                            "storage-reclaim-confirm".to_owned(),
                                            copy::RESTART_AND_RECLAIM,
                                            json!({ "type": "confirmReclaim" }),
                                            false,
                                            cx,
                                        )),
                                ),
                        )
                    })
                    .when(self.model.uninstall_open, |el| {
                        let confirmed = self.model.uninstall_confirmed();
                        let running = self.model.uninstall_running;
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.warning)
                                .bg(theme.colors.popover)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(copy::UNINSTALL_CONFIRM)
                                .child(copy::ITEMS_TO_REMOVE)
                                .child(copy::BACKGROUND_SERVICE)
                                .when(self.model.uninstall_plan.as_ref().is_some(), |el| {
                                    el.child(format!(
                                        "{} {}",
                                        copy::CLI_COMMAND,
                                        self.model
                                            .uninstall_plan
                                            .as_ref()
                                            .map(|plan| plan.cli_command_path.as_str())
                                            .unwrap_or_default()
                                    ))
                                })
                                .child(copy::TYPE_TO_CONFIRM)
                                .child(div().child(self.model.uninstall_confirm_text.clone()))
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "storage-uninstall-cancel".to_owned(),
                                            copy::CANCEL,
                                            json!({ "type": "closeUninstall" }),
                                            false,
                                            cx,
                                        ))
                                        .child(button(
                                            "storage-uninstall-confirm".to_owned(),
                                            if running {
                                                copy::UNINSTALLING
                                            } else {
                                                copy::UNINSTALL_COMPLETELY
                                            },
                                            json!({ "type": "confirmUninstall" }),
                                            !confirmed || running,
                                            cx,
                                        )),
                                ),
                        )
                    })
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: StorageModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<StorageScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| StorageScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S18";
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

//! What the Storage page shows and the settings patches it sends.

use serde_json::{Value, json};

use super::{OnMutation, copy};
use ortres_shared::date_parse::date_parse;

use crate::screens::settings::archived::ago;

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
    pub removed: u64,
    pub kept: u64,
    pub failed: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CleanupEntry {
    pub kind: String,
    pub outcome: String,
    pub reason: String,
    pub path: Option<String>,
    pub project_path: Option<String>,
    pub thread_id: Option<String>,
    pub thread_title: Option<String>,
    pub bytes: Option<u64>,
    pub files: Option<u64>,
}

impl CleanupEntry {
    fn from_json(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            kind: text("kind").unwrap_or_default(),
            outcome: text("outcome").unwrap_or_default(),
            reason: text("reason").unwrap_or_default(),
            path: text("path"),
            project_path: text("projectPath"),
            thread_id: text("threadId"),
            thread_title: text("threadTitle"),
            bytes: value.get("bytes").and_then(Value::as_u64),
            files: value.get("files").and_then(Value::as_u64),
        }
    }

    /// The folder name for a thread's worktree, the whole path for one that no thread owns.
    pub fn name(&self) -> String {
        match self.kind.as_str() {
            "logs" => copy::ROTATED_LOGS.to_owned(),
            "browser-artifacts" => copy::BROWSER_ARTIFACTS.to_owned(),
            _ => self
                .path
                .as_deref()
                .and_then(|path| match self.thread_id {
                    None => Some(path),
                    Some(_) => path.split(['/', '\\']).rfind(|part| !part.is_empty()),
                })
                .unwrap_or(copy::WORKTREES)
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CleanupReport {
    pub bytes_freed: u64,
    pub counts: CleanupCounts,
    pub finished_at: String,
    pub entries: Vec<CleanupEntry>,
    pub omitted: u64,
}

impl CleanupReport {
    pub(super) fn from_json(value: &Value) -> Self {
        let number = |value: Option<&Value>| value.and_then(Value::as_u64).unwrap_or(0);
        let counts = value.get("counts");
        let count = |key: &str| number(counts.and_then(|counts| counts.get(key)));
        Self {
            bytes_freed: number(value.get("bytesFreed")),
            counts: CleanupCounts {
                removed: count("removed"),
                kept: count("kept"),
                failed: count("failed"),
            },
            finished_at: value
                .get("finishedAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            entries: value
                .get("entries")
                .and_then(Value::as_array)
                .map(|entries| entries.iter().map(CleanupEntry::from_json).collect())
                .unwrap_or_default(),
            omitted: number(value.get("omittedCount")),
        }
    }

    pub fn counts_label(&self) -> String {
        let template = if self.counts.failed > 0 {
            copy::REMOVED_KEPT_FAILED
        } else {
            copy::REMOVED_KEPT
        };
        template
            .replace("{removed}", &self.counts.removed.to_string())
            .replace("{kept}", &self.counts.kept.to_string())
            .replace("{failed}", &self.counts.failed.to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DatabaseNotice {
    pub amount_bytes: u64,
    pub compact_command: String,
    pub restart_minutes: u64,
    pub reclaim_failure: Option<String>,
    pub can_reclaim: bool,
}

impl DatabaseNotice {
    /// The answer of `server.getDatabaseStorage`; only 1 GiB of freed space or more is worth
    /// offering to reclaim (`DATABASE_COMPACTION_RECOMMENDED_BYTES`).
    pub fn from_status(status: &Value) -> Option<Self> {
        const GIB: u64 = 1 << 30;
        let number = |key: &str| status.get(key).and_then(Value::as_u64).unwrap_or(0);
        let text = |key: &str| status.get(key).and_then(Value::as_str).map(str::to_owned);
        let reclaimable = number("reclaimableBytes");
        if reclaimable < GIB {
            return None;
        }
        let live = number("databaseBytes").saturating_sub(reclaimable);
        Some(Self {
            amount_bytes: reclaimable,
            compact_command: text("compactCommand").unwrap_or_default(),
            restart_minutes: live.div_ceil(2 * GIB).max(1),
            reclaim_failure: text("reclaimFailure"),
            can_reclaim: status.get("canReclaim").and_then(Value::as_bool) == Some(true),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CleanupState {
    Idle,
    Running,
    Failed,
}

/// `storageCleanup`'s worktree rules, with the contract's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct WorktreeRules {
    pub on_delete: bool,
    pub on_merge: bool,
    pub after_days: Option<u64>,
    pub settled_after_days: Option<u64>,
    pub unchanged: bool,
    pub keep_when: String,
}

impl Default for WorktreeRules {
    fn default() -> Self {
        Self {
            on_delete: false,
            on_merge: false,
            after_days: None,
            settled_after_days: None,
            unchanged: false,
            keep_when: "uncommitted-changes".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StorageModel {
    pub state: LoadState,
    pub can_write: bool,
    pub enable_agent_history_import: bool,
    pub enable_provider_update_checks: bool,
    pub continue_threads_after_server_update: bool,
    pub keep_awake_while_agents_work: bool,
    /// `backgroundActivity.profile`, which may be `custom`.
    pub background_profile: String,
    /// The preset that a `custom` profile starts from.
    pub background_base_profile: String,
    pub worktrees_directory: String,
    pub rules: WorktreeRules,
    pub browser_artifacts_after_days: Option<u64>,
    pub logs_after_days: Option<u64>,
    pub environment_label: String,
    pub cleanup_state: CleanupState,
    pub report: Option<CleanupReport>,
    pub report_loading: bool,
    pub report_failed: bool,
    pub database: Option<DatabaseNotice>,
    pub database_dismissed: bool,
    pub reclaim_confirm_open: bool,
    pub reclaim_requested: bool,
}

impl Default for StorageModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            enable_agent_history_import: false,
            enable_provider_update_checks: true,
            continue_threads_after_server_update: false,
            keep_awake_while_agents_work: true,
            background_profile: "balanced".to_owned(),
            background_base_profile: "balanced".to_owned(),
            worktrees_directory: String::new(),
            rules: WorktreeRules::default(),
            browser_artifacts_after_days: None,
            logs_after_days: None,
            environment_label: String::new(),
            cleanup_state: CleanupState::Idle,
            report: None,
            report_loading: false,
            report_failed: false,
            database: None,
            database_dismissed: false,
            reclaim_confirm_open: false,
            reclaim_requested: false,
        }
    }
}

impl StorageModel {
    pub fn from_fixture(value: &Value) -> Self {
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canWrite").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let flag = |key: &str| value.get(key).and_then(Value::as_bool);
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
                .unwrap_or(1),
            reclaim_failure: database
                .get("reclaimFailure")
                .and_then(Value::as_str)
                .map(str::to_owned),
            can_reclaim: database.get("canReclaim").and_then(Value::as_bool) == Some(true),
        });
        let mut model = Self {
            state,
            can_write: flag("canWrite").unwrap_or(true),
            environment_label: value
                .get("environmentLabel")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            report: value
                .get("cleanupReport")
                .filter(|_| flag("reportMissing") != Some(true))
                .map(CleanupReport::from_json),
            report_loading: flag("reportLoading").unwrap_or(false),
            report_failed: flag("reportFailed").unwrap_or(false),
            database,
            ..Self::default()
        };
        if let Some(settings) = value.get("settings") {
            model.apply(settings);
        }
        model
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    /// Takes a `ServerSettings` object, or a patch of one.
    pub(super) fn apply(&mut self, patch: &Value) {
        let flag = |value: &Value, key: &str, field: &mut bool| {
            if let Some(next) = value.get(key).and_then(Value::as_bool) {
                *field = next;
            }
        };
        let days = |value: &Value, key: &str, field: &mut Option<u64>| {
            if let Some(next) = value.get(key) {
                *field = next.as_u64();
            }
        };
        let text = |value: &Value, key: &str, field: &mut String| {
            if let Some(next) = value.get(key).and_then(Value::as_str) {
                *field = next.to_owned();
            }
        };
        flag(
            patch,
            "enableAgentHistoryImport",
            &mut self.enable_agent_history_import,
        );
        flag(
            patch,
            "enableProviderUpdateChecks",
            &mut self.enable_provider_update_checks,
        );
        flag(
            patch,
            "continueThreadsAfterServerUpdate",
            &mut self.continue_threads_after_server_update,
        );
        flag(
            patch,
            "keepAwakeWhileAgentsWork",
            &mut self.keep_awake_while_agents_work,
        );
        text(patch, "worktreesDirectory", &mut self.worktrees_directory);
        if let Some(activity) = patch.get("backgroundActivity") {
            text(activity, "profile", &mut self.background_profile);
            text(activity, "baseProfile", &mut self.background_base_profile);
        }
        if let Some(cleanup) = patch.get("storageCleanup") {
            let rules = &mut self.rules;
            flag(cleanup, "worktreeOnDelete", &mut rules.on_delete);
            flag(cleanup, "worktreeOnMerge", &mut rules.on_merge);
            flag(cleanup, "worktreeUnchanged", &mut rules.unchanged);
            days(cleanup, "worktreeAfterDays", &mut rules.after_days);
            days(
                cleanup,
                "worktreeSettledAfterDays",
                &mut rules.settled_after_days,
            );
            text(cleanup, "worktreeKeepWhen", &mut rules.keep_when);
            days(
                cleanup,
                "browserArtifactsAfterDays",
                &mut self.browser_artifacts_after_days,
            );
            days(cleanup, "logsAfterDays", &mut self.logs_after_days);
        }
    }

    /// Sends one `server.updateSettings` patch.
    pub fn update(&mut self, patch: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        self.apply(&patch);
        on_mutation(&json!({ "type": "updateSettings", "patch": patch }));
    }

    /// The stored age of a retention rule, by its `storageCleanup` key.
    pub fn retention(&self, key: &str) -> Option<u64> {
        match key {
            "worktreeAfterDays" => self.rules.after_days,
            "worktreeSettledAfterDays" => self.rules.settled_after_days,
            "browserArtifactsAfterDays" => self.browser_artifacts_after_days,
            "logsAfterDays" => self.logs_after_days,
            _ => None,
        }
    }

    pub fn set_retention(&mut self, key: &str, days: Option<u64>, on_mutation: &OnMutation) {
        if self.retention(key) != days {
            self.update(json!({ "storageCleanup": { key: days } }), on_mutation);
        }
    }

    /// Saves typed or stepped text as an age within the contract's bounds; other text saves nothing.
    pub fn commit_retention(&mut self, key: &str, text: &str, on_mutation: &OnMutation) {
        let minimum = if key == "worktreeSettledAfterDays" {
            0
        } else {
            1
        };
        if let Ok(days) = text.trim().parse::<u64>() {
            self.set_retention(key, Some(days.clamp(minimum, 3650)), on_mutation);
        }
    }

    pub fn background_is_advanced(&self) -> bool {
        self.background_profile == "custom"
    }

    pub fn background_description(&self) -> String {
        let preset = if self.background_is_advanced() {
            &self.background_base_profile
        } else {
            &self.background_profile
        };
        let (label, description) = match preset.as_str() {
            "performance" => (copy::PERFORMANCE, copy::PERFORMANCE_DESCRIPTION),
            "battery-saver" => (copy::BATTERY_SAVER, copy::BATTERY_SAVER_DESCRIPTION),
            _ => (copy::BALANCED, copy::BALANCED_DESCRIPTION),
        };
        if self.background_is_advanced() {
            copy::CUSTOM_INTERVALS.replace("{profile}", label)
        } else {
            description.to_owned()
        }
    }

    pub fn keep_when_description(&self) -> &'static str {
        match self.rules.keep_when.as_str() {
            "any-local-files" => copy::ANY_LOCAL_FILES_DESCRIPTION,
            "tracked-changes" => copy::TRACKED_CHANGES_DESCRIPTION,
            _ => copy::UNCOMMITTED_CHANGES_DESCRIPTION,
        }
    }

    fn has_rules(&self) -> bool {
        self.browser_artifacts_after_days.is_some()
            || self.logs_after_days.is_some()
            || self.rules.after_days.is_some()
            || self.rules.settled_after_days.is_some()
            || self.rules.on_merge
            || self.rules.on_delete
            || self.rules.unchanged
    }

    /// The line under "Delete now": what it removes, or how the last run went.
    pub fn delete_now_description(&self, now_ms: u64) -> String {
        if !self.has_rules() {
            return copy::DELETE_NOW_DESCRIPTION.to_owned();
        }
        match &self.report {
            Some(report) => copy::LAST_RUN_AT
                .replace(
                    "{when}",
                    &date_parse(&report.finished_at)
                        .map(|finished| ago(now_ms as i64 - finished))
                        .unwrap_or_default(),
                )
                .replace("{bytes}", &format_bytes(report.bytes_freed)),
            None if self.report_failed => copy::COULD_NOT_LOAD_LAST_RUN.to_owned(),
            None if self.report_loading => copy::LOADING_LAST_RUN.to_owned(),
            None => copy::CLEANUP_NOT_RUN.to_owned(),
        }
    }

    /// The one path for server commands other than settings patches.
    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("runCleanup") => {
                self.cleanup_state = CleanupState::Running;
                on_mutation(&json!({ "type": "runStorageCleanup" }));
            }
            Some("cleanupFinished") => {
                self.cleanup_state = CleanupState::Idle;
                self.report = action.get("report").map(CleanupReport::from_json);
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
                self.reclaim_requested = true;
                if let Some(database) = &mut self.database {
                    database.reclaim_failure = None;
                }
                on_mutation(&json!({ "type": "reclaimDatabaseSpace" }));
            }
            _ => (),
        }
    }
}

/// As `formatBytes` in the web app writes sizes.
pub fn format_bytes(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    let scaled = |value: f64| {
        if value >= 100.0 {
            format!("{value:.0}")
        } else if value >= 10.0 {
            format!("{value:.1}")
        } else {
            format!("{value:.2}")
        }
    };
    let units = ["KB", "MB", "GB", "TB"];
    let mut next = value as f64 / 1024.0;
    let mut unit = 0;
    while scaled(next).parse::<f64>().unwrap_or(0.0) >= 1024.0 && unit + 1 < units.len() {
        next /= 1024.0;
        unit += 1;
    }
    format!("{} {}", scaled(next), units[unit])
}

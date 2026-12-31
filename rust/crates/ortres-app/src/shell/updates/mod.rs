//! Updates: the button, progress, release notes and update-everything plan.
//! Rules ported from `desktopUpdate.logic.ts` and `sidebar/updateEverything.logic.ts`.
//! Rendering will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const VISIBLE_ROWS: usize = 50;
const SLOW_AFTER_MS: i64 = 180_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Desktop {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub available_version: Option<String>,
    #[serde(default)]
    pub downloaded_version: Option<String>,
    #[serde(default)]
    pub download_percent: Option<f64>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub error_context: Option<String>,
    #[serde(default)]
    pub not_applied_version: Option<String>,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub host_arch: Option<String>,
    #[serde(default)]
    pub app_arch: Option<String>,
    #[serde(default)]
    pub managed_denial: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseNotes {
    pub version: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub days_ago: i64,
    #[serde(default)]
    pub changes: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub environment_id: String,
    pub label: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub turned_off: bool,
    #[serde(default)]
    pub hosted_by_this_app: bool,
    #[serde(default)]
    pub can_maintain: bool,
    #[serde(default)]
    pub server_version: String,
    #[serde(default)]
    pub self_update: Option<String>,
    #[serde(default)]
    pub server_installation: Option<String>,
    #[serde(default)]
    pub desktop_app_update: bool,
    #[serde(default)]
    pub desktop_app_channel_switch: bool,
    #[serde(default)]
    pub platform_os: String,
    #[serde(default)]
    pub update_status: String,
    #[serde(default)]
    pub database_migration: Option<u32>,
    #[serde(default)]
    pub connection_error: Option<String>,
    #[serde(default)]
    pub managed_updates_denied: Option<String>,
    #[serde(default)]
    pub managed_nightly_denied: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMachine {
    pub environment_id: String,
    pub label: String,
    #[serde(default)]
    pub providers: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunMachine {
    pub environment_id: String,
    pub label: String,
    #[serde(default)]
    pub updates_providers: bool,
    #[serde(default)]
    pub handed_off_version: Option<String>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub provider_failure: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    #[serde(default)]
    pub track_switch: bool,
    #[serde(default)]
    pub local_version: Option<String>,
    pub phase: String,
    #[serde(default)]
    pub restart_at: Option<i64>,
    #[serde(default)]
    pub machines: Vec<RunMachine>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_maintain: bool,
    #[serde(default)]
    pub desktop: Option<Desktop>,
    #[serde(default)]
    pub release_notes: Option<ReleaseNotes>,
    #[serde(default)]
    pub machines: Vec<Machine>,
    #[serde(default)]
    pub target_version: String,
    #[serde(default)]
    pub provider_machines: Vec<ProviderMachine>,
    #[serde(default)]
    pub run: Option<Run>,
    #[serde(default)]
    pub now: i64,
    #[serde(default)]
    pub local_version: Option<String>,
    #[serde(default)]
    pub confirm_open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Ready,
    Failed(String),
    Disconnected,
    NoPermission,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Download,
    Install,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub environment_id: String,
    pub server_label: String,
    pub self_update: String,
    pub target_version: String,
    pub track_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub environment_id: String,
    pub label: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub targets: Vec<Target>,
    pub skipped: Vec<Skipped>,
    pub rows: Vec<PlanRow>,
    pub summary: String,
    pub version: Option<String>,
    pub provider_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub environment_id: Option<String>,
    pub label: String,
    pub app: Option<&'static str>,
    pub skipped: Option<String>,
    pub providers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapsuleView {
    pub tone: &'static str,
    pub label: String,
    pub slow: Option<(String, String)>,
    pub action: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
    Check,
    Download,
    Install(String),
    OpenReleaseNotes,
    OpenReleaseUrl(String),
    UpdateEverything,
    SwitchTrack,
    ServerUpdate(String),
    CopyCommand(String),
    RetryFailed,
    DismissRun,
    Later,
    OpenSettings,
    RetryLoad,
    CopyFailed(String),
}

pub trait Callbacks {
    fn dispatch(&mut self, callback: Callback);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub visible_rows: usize,
    pub error: Option<String>,
    pub copying_error: Option<String>,
    pub palette_error: Option<String>,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        Self {
            fixture,
            visible_rows: VISIBLE_ROWS,
            error: None,
            copying_error: None,
            palette_error: None,
        }
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "loading" {
            return ViewState::Loading;
        }
        if self.fixture.connection == "disconnected" {
            return ViewState::Disconnected;
        }
        if !self.fixture.can_maintain {
            return ViewState::NoPermission;
        }
        if self.fixture.connection == "failed" {
            return ViewState::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| strings::UPDATE_FAILED.to_owned()),
            );
        }
        if self
            .fixture
            .desktop
            .as_ref()
            .is_some_and(|d| !d.enabled && d.status == "disabled")
            && self.fixture.machines.is_empty()
        {
            return ViewState::Disabled;
        }
        ViewState::Ready
    }

    pub fn desktop(&self) -> Option<&Desktop> {
        self.fixture.desktop.as_ref()
    }

    pub fn action(&self) -> Action {
        let Some(state) = &self.desktop() else {
            return Action::None;
        };
        if state.downloaded_version.is_some()
            && (state.status == "downloaded"
                || (state.status == "error"
                    && state
                        .error_context
                        .as_deref()
                        .map_or(true, |ctx| ctx == "install")))
        {
            return Action::Install;
        }
        if state.status == "available" {
            return Action::Download;
        }
        if state.status == "error"
            && state.error_context.as_deref() == Some("download")
            && state.available_version.is_some()
        {
            return Action::Download;
        }
        Action::None
    }

    pub fn downloaded_version(&self) -> Option<String> {
        let state = self.desktop()?;
        state
            .downloaded_version
            .clone()
            .or_else(|| state.available_version.clone())
    }

    pub fn button_disabled(&self) -> bool {
        self.desktop().is_some_and(|d| d.status == "downloading")
    }

    pub fn can_check(&self) -> bool {
        self.desktop().is_some_and(|state| {
            state.enabled
                && !matches!(
                    state.status.as_str(),
                    "checking" | "downloading" | "disabled"
                )
        })
    }

    pub fn disabled_reason(&self) -> Option<String> {
        let state = self.desktop();
        if let Some(denial) = state.and_then(|d| d.managed_denial.clone()) {
            return Some(denial);
        }
        let state = state?;
        if state.enabled && state.status != "disabled" {
            return None;
        }
        Some(
            state
                .message
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| strings::AUTOMATIC_UPDATES_UNAVAILABLE.to_owned()),
        )
    }

    pub fn idle_tooltip(&self) -> (String, Option<String>) {
        if let Some(detail) = self.disabled_reason() {
            return (strings::UPDATES_UNAVAILABLE.to_owned(), Some(detail));
        }
        (strings::CHECK_FOR_UPDATES.to_owned(), None)
    }

    pub fn button_tooltip(&self) -> String {
        let Some(state) = &self.desktop() else {
            return strings::CHECK_FOR_UPDATES.to_owned();
        };
        if let (Some(not_applied), Some(downloaded)) =
            (&state.not_applied_version, &state.downloaded_version)
        {
            if matches!(state.status.as_str(), "available" | "downloaded")
                && downloaded == not_applied
            {
                return strings::UPDATE_DID_NOT_APPLY.replace("{version}", not_applied);
            }
        }
        if matches!(state.status.as_str(), "available" | "error")
            && state.error_context.as_deref() == Some("download")
        {
            if let Some(version) = &state.available_version {
                return strings::DOWNLOAD_FAILED_RETRY.replace("{version}", version);
            }
        }
        match state.status.as_str() {
            "available" => match &state.available_version {
                Some(version) => strings::VERSION_READY_TO_DOWNLOAD.replace("{version}", version),
                None => strings::READY_TO_DOWNLOAD.to_owned(),
            },
            "downloading" => match state.download_percent {
                Some(percent) => strings::DOWNLOADING_PERCENT
                    .replace("{percent}", &(percent.floor() as i64).to_string()),
                None => strings::DOWNLOADING_UPDATE.to_owned(),
            },
            "downloaded" => {
                if state.error_context.as_deref() == Some("install") {
                    if let Some(version) = &state.downloaded_version {
                        return strings::INSTALL_FAILED_RETRY.replace("{version}", version);
                    }
                }
                match self.downloaded_version() {
                    Some(version) => strings::VERSION_READY_INSTALL.replace("{version}", &version),
                    None => strings::READY_INSTALL.to_owned(),
                }
            }
            "error" => {
                if state.error_context.as_deref() == Some("install") {
                    if let Some(version) = &state.downloaded_version {
                        return strings::INSTALL_FAILED_RETRY.replace("{version}", version);
                    }
                }
                if let Some(version) = &state.downloaded_version {
                    return strings::VERSION_READY_INSTALL.replace("{version}", version);
                }
                if let Some(message) = &state.message {
                    return message.clone();
                }
                strings::UPDATE_FAILED.to_owned()
            }
            "up-to-date" => {
                if state.channel != "stable" && state.channel != "nightly" {
                    return strings::UP_TO_DATE.to_owned();
                }
                strings::UP_TO_DATE.to_owned()
            }
            _ => strings::UP_TO_DATE.to_owned(),
        }
    }

    pub fn install_confirmation(&self) -> String {
        let state = self.desktop();
        let version = state.and_then(|s| {
            s.downloaded_version
                .clone()
                .or_else(|| s.available_version.clone())
        });
        match version {
            Some(version) => strings::INSTALL_UPDATE_VERSION.replace("{version}", &version),
            None => strings::INSTALL_UPDATE.to_owned(),
        }
    }

    pub fn release_url(&self) -> Option<String> {
        let version = self
            .fixture
            .release_notes
            .as_ref()
            .map(|n| n.version.clone())
            .or_else(|| self.downloaded_version())?;
        let version = version.trim();
        if version.is_empty() {
            return None;
        }
        Some(format!(
            "https://github.com/SOLLBAI/Ortres/releases/tag/v{}",
            version
        ))
    }

    pub fn history_url() -> &'static str {
        "https://github.com/SOLLBAI/Ortres/releases"
    }

    pub fn arm64_intel_warning(&self) -> bool {
        self.desktop().is_some_and(|s| {
            s.host_arch.as_deref() == Some("arm64") && s.app_arch.as_deref() == Some("x64")
        })
    }

    pub fn arch_warning_description(&self) -> String {
        let Some(state) = self.desktop() else {
            return strings::CORRECT_ARCHITECTURE.to_owned();
        };
        if !self.arm64_intel_warning() {
            return strings::CORRECT_ARCHITECTURE.to_owned();
        }
        match self.action() {
            Action::Download => strings::APPLE_SILICON_DOWNLOAD.to_owned(),
            Action::Install => strings::APPLE_SILICON_INSTALL.to_owned(),
            Action::None => strings::APPLE_SILICON_NO_UPDATE.to_owned(),
        }
        .to_owned()
    }

    pub fn release_notes_days(days_ago: i64) -> String {
        if days_ago <= 0 {
            strings::TODAY.to_owned()
        } else {
            strings::DAYS_AGO.replace("{days}", &days_ago.to_string())
        }
    }

    pub fn release_notes(&self) -> Option<&ReleaseNotes> {
        self.fixture.release_notes.as_ref()
    }

    pub fn press_main(&mut self, callbacks: &mut dyn Callbacks) {
        if self.button_disabled() || self.disabled_reason().is_some() {
            return;
        }
        match self.action() {
            Action::Download => callbacks.dispatch(Callback::Download),
            Action::Install => {
                self.fixture.confirm_open = true;
            }
            Action::None => {
                if self.can_check() {
                    callbacks.dispatch(Callback::Check);
                }
            }
        }
    }

    pub fn cancel_install(&mut self) {
        self.fixture.confirm_open = false;
    }

    pub fn confirm_install(&mut self, callbacks: &mut dyn Callbacks) {
        if self.fixture.confirm_open {
            self.fixture.confirm_open = false;
            let version = self.downloaded_version().unwrap_or_default();
            callbacks.dispatch(Callback::Install(version));
        }
    }

    pub fn report_palette_error(&mut self, action: &str, failure: Option<&str>) {
        let title = match action {
            "confirm" => strings::COULD_NOT_CONFIRM,
            "check" => strings::COULD_NOT_CHECK,
            "update-all" => strings::COULD_NOT_UPDATE_ALL,
            "download" => strings::COULD_NOT_DOWNLOAD,
            "start-download" => strings::COULD_NOT_START_DOWNLOAD,
            _ => strings::COULD_NOT_INSTALL,
        };
        let default_detail = match action {
            "confirm" => strings::CONFIRM_FAILED,
            "check" => strings::CHECK_FAILED,
            _ => strings::UNEXPECTED_ERROR,
        };
        self.palette_error = Some(format!(
            "{title}: {}",
            failure
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .unwrap_or(default_detail)
        ));
    }

    pub fn report_copy_result(
        &mut self,
        ok: bool,
        updates: bool,
        unavailable: bool,
        failure: bool,
    ) {
        if ok {
            self.copying_error = None;
            return;
        }
        let message = if unavailable {
            strings::COPY_UNAVAILABLE
        } else if failure {
            strings::COPY_FAILED
        } else if updates {
            strings::COULD_NOT_COPY
        } else {
            strings::COPY_FAILED
        };
        self.copying_error = Some(message.to_owned());
    }

    pub fn plan(&self, target_version: &str) -> Plan {
        let mut targets = Vec::new();
        let mut skipped = Vec::new();
        for machine in &self.fixture.machines {
            if machine.hosted_by_this_app {
                continue;
            }
            if machine.server_version == target_version {
                continue;
            }
            let skip = |reason: String| Skipped {
                environment_id: machine.environment_id.clone(),
                label: machine.label.clone(),
                reason,
            };
            if let Some(denial) = &machine.managed_updates_denied {
                skipped.push(skip(denial.clone()));
                continue;
            }
            if machine.turned_off {
                skipped.push(skip(strings::TURNED_OFF.to_owned()));
                continue;
            }
            if !machine.connected {
                skipped.push(skip(
                    machine
                        .connection_error
                        .clone()
                        .unwrap_or_else(|| strings::NOT_CONNECTED.to_owned()),
                ));
                continue;
            }
            if machine.server_version.is_empty() {
                skipped.push(skip(strings::STILL_LOADING.to_owned()));
                continue;
            }
            if !machine.can_maintain {
                skipped.push(skip(strings::NO_PERMISSION.to_owned()));
                continue;
            }
            if machine.update_status == "running" {
                skipped.push(skip(strings::ALREADY_UPDATING.to_owned()));
                continue;
            }
            let Some(self_update) = &machine.self_update else {
                skipped.push(skip(strings::NEEDS_MANUAL_UPDATE.to_owned()));
                continue;
            };
            if self_update == "desktop-managed" && !machine.desktop_app_update {
                skipped.push(skip(strings::UPDATE_ON_THAT_MACHINE.to_owned()));
                continue;
            }
            if machine.server_version.starts_with("0.0.0-") {
                skipped.push(skip(strings::RUNS_PREVIEW.to_owned()));
                continue;
            }
            let source_channel = channel_of(&machine.server_version);
            let target_channel = channel_of(target_version);
            if source_channel != target_channel
                && (self_update != "desktop-managed" || source_channel == "stable")
            {
                skipped.push(skip(format!("on the {source_channel} channel")));
                continue;
            }
            targets.push(Target {
                environment_id: machine.environment_id.clone(),
                server_label: machine.label.clone(),
                self_update: self_update.clone(),
                target_version: target_version.to_owned(),
                track_only: false,
            });
        }
        let provider_count = self
            .fixture
            .provider_machines
            .iter()
            .map(|m| m.providers.len())
            .sum();
        let summary = update_sentence(
            false,
            self.fixture.local_version.is_some(),
            targets.len(),
            provider_count,
        )
        .unwrap_or_else(|| "Update ".to_owned());
        let mut rows: Vec<PlanRow> = Vec::new();
        if let Some(local) = &self.fixture.local_version {
            let _ = local;
            rows.push(PlanRow {
                environment_id: None,
                label: strings::THIS_APP.to_owned(),
                app: Some("this-app"),
                skipped: None,
                providers: Vec::new(),
            });
        }
        for target in &targets {
            rows.push(PlanRow {
                environment_id: Some(target.environment_id.clone()),
                label: target.server_label.clone(),
                app: Some(if target.self_update == "desktop-managed" {
                    "desktop-app"
                } else {
                    "server"
                }),
                skipped: None,
                providers: Vec::new(),
            });
        }
        for machine in &self.fixture.provider_machines {
            rows.push(PlanRow {
                environment_id: Some(machine.environment_id.clone()),
                label: machine.label.clone(),
                app: None,
                skipped: None,
                providers: machine.providers.clone(),
            });
        }
        for machine in &skipped {
            rows.push(PlanRow {
                environment_id: Some(machine.environment_id.clone()),
                label: machine.label.clone(),
                app: None,
                skipped: Some(machine.reason.clone()),
                providers: Vec::new(),
            });
        }
        let version = self
            .fixture
            .local_version
            .clone()
            .or_else(|| targets.first().map(|t| t.target_version.clone()));
        Plan {
            targets,
            skipped,
            rows,
            summary,
            version,
            provider_count,
        }
    }

    pub fn plan_rows(&self, plan: &Plan) -> Vec<PlanRow> {
        plan.rows.iter().take(self.visible_rows).cloned().collect()
    }

    pub fn plan_title(&self, plan: &Plan) -> String {
        let count = plan.targets.len()
            + usize::from(self.fixture.local_version.is_some())
            + self.fixture.provider_machines.len();
        if count == 1 {
            strings::ONE_MACHINE.replace("{count}", "1")
        } else {
            strings::MANY_MACHINES.replace("{count}", &count.to_string())
        }
    }

    pub fn start_update_all(&mut self, callbacks: &mut dyn Callbacks) {
        if !self.fixture.can_maintain {
            return;
        }
        callbacks.dispatch(Callback::UpdateEverything);
    }

    pub fn machine_status(
        machine: &RunMachine,
        phase: &str,
        server_status: &str,
        server_stage: Option<&str>,
    ) -> &'static str {
        if let Some(result) = &machine.result {
            return if result == "done" { "done" } else { "failed" };
        }
        if machine.handed_off_version.is_some() {
            return "restarting";
        }
        if phase == "providers" && machine.updates_providers {
            return "providers";
        }
        if server_status == "running" {
            return if server_stage == Some("resuming") {
                "restarting"
            } else {
                "downloading"
            };
        }
        "waiting"
    }

    pub fn capsule(&self) -> Option<CapsuleView> {
        let run = self.fixture.run.as_ref()?;
        let now = self.fixture.now;
        if run.phase == "countdown" {
            if let Some(restart_at) = run.restart_at {
                let seconds = ((restart_at - now + 999) / 1000).max(0);
                return Some(CapsuleView {
                    tone: "default",
                    label: strings::RESTART_IN.replace("{seconds}", &seconds.to_string()),
                    slow: None,
                    action: Some("later"),
                });
            }
        }
        if run.phase == "installing" {
            return Some(CapsuleView {
                tone: "default",
                label: strings::RESTARTING.to_owned(),
                slow: None,
                action: None,
            });
        }
        let statuses: Vec<(&RunMachine, &'static str)> = run
            .machines
            .iter()
            .map(|m| (m, Self::machine_status(m, &run.phase, "idle", None)))
            .collect();
        let active: Vec<_> = statuses
            .iter()
            .filter(|(_, status)| !matches!(*status, "done" | "failed" | "waiting"))
            .collect();
        if let Some((slowest, status)) = active.iter().min_by_key(|(m, _)| m.started_at) {
            if now - slowest.started_at >= SLOW_AFTER_MS {
                return Some(CapsuleView {
                    tone: "slow",
                    label: slowest.label.clone(),
                    slow: Some((
                        status_label(status).to_owned(),
                        format_elapsed(now - slowest.started_at),
                    )),
                    action: None,
                });
            }
        }
        let done = statuses.iter().filter(|(_, s)| *s == "done").count();
        if statuses
            .iter()
            .any(|(_, s)| !matches!(*s, "done" | "failed"))
        {
            return Some(CapsuleView {
                tone: "default",
                label: strings::UPDATED_OF
                    .replace("{done}", &done.to_string())
                    .replace("{total}", &run.machines.len().to_string()),
                slow: None,
                action: None,
            });
        }
        let failed: Vec<_> = statuses.iter().filter(|(_, s)| *s == "failed").collect();
        if !failed.is_empty() {
            let can_retry = failed
                .iter()
                .any(|(m, _)| m.result.as_deref() == Some("failed"));
            return Some(CapsuleView {
                tone: "failed",
                label: if failed.len() == 1 {
                    strings::MACHINE_FAILED.replace("{machine}", &failed[0].0.label)
                } else {
                    strings::COUNT_FAILED.replace("{count}", &failed.len().to_string())
                },
                slow: None,
                action: Some(if can_retry && !run.track_switch {
                    "retry"
                } else {
                    "dismiss"
                }),
            });
        }
        let label = strings::UPDATED_OF
            .replace("{done}", &done.to_string())
            .replace("{total}", &run.machines.len().to_string());
        Some(CapsuleView {
            tone: "default",
            label,
            slow: None,
            action: None,
        })
    }

    pub fn capsule_action(&mut self, callbacks: &mut dyn Callbacks) {
        let action = self.capsule().and_then(|c| c.action);
        match action {
            Some("later") => {
                self.fixture.run = None;
                callbacks.dispatch(Callback::Later);
            }
            Some("retry") => callbacks.dispatch(Callback::RetryFailed),
            Some("dismiss") => {
                self.fixture.run = None;
                callbacks.dispatch(Callback::DismissRun);
            }
            _ => {}
        }
    }

    pub fn finished_run(&mut self) {
        let Some(run) = &self.fixture.run else { return };
        if run.phase == "servers"
            && run.local_version.is_none()
            && run
                .machines
                .iter()
                .all(|m| m.result.as_deref() == Some("done"))
        {
            self.fixture.run = None;
        }
    }

    pub fn server_action(
        &mut self,
        machine: &Machine,
        target_version: &str,
        callbacks: &mut dyn Callbacks,
    ) {
        if !machine.can_maintain || machine.hosted_by_this_app {
            return;
        }
        if machine.server_version == target_version {
            return;
        }
        if let Some(denial) = &machine.managed_updates_denied {
            self.palette_error = Some(denial.clone());
            return;
        }
        callbacks.dispatch(Callback::ServerUpdate(machine.environment_id.clone()));
    }

    pub fn copy_command(&mut self, command: String, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::CopyCommand(command));
    }

    pub fn copy_result(&mut self, ok: bool, updates: bool, callbacks: &mut dyn Callbacks) {
        self.report_copy_result(ok, updates, false, !ok);
        if !ok {
            callbacks.dispatch(Callback::CopyFailed(strings::COPY_FAILED.to_owned()));
        }
    }

    pub fn finish_failed_row(&self, label: &str) {
        self.palette_error.clone().unwrap_or_else(|| {
            format!(
                "{} — {}",
                strings::SERVER_UPDATE_FAILED_TITLE.replace("{serverLabel}", label),
                strings::SERVER_UPDATE_FAILED
            )
        });
    }

    pub fn retry_load(&mut self, callbacks: &mut dyn Callbacks) {
        self.error = None;
        callbacks.dispatch(Callback::RetryLoad);
    }

    pub fn switch_track(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::OpenSettings);
    }
}

fn channel_of(version: &str) -> &'static str {
    if version.contains("-nightly") {
        "nightly"
    } else if version.contains("-preview") {
        "preview"
    } else {
        "stable"
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "providers" => strings::UPDATING_PROVIDERS,
        "waiting" => strings::WAITING,
        "downloading" => strings::DOWNLOADING_LOWER,
        "restarting" => strings::RESTARTING_LOWER,
        "done" => strings::DONE,
        "failed" => strings::FAILED,
        _ => strings::WAITING,
    }
}

fn format_elapsed(ms: i64) -> String {
    let minutes = ms / 60_000;
    if minutes < 1 {
        "<1m".into()
    } else if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        one.replace("{n}", "1")
    } else {
        many.replace("{n}", &count.to_string())
    }
}

fn update_sentence(updated: bool, app: bool, servers: usize, providers: usize) -> Option<String> {
    let verb = if updated { "Updated" } else { "Update" };
    let server_part = || plural(servers, "1 server", "{n} servers");
    let provider_part = || plural(providers, "1 provider", "{n} providers");
    let text = match (app, servers > 0, providers > 0) {
        (true, true, true) => format!(
            "{verb} this app, {}, and {}",
            server_part(),
            provider_part()
        ),
        (true, true, false) => format!("{verb} this app and {}", server_part()),
        (true, false, true) => format!("{verb} this app and {}", provider_part()),
        (false, true, true) => format!("{verb} {} and {}", server_part(), provider_part()),
        (true, false, false) => format!("{verb} this app"),
        (false, true, false) => format!("{verb} {}", server_part()),
        (false, false, true) => format!("{verb} {}", provider_part()),
        (false, false, false) => return None,
    };
    Some(text)
}

pub fn targets_sentence(
    updated: bool,
    app: bool,
    servers: usize,
    providers: usize,
) -> Option<String> {
    update_sentence(updated, app, servers, providers)
}

pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid updates fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U8";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;

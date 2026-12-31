//! Settings → Diagnostics (S12, #4176), following the web panels
//! `DiagnosticsSettings.tsx`, `ResourceMonitorDiagnostics.tsx`, `WarmDataDiagnostics.tsx` and
//! `BackgroundActivitySettings.tsx`. State is recorded in `fixture.json` in this folder; every
//! interaction goes through one `DiagnosticsAction` callback (the F4 server calls); colours,
//! text sizes and radii come from `crate::theme::Theme` (F2). Controls follow the F3 `crate::ui`
//! contract; until F3 lands they are private here so the screen stays testable, like F8.

pub mod strings;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnAction = Arc<dyn Fn(DiagnosticsAction) + Send + Sync>;

pub const RESOURCE_HISTORY_WINDOWS: [(i64, i64); 4] = [
    (5 * 60_000, 30_000),
    (15 * 60_000, 60_000),
    (30 * 60_000, 2 * 60_000),
    (60 * 60_000, 5 * 60_000),
];
pub const MONITOR_HISTORY_WINDOWS: [(i64, i64); 4] = [
    (5 * 60_000, 15_000),
    (15 * 60_000, 30_000),
    (30 * 60_000, 60_000),
    (60 * 60_000, 2 * 60_000),
];

/// One centralized callback for the screen's copy, signal, refresh, retry and background actions.
#[derive(Clone, Debug, PartialEq)]
pub enum DiagnosticsAction {
    RefreshProcesses,
    RefreshResources,
    RefreshMonitor,
    RetryMonitor,
    RetryCollector,
    Signal {
        pid: u64,
        start_time_ms: u64,
        signal: &'static str,
    },
    CopyDiagnostics(String),
    DropWarmData,
    RefreshWarmData,
    SetHistoryWindow(i64),
    SetMonitorWindow(i64),
    UpdateBackground(Vec<(String, Value)>),
    ResetBackground,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccessState {
    Disconnected,
    Checking,
    Denied(String),
    Ready,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Aggregate {
    pub current_cpu_percent: f64,
    pub cpu_time_ms: f64,
    pub current_rss_bytes: u64,
    pub peak_rss_bytes: u64,
    pub process_count: u64,
    pub process_starts: u64,
    pub process_exits: u64,
    pub io_read_bytes_per_second: f64,
    pub io_read_bytes: u64,
    pub io_write_bytes_per_second: f64,
    pub io_write_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PowerState {
    pub on_battery: String,
    pub low_power_mode: String,
    pub idle: String,
    pub idle_seconds: Option<f64>,
    pub locked: String,
    pub suspended: bool,
    pub thermal_state: String,
    pub speed_limit_percent: Option<f64>,
    pub memory_pressure: String,
    pub free_memory_bytes: u64,
    pub total_memory_bytes: u64,
    pub desktop_app_memory_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SourceHealth {
    pub status: String,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MonitorHealth {
    pub native: SourceHealth,
    pub desktop: SourceHealth,
    pub collection_duration_micros: f64,
    pub retained_process_count: u64,
    pub scanned_process_count: u64,
    pub inaccessible_process_count: u64,
    pub sidecar_version: Option<String>,
    pub sidecar_pid: Option<u64>,
    pub restart_count: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MonitorSnapshot {
    pub read_at: Option<String>,
    pub sample_interval_ms: f64,
    pub all_t3: Aggregate,
    pub backend: Aggregate,
    pub electron: Aggregate,
    pub monitor: Aggregate,
    pub power: PowerState,
    pub health: MonitorHealth,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorProcess {
    pub pid: u64,
    pub start_time_ms: u64,
    pub ppid: u64,
    pub depth: u64,
    pub category: String,
    pub name: String,
    pub command: String,
    pub cpu_percent: f64,
    pub cpu_time_ms: f64,
    pub rss_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub io_read_bytes_per_second: f64,
    pub io_write_bytes_per_second: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerProcess {
    pub pid: u64,
    pub ppid: u64,
    pub depth: u64,
    pub start_time_ms: u64,
    pub command: String,
    pub child_pids: Vec<u64>,
    pub cpu_percent: f64,
    pub rss_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProcessSnapshot {
    pub read_at: Option<String>,
    pub server_pid: u64,
    pub process_count: u64,
    pub total_cpu_percent: f64,
    pub total_rss_bytes: u64,
    pub error: Option<String>,
    pub processes: Vec<ServerProcess>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct HistoryBucket {
    pub started_at: String,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryProcess {
    pub process_key: String,
    pub pid: u64,
    pub depth: u64,
    pub is_server_root: bool,
    pub command: String,
    pub cpu_seconds_approx: f64,
    pub current_cpu_percent: f64,
    pub avg_cpu_percent: f64,
    pub max_cpu_percent: f64,
    pub max_rss_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct HistorySnapshot {
    pub read_at: Option<String>,
    pub window_ms: i64,
    pub sample_interval_ms: f64,
    pub total_cpu_seconds_approx: f64,
    pub retained_sample_count: u64,
    pub error: Option<String>,
    pub buckets: Vec<HistoryBucket>,
    pub top_processes: Vec<HistoryProcess>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct WarmGroup {
    pub kind: String,
    pub count: u64,
    pub oldest_idle_ms: f64,
    pub next_expiry_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct WarmData {
    pub atom_count: u64,
    pub warm_count: u64,
    pub groups: Vec<WarmGroup>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BackgroundActivity {
    pub profile: String,
    pub mixed: bool,
    pub git_fetch_seconds: u32,
    pub provider_health_seconds: u32,
    pub active_host_power_seconds: u32,
    pub idle_host_power_seconds: u32,
}

pub const DEFAULT_BACKGROUND_ACTIVITY: BackgroundActivity = BackgroundActivity {
    profile: String::new(),
    mixed: false,
    git_fetch_seconds: 300,
    provider_health_seconds: 60,
    active_host_power_seconds: 30,
    idle_host_power_seconds: 120,
};

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticsModel {
    pub access: AccessState,
    pub can_maintain: bool,
    pub monitor_loading: bool,
    pub monitor: Option<MonitorSnapshot>,
    pub monitor_error: Option<String>,
    pub monitor_window_ms: i64,
    pub monitor_processes: Vec<MonitorProcess>,
    pub monitor_retrying: bool,
    pub processes_loading: bool,
    pub processes: Option<ProcessSnapshot>,
    pub processes_error: Option<String>,
    pub history_loading: bool,
    pub history: Option<HistorySnapshot>,
    pub history_error: Option<String>,
    pub history_window_ms: i64,
    pub warm: WarmData,
    pub background: BackgroundActivity,
}

impl DiagnosticsModel {
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or_else(|_| json!({})),
        )
    }

    pub fn from_fixture(value: &Value) -> Self {
        let access = match value.get("access").and_then(Value::as_str) {
            Some("disconnected") => AccessState::Disconnected,
            Some("checking") => AccessState::Checking,
            Some("denied") => AccessState::Denied(
                value
                    .get("accessError")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            _ => AccessState::Ready,
        };
        let monitor_value = value.get("monitor").cloned().unwrap_or_else(|| json!({}));
        let monitor = monitor_value
            .get("snapshot")
            .filter(|snapshot| !snapshot.is_null())
            .map(parse_monitor_snapshot);
        let processes_value = value.get("processes").cloned().unwrap_or_else(|| json!({}));
        let processes = if value.get("processes").is_some_and(Value::is_object) {
            Some(parse_process_snapshot(&processes_value))
        } else {
            None
        };
        let history_value = value.get("history").cloned().unwrap_or_else(|| json!({}));
        let history = if value.get("history").is_some_and(Value::is_object) {
            Some(parse_history_snapshot(&history_value))
        } else {
            None
        };
        Self {
            access,
            can_maintain: value
                .get("canMaintain")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            monitor_loading: monitor_value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            monitor,
            monitor_error: text(&monitor_value, "error"),
            monitor_window_ms: monitor_value
                .get("windowMs")
                .and_then(Value::as_i64)
                .unwrap_or(15 * 60_000),
            monitor_processes: monitor_value
                .get("processes")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(parse_monitor_process).collect())
                .unwrap_or_default(),
            monitor_retrying: false,
            processes_loading: processes_value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            processes,
            processes_error: text(&processes_value, "error"),
            history_loading: history_value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            history,
            history_error: text(&history_value, "error"),
            history_window_ms: history_value
                .get("windowMs")
                .and_then(Value::as_i64)
                .unwrap_or(15 * 60_000),
            warm: parse_warm(value.get("warm").unwrap_or(&Value::Null)),
            background: parse_background(value.get("background").unwrap_or(&Value::Null)),
        }
    }

    pub fn empty() -> Self {
        let mut model = Self::from_fixture(&json!({}));
        model.access = AccessState::Ready;
        model.processes = Some(ProcessSnapshot::default());
        model.history = Some(HistorySnapshot::default());
        model
    }

    pub fn loading() -> Self {
        let mut model = Self::empty();
        model.monitor_loading = true;
        model.processes_loading = true;
        model.history_loading = true;
        model.processes = None;
        model.history = None;
        model
    }

    pub fn failed(message: &str) -> Self {
        let mut model = Self::empty();
        model.monitor_error = Some(message.to_owned());
        model.processes_error = Some(message.to_owned());
        model.history_error = Some(message.to_owned());
        model.processes = Some(ProcessSnapshot::default());
        model.history = Some(HistorySnapshot::default());
        model
    }

    pub fn can_read_diagnostics(&self) -> bool {
        self.access == AccessState::Ready
    }

    pub fn should_show_retry(&self) -> bool {
        should_show_resource_monitor_retry(
            self.monitor
                .as_ref()
                .map(|snapshot| snapshot.health.native.status.as_str()),
            self.monitor_error.as_deref(),
        )
    }

    pub fn signal_process(
        &mut self,
        pid: u64,
        start_time_ms: u64,
        signal: &'static str,
        on_action: &OnAction,
    ) {
        if !self.can_maintain {
            return;
        }
        on_action(DiagnosticsAction::Signal {
            pid,
            start_time_ms,
            signal,
        });
    }

    pub fn refresh(&mut self, what: DiagnosticsAction, on_action: &OnAction) {
        match what {
            DiagnosticsAction::RefreshProcesses => self.processes_loading = true,
            DiagnosticsAction::RefreshResources => self.history_loading = true,
            DiagnosticsAction::RefreshMonitor => self.monitor_loading = true,
            DiagnosticsAction::RetryMonitor | DiagnosticsAction::RetryCollector => {
                self.monitor_retrying = true
            }
            _ => {}
        }
        on_action(what);
    }

    pub fn copy_diagnostics(&self, on_action: &OnAction) {
        on_action(DiagnosticsAction::CopyDiagnostics(self.report()));
    }

    pub fn report(&self) -> String {
        let monitor = self.monitor.as_ref();
        let processes = self.processes.as_ref();
        serde_json::to_string_pretty(&json!({
            "environment": "recorded",
            "serverPid": processes.map(|snapshot| snapshot.server_pid),
            "processCount": processes.map(|snapshot| snapshot.process_count),
            "totalCpuPercent": processes.map(|snapshot| snapshot.total_cpu_percent),
            "totalRssBytes": processes.map(|snapshot| snapshot.total_rss_bytes),
            "sampleIntervalMs": monitor.map(|snapshot| snapshot.sample_interval_ms),
            "nativeStatus": monitor.map(|snapshot| snapshot.health.native.status.clone()),
            "retainedSamples": self.history.as_ref().map(|history| history.retained_sample_count),
            "warmCount": self.warm.warm_count,
            "atomCount": self.warm.atom_count,
            "backgroundProfile": self.background.profile,
        }))
        .unwrap_or_default()
    }

    pub fn set_background(&mut self, changes: &[(&str, Value)], on_action: &OnAction) {
        if !self.can_maintain {
            return;
        }
        let mut pairs = Vec::new();
        for (key, value) in changes {
            match *key {
                "backgroundActivityProfile" => {
                    if let Some(profile) = value.as_str() {
                        self.background.profile = profile.to_owned();
                        self.background.mixed = false;
                    }
                }
                "gitFetchIntervalSeconds" => {
                    if let Some(seconds) = value.as_u64() {
                        self.background.git_fetch_seconds = seconds as u32;
                    }
                }
                "providerHealthIntervalSeconds" => {
                    if let Some(seconds) = value.as_u64() {
                        self.background.provider_health_seconds = seconds as u32;
                    }
                }
                "activeHostPowerIntervalSeconds" => {
                    if let Some(seconds) = value.as_u64() {
                        self.background.active_host_power_seconds = seconds as u32;
                    }
                }
                "idleHostPowerIntervalSeconds" => {
                    if let Some(seconds) = value.as_u64() {
                        self.background.idle_host_power_seconds = seconds as u32;
                    }
                }
                _ => continue,
            }
            pairs.push(((*key).to_owned(), value.clone()));
        }
        if !pairs.is_empty() {
            on_action(DiagnosticsAction::UpdateBackground(pairs));
        }
    }

    pub fn reset_background(&mut self, on_action: &OnAction) {
        if !self.can_maintain {
            return;
        }
        self.background = DEFAULT_BACKGROUND_ACTIVITY;
        on_action(DiagnosticsAction::ResetBackground);
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn unsigned(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn parse_aggregate(value: &Value) -> Aggregate {
    Aggregate {
        current_cpu_percent: number(value, "currentCpuPercent"),
        cpu_time_ms: number(value, "cpuTimeMs"),
        current_rss_bytes: unsigned(value, "currentRssBytes"),
        peak_rss_bytes: unsigned(value, "peakRssBytes"),
        process_count: unsigned(value, "processCount"),
        process_starts: unsigned(value, "processStarts"),
        process_exits: unsigned(value, "processExits"),
        io_read_bytes_per_second: number(value, "ioReadBytesPerSecond"),
        io_read_bytes: unsigned(value, "ioReadBytes"),
        io_write_bytes_per_second: number(value, "ioWriteBytesPerSecond"),
        io_write_bytes: unsigned(value, "ioWriteBytes"),
    }
}

fn parse_source_health(value: &Value) -> SourceHealth {
    SourceHealth {
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unavailable")
            .to_owned(),
        message: text(value, "message"),
    }
}

fn parse_monitor_snapshot(value: &Value) -> MonitorSnapshot {
    let groups = value.get("groups").cloned().unwrap_or_else(|| json!({}));
    let power = value.get("power").cloned().unwrap_or_else(|| json!({}));
    let health = value.get("health").cloned().unwrap_or_else(|| json!({}));
    MonitorSnapshot {
        read_at: text(value, "readAt"),
        sample_interval_ms: number(value, "sampleIntervalMs"),
        all_t3: parse_aggregate(groups.get("allT3").unwrap_or(&Value::Null)),
        backend: parse_aggregate(groups.get("backend").unwrap_or(&Value::Null)),
        electron: parse_aggregate(groups.get("electron").unwrap_or(&Value::Null)),
        monitor: parse_aggregate(groups.get("monitor").unwrap_or(&Value::Null)),
        power: PowerState {
            on_battery: power
                .get("onBattery")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            low_power_mode: power
                .get("lowPowerMode")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            idle: power
                .get("idle")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            idle_seconds: power.get("idleSeconds").and_then(Value::as_f64),
            locked: power
                .get("locked")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            suspended: power
                .get("suspended")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            thermal_state: power
                .get("thermalState")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            speed_limit_percent: power.get("speedLimitPercent").and_then(Value::as_f64),
            memory_pressure: power
                .get("memoryPressure")
                .and_then(Value::as_str)
                .unwrap_or("normal")
                .to_owned(),
            free_memory_bytes: unsigned(&power, "freeMemoryBytes"),
            total_memory_bytes: unsigned(&power, "totalMemoryBytes"),
            desktop_app_memory_bytes: unsigned(&power, "desktopAppMemoryBytes"),
        },
        health: MonitorHealth {
            native: parse_source_health(health.get("native").unwrap_or(&Value::Null)),
            desktop: parse_source_health(health.get("desktop").unwrap_or(&Value::Null)),
            collection_duration_micros: number(&health, "collectionDurationMicros"),
            retained_process_count: unsigned(&health, "retainedProcessCount"),
            scanned_process_count: unsigned(&health, "scannedProcessCount"),
            inaccessible_process_count: unsigned(&health, "inaccessibleProcessCount"),
            sidecar_version: text(&health, "sidecarVersion"),
            sidecar_pid: health.get("sidecarPid").and_then(Value::as_u64),
            restart_count: unsigned(&health, "restartCount"),
        },
    }
}

fn parse_monitor_process(value: &Value) -> MonitorProcess {
    let identity = value.get("identity").cloned().unwrap_or_else(|| json!({}));
    MonitorProcess {
        pid: unsigned(&identity, "pid"),
        start_time_ms: unsigned(&identity, "startTimeMs"),
        ppid: unsigned(value, "ppid"),
        depth: unsigned(value, "depth"),
        category: text(value, "category").unwrap_or_else(|| "unknown-t3".to_owned()),
        name: text(value, "name").unwrap_or_default(),
        command: text(value, "command").unwrap_or_default(),
        cpu_percent: number(value, "cpuPercent"),
        cpu_time_ms: number(value, "cpuTimeMs"),
        rss_bytes: unsigned(value, "rssBytes"),
        io_read_bytes: unsigned(value, "ioReadBytes"),
        io_write_bytes: unsigned(value, "ioWriteBytes"),
        io_read_bytes_per_second: number(value, "ioReadBytesPerSecond"),
        io_write_bytes_per_second: number(value, "ioWriteBytesPerSecond"),
    }
}

fn parse_process_snapshot(value: &Value) -> ProcessSnapshot {
    ProcessSnapshot {
        read_at: text(value, "readAt"),
        server_pid: unsigned(value, "serverPid"),
        process_count: unsigned(value, "processCount"),
        total_cpu_percent: number(value, "totalCpuPercent"),
        total_rss_bytes: unsigned(value, "totalRssBytes"),
        error: text(value, "error"),
        processes: value
            .get("processes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|entry| ServerProcess {
                        pid: unsigned(entry, "pid"),
                        ppid: unsigned(entry, "ppid"),
                        depth: unsigned(entry, "depth"),
                        start_time_ms: unsigned(entry, "startTimeMs"),
                        command: text(entry, "command").unwrap_or_default(),
                        child_pids: entry
                            .get("childPids")
                            .and_then(Value::as_array)
                            .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
                            .unwrap_or_default(),
                        cpu_percent: number(entry, "cpuPercent"),
                        rss_bytes: unsigned(entry, "rssBytes"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_history_snapshot(value: &Value) -> HistorySnapshot {
    HistorySnapshot {
        read_at: text(value, "readAt"),
        window_ms: value
            .get("windowMs")
            .and_then(Value::as_i64)
            .unwrap_or(15 * 60_000),
        sample_interval_ms: number(value, "sampleIntervalMs"),
        total_cpu_seconds_approx: number(value, "totalCpuSecondsApprox"),
        retained_sample_count: unsigned(value, "retainedSampleCount"),
        error: text(value, "error"),
        buckets: value
            .get("buckets")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|bucket| HistoryBucket {
                        started_at: text(bucket, "startedAt").unwrap_or_default(),
                        avg_cpu_percent: number(bucket, "avgCpuPercent"),
                        max_cpu_percent: number(bucket, "maxCpuPercent"),
                        io_read_bytes: unsigned(bucket, "ioReadBytes"),
                        io_write_bytes: unsigned(bucket, "ioWriteBytes"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        top_processes: value
            .get("topProcesses")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|process| HistoryProcess {
                        process_key: text(process, "processKey").unwrap_or_default(),
                        pid: unsigned(process, "pid"),
                        depth: unsigned(process, "depth"),
                        is_server_root: process
                            .get("isServerRoot")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        command: text(process, "command").unwrap_or_default(),
                        cpu_seconds_approx: number(process, "cpuSecondsApprox"),
                        current_cpu_percent: number(process, "currentCpuPercent"),
                        avg_cpu_percent: number(process, "avgCpuPercent"),
                        max_cpu_percent: number(process, "maxCpuPercent"),
                        max_rss_bytes: unsigned(process, "maxRssBytes"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_warm(value: &Value) -> WarmData {
    WarmData {
        atom_count: unsigned(value, "atomCount"),
        warm_count: unsigned(value, "warmCount"),
        groups: value
            .get("groups")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|group| WarmGroup {
                        kind: text(group, "kind").unwrap_or_default(),
                        count: unsigned(group, "count"),
                        oldest_idle_ms: number(group, "oldestIdleMs"),
                        next_expiry_ms: number(group, "nextExpiryMs"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_background(value: &Value) -> BackgroundActivity {
    BackgroundActivity {
        profile: text(value, "profile").unwrap_or_else(|| "balanced".to_owned()),
        mixed: value.get("mixed").and_then(Value::as_bool).unwrap_or(false),
        git_fetch_seconds: unsigned(value, "gitFetchSeconds").max(1) as u32,
        provider_health_seconds: unsigned(value, "providerHealthSeconds").max(1) as u32,
        active_host_power_seconds: unsigned(value, "activeHostPowerSeconds").max(1) as u32,
        idle_host_power_seconds: unsigned(value, "idleHostPowerSeconds").max(1) as u32,
    }
}

/// `formatProcessName` from DiagnosticsSettings.tsx.
pub fn format_process_name(command: &str) -> String {
    let first_token = command.split_whitespace().next().unwrap_or("");
    if first_token.is_empty() {
        return command.to_owned();
    }
    let normalized = first_token.trim_matches(|ch| ch == '\'' || ch == '"');
    normalized
        .rsplit(['\\', '/'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(normalized)
        .to_owned()
}

/// `formatProcessType` from DiagnosticsSettings.tsx.
pub fn format_process_type(process: &ServerProcess) -> &'static str {
    if process.depth > 0 {
        return copy::SUBPROCESS;
    }
    let lower = process.command.to_ascii_lowercase();
    if ["codex", "claude", "opencode", "cursor"]
        .iter()
        .any(|name| {
            lower
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .any(|word| word == *name)
        })
    {
        copy::AGENT
    } else {
        copy::PROCESS
    }
}

/// `visibleProcessTree` from DiagnosticsSettings.tsx: collapsing a pid hides its descendants
/// until a row at the same or a shallower depth appears.
pub fn visible_server_processes(
    processes: &[ServerProcess],
    collapsed: &HashSet<u64>,
) -> Vec<ServerProcess> {
    let mut visible = Vec::new();
    let mut hidden_child_depth: Option<u64> = None;
    for process in processes {
        if let Some(depth) = hidden_child_depth {
            if process.depth > depth {
                continue;
            }
            hidden_child_depth = None;
        }
        visible.push(process.clone());
        if collapsed.contains(&process.pid) {
            hidden_child_depth = Some(process.depth);
        }
    }
    visible
}

/// `processIdentityKey` from ResourceMonitorDiagnostics.logic.ts.
pub fn process_identity_key(process: &MonitorProcess) -> String {
    format!("{}:{}", process.pid, process.start_time_ms)
}

/// `visibleResourceMonitorProcesses` from ResourceMonitorDiagnostics.logic.ts.
pub fn visible_monitor_processes(
    processes: &[MonitorProcess],
    collapsed: &HashSet<String>,
) -> Vec<MonitorProcess> {
    let mut children_by_parent: std::collections::HashMap<u64, Vec<&MonitorProcess>> =
        std::collections::HashMap::new();
    for process in processes {
        children_by_parent
            .entry(process.ppid)
            .or_default()
            .push(process);
    }
    let mut hidden: HashSet<String> = HashSet::new();
    fn hide_descendants(
        pid: u64,
        children_by_parent: &std::collections::HashMap<u64, Vec<&MonitorProcess>>,
        hidden: &mut HashSet<String>,
    ) {
        if let Some(children) = children_by_parent.get(&pid) {
            for child in children {
                if child.depth == 0 {
                    continue;
                }
                let key = process_identity_key(child);
                if !hidden.insert(key) {
                    continue;
                }
                hide_descendants(child.pid, children_by_parent, hidden);
            }
        }
    }
    for process in processes {
        if collapsed.contains(&process_identity_key(process)) {
            hide_descendants(process.pid, &children_by_parent, &mut hidden);
        }
    }
    processes
        .iter()
        .filter(|process| !hidden.contains(&process_identity_key(process)))
        .cloned()
        .collect()
}

/// `shouldShowResourceMonitorRetry` from ResourceMonitorDiagnostics.logic.ts.
pub fn should_show_resource_monitor_retry(
    native_status: Option<&str>,
    error: Option<&str>,
) -> bool {
    (native_status.is_none() && error.is_some())
        || matches!(native_status, Some("degraded" | "unavailable" | "stopped"))
}

pub fn format_diagnostics_duration(value: f64) -> String {
    let milliseconds = value.round();
    if milliseconds < 1_000.0 {
        return format!("{} ms", milliseconds as i64);
    }
    let seconds = value / 1_000.0;
    let formatted = if value >= 10_000.0 {
        format!("{seconds:.1}")
    } else {
        format!("{seconds:.2}")
    };
    format!("{} s", strip_trailing_zeros(&formatted))
}

fn strip_trailing_zeros(value: &str) -> String {
    if !value.contains('.') {
        return value.to_owned();
    }
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub fn format_cpu_time(seconds: f64) -> String {
    let format_short = |value: f64| {
        let text = if value >= 10.0 {
            format!("{value:.1}")
        } else {
            format!("{value:.2}")
        };
        strip_trailing_zeros(&text)
    };
    let short_seconds = format_short(seconds);
    if short_seconds.parse::<f64>().unwrap_or(0.0) < 60.0 {
        return format!("{short_seconds}s");
    }
    let short_minutes = format_short(seconds / 60.0);
    if short_minutes.parse::<f64>().unwrap_or(0.0) < 60.0 {
        return format!("{short_minutes}m");
    }
    format!(
        "{}h",
        strip_trailing_zeros(&format!("{:.2}", seconds / 3_600.0))
    )
}

pub fn format_sampling_status(interval_ms: f64) -> String {
    if interval_ms <= 0.0 {
        return "Sampling on demand".to_owned();
    }
    if interval_ms < 1_000.0 {
        return format!("Sampling every {} ms", interval_ms.round() as i64);
    }
    let seconds = interval_ms / 1_000.0;
    if (seconds - 1.0).abs() < f64::EPSILON {
        "Sampling every 1 second".to_owned()
    } else {
        format!(
            "Sampling every {} seconds",
            strip_trailing_zeros(&format!("{seconds:.1}"))
        )
    }
}

pub fn format_duration_micros(value: f64) -> String {
    if value < 1_000.0 {
        return format!("{} µs", value.round() as i64);
    }
    if value < 1_000_000.0 {
        return format!(
            "{} ms",
            strip_trailing_zeros(&format!("{:.2}", value / 1_000.0))
        );
    }
    format!(
        "{} s",
        strip_trailing_zeros(&format!("{:.2}", value / 1_000_000.0))
    )
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_rate(bytes_per_second: f64) -> String {
    format!("{}/s", format_bytes(bytes_per_second.max(0.0) as u64))
}

pub fn category_label(category: &str) -> &'static str {
    match category {
        "server" => copy::SERVER_LABEL,
        "server-child" => copy::BACKEND_CHILD,
        "provider-root" => copy::PROVIDER,
        "terminal-root" => copy::TERMINAL,
        "electron-main" => copy::ELECTRON_MAIN_LABEL,
        "electron-renderer" => copy::RENDERER,
        "electron-gpu" => copy::GPU,
        "electron-utility" => copy::ELECTRON_UTILITY,
        "resource-monitor" => copy::MONITOR,
        _ => copy::T3_PROCESS,
    }
}

pub fn monitor_process_name(process: &MonitorProcess) -> String {
    if process.name == "app-window" {
        return copy::APP_WINDOW.to_owned();
    }
    if process.name == "preview-tab" {
        return copy::BROWSER_TAB.to_owned();
    }
    if !process.name.trim().is_empty() {
        return process.name.clone();
    }
    format_process_name(&process.command)
}

pub fn ioSemantics_label(semantics: &str) -> &'static str {
    match semantics {
        "storage" => copy::STORAGE_BYTES,
        "logical" => copy::LOGICAL_BYTES,
        "all-io" => copy::ALL_IO_BYTES,
        _ => copy::UNAVAILABLE,
    }
}

pub fn background_profile_label(profile: &str) -> &'static str {
    match profile {
        "performance" => copy::PERFORMANCE,
        "battery-saver" => copy::BATTERY_SAVER,
        _ => copy::BALANCED,
    }
}

fn background_description(background: &BackgroundActivity) -> String {
    match background.profile.as_str() {
        "advanced" => format!(
            "Uses custom intervals. Shared policy: {}.",
            background_profile_label(&background.profile)
        ),
        "performance" => copy::PERFORMANCE_DESCRIPTION.to_owned(),
        "battery-saver" => copy::BATTERY_SAVER_DESCRIPTION.to_owned(),
        _ => copy::BALANCED_DESCRIPTION.to_owned(),
    }
}

pub struct DiagnosticsScreen {
    theme: Theme,
    model: DiagnosticsModel,
    on_action: OnAction,
    collapsed_processes: HashSet<u64>,
    collapsed_monitor: HashSet<String>,
    background_dialog_open: bool,
}

impl DiagnosticsScreen {
    pub fn new(theme: Theme, model: DiagnosticsModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            collapsed_processes: HashSet::new(),
            collapsed_monitor: HashSet::new(),
            background_dialog_open: false,
        }
    }

    pub fn model(&self) -> &DiagnosticsModel {
        &self.model
    }

    fn act(&mut self, action: DiagnosticsAction, cx: &mut Context<Self>) {
        match action {
            DiagnosticsAction::RefreshProcesses
            | DiagnosticsAction::RefreshResources
            | DiagnosticsAction::RefreshMonitor
            | DiagnosticsAction::RetryMonitor
            | DiagnosticsAction::RetryCollector => {
                let action = action.clone();
                let mut model = self.model.clone();
                model.refresh(action.clone(), &self.on_action);
                self.replace_model(model, cx);
                match action {
                    DiagnosticsAction::RefreshProcesses => self.model.processes_loading = true,
                    DiagnosticsAction::RefreshResources => self.model.history_loading = true,
                    DiagnosticsAction::RefreshMonitor => self.model.monitor_loading = true,
                    DiagnosticsAction::RetryMonitor | DiagnosticsAction::RetryCollector => {
                        self.model.monitor_retrying = true
                    }
                    _ => {}
                }
            }
            other => {
                (self.on_action)(other);
            }
        }
    }

    fn replace_model(&mut self, model: DiagnosticsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    fn emit(&self, action: DiagnosticsAction) {
        (self.on_action)(action);
    }

    fn signal(&self, pid: u64, start_time_ms: u64, signal: &'static str) {
        self.emit(DiagnosticsAction::Signal {
            pid,
            start_time_ms,
            signal,
        });
    }

    fn toggle_process(&mut self, pid: u64, cx: &mut Context<Self>) {
        if self.collapsed_processes.contains(&pid) {
            self.collapsed_processes.remove(&pid);
        } else {
            self.collapsed_processes.insert(pid);
        }
        cx.notify();
    }

    fn toggle_monitor_process(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.collapsed_monitor.remove(&key) {
            self.collapsed_monitor.insert(key);
        }
        cx.notify();
    }

    fn set_background(&mut self, changes: &[(&str, Value)], cx: &mut Context<Self>) {
        let mut model = self.model.clone();
        model.set_background(changes, &self.on_action);
        self.replace_model(model, cx);
    }

    fn reset_background(&mut self, cx: &mut Context<Self>) {
        let mut model = self.model.clone();
        model.reset_background(&self.on_action);
        self.replace_model(model, cx);
    }

    fn copy_report(&self) {
        self.emit(DiagnosticsAction::CopyDiagnostics(self.model.report()));
    }
}

impl Render for DiagnosticsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let body_size = theme.typography.interface_size;
        if !self.model.can_read_diagnostics() {
            let message = match &self.model.access {
                AccessState::Disconnected => copy::CONNECT_ENVIRONMENT.to_owned(),
                AccessState::Checking => copy::CHECKING_ACCESS.to_owned(),
                AccessState::Denied(error) => error.clone(),
                AccessState::Ready => String::new(),
            };
            return div()
                .id("settings-diagnostics")
                .size_full()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .text_size(body_size)
                .p_8()
                .child(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(message),
                );
        }
        let mut sections: Vec<AnyElement> = Vec::new();
        sections.push(self.resource_monitor_section(&theme, cx));
        sections.push(self.live_processes_section(&theme, cx));
        sections.push(self.resource_history_section(&theme, cx));
        sections.push(self.warm_data_section(&theme, cx));
        sections.push(self.background_activity_section(&theme, cx));
        div()
            .id("settings-diagnostics")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_size(px(20.0)).child(copy::DIAGNOSTICS))
                            .child(self.button(
                                &theme,
                                "copy-diagnostics",
                                "Copy diagnostics",
                                copy::DIAGNOSTICS,
                                cx,
                                |this, cx| this.copy_report_action(cx),
                            )),
                    )
                    .children(sections),
            )
    }
}

impl DiagnosticsScreen {
    fn copy_report_action(&self, cx: &mut Context<Self>) {
        self.copy_report();
        cx.notify();
    }

    fn button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        const_label: &'static str,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let _ = const_label;
        div()
            .id(SharedString::from(id))
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.secondary)
            .text_color(theme.colors.secondary_foreground)
            .text_size(theme.typography.text_2xs)
            .cursor_pointer()
            .child(label)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                }),
            )
            .into_any_element()
    }

    fn section(
        &self,
        theme: &Theme,
        title: &'static str,
        header_action: Option<AnyElement>,
        rows: Vec<AnyElement>,
    ) -> AnyElement {
        let mut header = div().flex().justify_between().items_center().gap_3().child(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(title),
        );
        if let Some(action) = header_action {
            header = header.child(action);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(header)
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

    fn label_value(&self, theme: &Theme, label: &'static str, value: String) -> AnyElement {
        div()
            .flex()
            .justify_between()
            .items_center()
            .gap_3()
            .py_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(div().child(label))
            .child(div().text_color(theme.colors.muted_foreground).child(value))
            .into_any_element()
    }

    fn stat(&self, theme: &Theme, label: &str, value: String) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .min_w(px(140.0))
            .child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(label.to_owned()),
            )
            .child(div().child(value))
            .into_any_element()
    }

    fn error_row(&self, theme: &Theme, message: &str) -> AnyElement {
        div()
            .px_3()
            .py_2()
            .text_color(theme.colors.destructive)
            .text_size(theme.typography.text_2xs)
            .child(message.to_owned())
            .into_any_element()
    }

    fn resource_monitor_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let snapshot = self.model.monitor.as_ref();
        rows.push(
            div()
                .py_2()
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::T3_FOOTPRINT),
                )
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::T3_FOOTPRINT_DESCRIPTION),
                )
                .into_any_element(),
        );
        let all = snapshot.map(|snapshot| &snapshot.all_t3);
        let stat = |label: &str, value: String| self.stat(theme, label, value);
        let stats = div()
            .flex()
            .flex_wrap()
            .border_t_1()
            .border_color(theme.colors.border)
            .child(stat(
                copy::CURRENT_CPU,
                all.map_or_else(
                    || "...".to_owned(),
                    |all| format!("{:.1}%", all.current_cpu_percent),
                ),
            ))
            .child(stat(
                copy::RESIDENT_MEMORY,
                all.map_or_else(
                    || "...".to_owned(),
                    |all| format_bytes(all.current_rss_bytes),
                ),
            ))
            .child(stat(
                copy::PROCESS_COUNT,
                all.map_or_else(|| "...".to_owned(), |all| all.process_count.to_string()),
            ))
            .child(stat(
                copy::READ_THROUGHPUT,
                all.map_or_else(
                    || "...".to_owned(),
                    |all| format_rate(all.io_read_bytes_per_second),
                ),
            ))
            .child(stat(
                copy::WRITE_THROUGHPUT,
                all.map_or_else(
                    || "...".to_owned(),
                    |all| format_rate(all.io_write_bytes_per_second),
                ),
            ))
            .child(stat(
                copy::CPU_SPEED_LIMIT,
                snapshot.map_or_else(
                    || "...".to_owned(),
                    |snapshot| {
                        snapshot.power.speed_limit_percent.map_or_else(
                            || copy::UNKNOWN.to_owned(),
                            |limit| format!("{limit:.0}%"),
                        )
                    },
                ),
            ))
            .into_any_element();
        rows.push(stats);
        if let Some(error) = &self.model.monitor_error {
            rows.push(self.error_row(theme, error));
        }
        if let Some(snapshot) = snapshot {
            for (label, aggregate) in [
                (copy::BACKEND_AGENTS, &snapshot.backend),
                (copy::DESKTOP, &snapshot.electron),
                (copy::MONITOR_OVERHEAD, &snapshot.monitor),
            ] {
                rows.push(
                    div()
                        .flex()
                        .flex_wrap()
                        .border_t_1()
                        .border_color(theme.colors.border)
                        .child(
                            div().px_3().py_2().child(
                                div().text_color(theme.colors.muted_foreground).child(label),
                            ),
                        )
                        .child(self.stat(
                            theme,
                            copy::CPU,
                            format!("{:.1}%", aggregate.current_cpu_percent),
                        ))
                        .child(self.stat(
                            theme,
                            copy::MEMORY,
                            format_bytes(aggregate.current_rss_bytes),
                        ))
                        .child(self.stat(
                            theme,
                            copy::READ,
                            format_rate(aggregate.io_read_bytes_per_second),
                        ))
                        .child(self.stat(
                            theme,
                            copy::WRITE,
                            format_rate(aggregate.io_write_bytes_per_second),
                        ))
                        .into_any_element(),
                );
            }
        }
        rows.push(self.host_collection_rows(theme));
        let mut header = div().flex().items_center().gap_2().child(self.button(
            theme,
            "refresh-monitor",
            copy::REFRESH_RESOURCE_MONITORING,
            copy::REFRESH_RESOURCE_MONITORING,
            cx,
            |this, cx| this.act(DiagnosticsAction::RefreshMonitor, cx),
        ));
        if self.model.should_show_retry() {
            header = header.child(self.button(
                theme,
                "retry-monitor",
                copy::RETRY_MONITOR,
                copy::RETRY_MONITOR,
                cx,
                |this, cx| this.act(DiagnosticsAction::RetryMonitor, cx),
            ));
        }
        self.section(
            theme,
            copy::RESOURCE_MONITOR,
            Some(header.into_any_element()),
            rows,
        )
    }

    fn host_collection_rows(&self, theme: &Theme) -> AnyElement {
        let snapshot = self.model.monitor.as_ref();
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            div()
                .pt_2()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::HOST_COLLECTION)
                .into_any_element(),
        );
        if let Some(snapshot) = snapshot {
            let power = &snapshot.power;
            rows.push(self.label_value(
                theme,
                copy::POWER_SOURCE,
                boolean_state_label(&power.on_battery, copy::BATTERY, copy::EXTERNAL_POWER),
            ));
            rows.push(self.label_value(
                theme,
                copy::LOW_POWER_MODE,
                boolean_state_label(&power.low_power_mode, copy::ENABLED, copy::DISABLED),
            ));
            let mut idle = boolean_state_label(&power.idle, copy::IDLE, copy::ACTIVE);
            if let Some(seconds) = power.idle_seconds {
                idle = format!("{idle} · {}s", seconds.round() as i64);
            }
            rows.push(self.label_value(theme, copy::IDLE, idle));
            let session = if power.suspended {
                copy::SUSPENDED.to_owned()
            } else {
                boolean_state_label(&power.locked, copy::LOCKED, copy::UNLOCKED)
            };
            rows.push(self.label_value(theme, copy::SESSION, session));
            rows.push(self.label_value(theme, copy::THERMAL, power.thermal_state.clone()));
            rows.push(self.label_value(
                theme,
                copy::MEMORY_PRESSURE,
                match power.memory_pressure.as_str() {
                    "critical" => copy::CRITICAL.to_owned(),
                    "elevated" => copy::ELEVATED.to_owned(),
                    _ => copy::NORMAL.to_owned(),
                },
            ));
            rows.push(self.label_value(
                theme,
                copy::FREE_MEMORY,
                format!(
                    "{} of {}",
                    format_bytes(power.free_memory_bytes),
                    format_bytes(power.total_memory_bytes)
                ),
            ));
            rows.push(self.label_value(
                theme,
                copy::DESKTOP_APP_MEMORY,
                format_bytes(power.desktop_app_memory_bytes),
            ));
            rows.push(self.label_value(
                theme,
                copy::NATIVE_MONITOR,
                snapshot.health.native.status.clone(),
            ));
            rows.push(self.label_value(
                theme,
                copy::ELECTRON_MAIN,
                snapshot.health.desktop.status.clone(),
            ));
            rows.push(self.label_value(
                theme,
                copy::COLLECTION_TIME,
                format_duration_micros(snapshot.health.collection_duration_micros),
            ));
            rows.push(self.label_value(
                theme,
                copy::PROCESS_SCAN,
                format!(
                    "{}/{} retained",
                    snapshot.health.retained_process_count, snapshot.health.scanned_process_count
                ),
            ));
            rows.push(self.label_value(
                theme,
                copy::INACCESSIBLE,
                snapshot.health.inaccessible_process_count.to_string(),
            ));
            let sidecar = match &snapshot.health.sidecar_version {
                Some(version) => match snapshot.health.sidecar_pid {
                    Some(pid) => format!("{version} · PID {pid}"),
                    None => version.clone(),
                },
                None => copy::UNAVAILABLE.to_owned(),
            };
            rows.push(self.label_value(theme, copy::SIDECAR, sidecar));
            rows.push(self.label_value(
                theme,
                copy::RESTARTS,
                snapshot.health.restart_count.to_string(),
            ));
        } else {
            rows.push(
                div()
                    .py_2()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::HOST_SIGNALS_MISSING)
                    .child(copy::HOST_SIGNALS_DESCRIPTION)
                    .into_any_element(),
            );
        }
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn live_processes_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let data = self.model.processes.as_ref();
        rows.push(
            div()
                .flex()
                .flex_wrap()
                .child(self.stat(
                    theme,
                    copy::CHILD_PROCESSES,
                    data.map_or_else(|| "...".to_owned(), |data| data.process_count.to_string()),
                ))
                .child(self.stat(
                    theme,
                    copy::CPU,
                    data.map_or_else(
                        || "...".to_owned(),
                        |data| format!("{:.1}%", data.total_cpu_percent),
                    ),
                ))
                .child(self.stat(
                    theme,
                    copy::MEMORY,
                    data.map_or_else(
                        || "...".to_owned(),
                        |data| format_bytes(data.total_rss_bytes),
                    ),
                ))
                .child(self.stat(
                    theme,
                    copy::SERVER_PID,
                    data.map_or_else(|| "...".to_owned(), |data| data.server_pid.to_string()),
                ))
                .into_any_element(),
        );
        if let Some(error) = self
            .model
            .processes_error
            .as_ref()
            .or_else(|| data.and_then(|data| data.error.as_ref()))
        {
            rows.push(self.error_row(theme, error));
        }
        let processes = data.map(|data| data.processes.as_slice()).unwrap_or(&[]);
        let visible = visible_server_processes(processes, &self.collapsed_processes);
        rows.push(
            div()
                .flex()
                .gap_2()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.border)
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::NAME)
                .child(copy::CPU)
                .child(copy::MEMORY)
                .child(copy::COMMAND)
                .child(copy::PID)
                .child(copy::TYPE)
                .child(copy::KILL)
                .into_any_element(),
        );
        if visible.is_empty() {
            let label = if self.model.processes_loading {
                copy::LOADING_LIVE_PROCESSES
            } else {
                copy::NO_LIVE_PROCESSES
            };
            rows.push(
                div()
                    .py_3()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(label)
                    .into_any_element(),
            );
        }
        for process in visible {
            let label = if self.collapsed_processes.contains(&process.pid) {
                format!("Expand {}", format_process_name(&process.command))
            } else {
                format!("Collapse {}", format_process_name(&process.command))
            };
            let toggle_pid = process.pid;
            let signal_pid = process.pid;
            let signal_start = process.start_time_ms;
            let mut row = div()
                .flex()
                .items_center()
                .gap_2()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .id(SharedString::from(format!("toggle-process-{toggle_pid}")))
                        .cursor_pointer()
                        .child(label)
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                                this.toggle_process(toggle_pid, cx);
                            }),
                        ),
                )
                .child(format_process_name(&process.command))
                .child(format!("{:.1}%", process.cpu_percent))
                .child(format_bytes(process.rss_bytes))
                .child(process.command.clone())
                .child(process.pid.to_string())
                .child(format_process_type(&process));
            if self.model.can_maintain {
                row = row
                    .child(
                        div()
                            .id(SharedString::from(format!("sigint-{signal_pid}")))
                            .cursor_pointer()
                            .px_1()
                            .child("INT")
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _: &mut Window, cx| {
                                    this.signal(signal_pid, signal_start, "SIGINT");
                                    cx.notify();
                                },
                            )),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("sigkill-{signal_pid}")))
                            .cursor_pointer()
                            .px_1()
                            .child("KILL")
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _: &mut Window, cx| {
                                    this.signal(signal_pid, signal_start, "SIGKILL");
                                    cx.notify();
                                },
                            )),
                    );
            }
            rows.push(row.into_any_element());
        }
        let header = self.button(
            theme,
            "refresh-processes",
            copy::REFRESH_PROCESS_DIAGNOSTICS,
            copy::REFRESH_PROCESS_DIAGNOSTICS,
            cx,
            |this, cx| this.act(DiagnosticsAction::RefreshProcesses, cx),
        );
        self.section(theme, copy::LIVE_PROCESSES, Some(header), rows)
    }

    fn resource_history_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let history = self.model.history.as_ref();
        rows.push(div().flex().flex_wrap().gap_1().py_2().into_any_element());
        let mut stats = div().flex().flex_wrap();
        stats = stats
            .child(self.stat(
                theme,
                copy::CPU_TIME,
                history.map_or_else(
                    || "...".to_owned(),
                    |history| format_cpu_time(history.total_cpu_seconds_approx),
                ),
            ))
            .child(self.stat(
                theme,
                copy::SAMPLES,
                history.map_or_else(
                    || "...".to_owned(),
                    |history| history.retained_sample_count.to_string(),
                ),
            ))
            .child(self.stat(
                theme,
                copy::INTERVAL,
                history.map_or_else(
                    || "...".to_owned(),
                    |history| {
                        if history.sample_interval_ms == 0.0 {
                            copy::ON_DEMAND.to_owned()
                        } else {
                            format_diagnostics_duration(history.sample_interval_ms)
                        }
                    },
                ),
            ))
            .child(self.stat(
                theme,
                copy::PROCESSES,
                history.map_or_else(
                    || "...".to_owned(),
                    |history| history.top_processes.len().to_string(),
                ),
            ));
        rows.push(stats.into_any_element());
        if let Some(error) = self
            .model
            .history_error
            .as_ref()
            .or_else(|| history.and_then(|history| history.error.as_ref()))
        {
            rows.push(self.error_row(theme, error));
        }
        let buckets = history
            .map(|history| history.buckets.as_slice())
            .unwrap_or(&[]);
        let max_cpu = buckets
            .iter()
            .map(|bucket| bucket.max_cpu_percent)
            .fold(1.0_f64, f64::max);
        let chart = div()
            .flex()
            .items_end()
            .gap_1()
            .py_2()
            .children(buckets.iter().map(|bucket| {
                let height = ((bucket.max_cpu_percent / max_cpu) * 100.0).max(2.0);
                div()
                    .w(px(8.0))
                    .h(px((height * 0.64) as f32))
                    .bg(theme.colors.foreground)
                    .rounded(theme.sizes.radius_sm)
                    .into_any_element()
            }));
        rows.push(chart.into_any_element());
        rows.push(
            div()
                .flex()
                .gap_2()
                .py_2()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::CPU_AVERAGE)
                .child(copy::IO_READS)
                .child(copy::IO_WRITES)
                .child(copy::COLUMN_PROCESS)
                .child(copy::CPU_TIME)
                .child(copy::CURRENT)
                .child(copy::AVERAGE)
                .child(copy::PEAK)
                .child(copy::MAX_MEM)
                .child(copy::COMMAND)
                .child(copy::PID)
                .into_any_element(),
        );
        let processes = history
            .map(|history| history.top_processes.as_slice())
            .unwrap_or(&[]);
        if processes.is_empty() {
            let label = if self.model.history_loading {
                copy::COLLECTING_SAMPLES
            } else {
                copy::NO_RESOURCE_SAMPLES
            };
            rows.push(
                div()
                    .py_3()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(label)
                    .into_any_element(),
            );
        }
        for process in processes {
            let name = format_process_name(&process.command);
            let label = if process.is_server_root {
                format!("Root process {name}")
            } else {
                format!("Child process {name}")
            };
            rows.push(
                div()
                    .flex()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(label)
                    .child(format_cpu_time(process.cpu_seconds_approx))
                    .child(format!("{:.1}%", process.current_cpu_percent))
                    .child(format!("{:.1}%", process.avg_cpu_percent))
                    .child(format!("{:.1}%", process.max_cpu_percent))
                    .child(format_bytes(process.max_rss_bytes))
                    .child(process.command.clone())
                    .child(process.pid.to_string())
                    .into_any_element(),
            );
        }
        let mut header = div().flex().items_center().gap_1().child(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::PROCESS_HISTORY_PERIOD),
        );
        for (window_ms, _) in RESOURCE_HISTORY_WINDOWS {
            header = header.child(self.button(
                theme,
                match window_ms {
                    300_000 => "history-5m",
                    900_000 => "history-15m",
                    1_800_000 => "history-30m",
                    _ => "history-1h",
                },
                window_label(window_ms),
                copy::PROCESS_HISTORY_PERIOD,
                cx,
                move |this, cx| {
                    this.model.history_window_ms = window_ms;
                    this.act(DiagnosticsAction::SetHistoryWindow(window_ms), cx);
                },
            ));
        }
        header = header.child(self.button(
            theme,
            "refresh-resources",
            copy::REFRESH_RESOURCE_HISTORY,
            copy::REFRESH_RESOURCE_HISTORY,
            cx,
            |this, cx| this.act(DiagnosticsAction::RefreshResources, cx),
        ));
        self.section(
            theme,
            copy::RESOURCE_HISTORY,
            Some(header.into_any_element()),
            rows,
        )
    }

    fn warm_data_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            div()
                .py_2()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::WARM_DATA_DESCRIPTION)
                .child(format!(
                    "{} warm of {} held",
                    self.model.warm.warm_count, self.model.warm.atom_count
                ))
                .into_any_element(),
        );
        rows.push(
            div()
                .flex()
                .gap_2()
                .py_2()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::KIND)
                .child(copy::COUNT)
                .child(copy::IDLE_COLUMN)
                .child(copy::EXPIRES_IN)
                .into_any_element(),
        );
        if self.model.warm.groups.is_empty() {
            rows.push(
                div()
                    .py_3()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::NO_WARM_DATA)
                    .into_any_element(),
            );
        }
        for group in &self.model.warm.groups {
            rows.push(
                div()
                    .flex()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(group.kind.clone())
                    .child(group.count.to_string())
                    .child(format_diagnostics_duration(group.oldest_idle_ms))
                    .child(format_diagnostics_duration(group.next_expiry_ms))
                    .into_any_element(),
            );
        }
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .child(self.button(
                theme,
                "drop-warm-data",
                copy::DROP_WARM_DATA,
                copy::DROP_WARM_DATA,
                cx,
                |this, cx| this.act(DiagnosticsAction::DropWarmData, cx),
            ))
            .child(self.button(
                theme,
                "refresh-warm-data",
                copy::REFRESH_WARM_DATA,
                copy::REFRESH_WARM_DATA,
                cx,
                |this, cx| this.act(DiagnosticsAction::RefreshWarmData, cx),
            ));
        self.section(
            theme,
            copy::WARM_DATA,
            Some(header.into_any_element()),
            rows,
        )
    }

    fn background_activity_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let background = &self.model.background;
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .py_3()
                .child(copy::BACKGROUND_ACTIVITY_SETTING)
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(background_description(background)),
                )
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::BACKGROUND_ACTIVITY_DESCRIPTION),
                )
                .into_any_element(),
        );
        let mut selector = div().flex().items_center().gap_1().child(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::BACKGROUND_PROFILE),
        );
        let displayed = if background.mixed {
            copy::MIXED.to_owned()
        } else {
            background_profile_label(&background.profile).to_owned()
        };
        selector = selector.child(displayed);
        for (id, profile, label) in [
            ("bg-balanced", "balanced", copy::BALANCED),
            ("bg-performance", "performance", copy::PERFORMANCE),
            ("bg-battery", "battery-saver", copy::BATTERY_SAVER),
        ] {
            selector = selector.child(self.button(
                theme,
                id,
                label,
                copy::BACKGROUND_PROFILE,
                cx,
                move |this, cx| {
                    this.set_background(&[("backgroundActivityProfile", json!(profile))], cx);
                },
            ));
        }
        rows.push(selector.into_any_element());
        if self.model.can_maintain {
            let actions = div().flex().items_center().gap_2().child(self.button(
                theme,
                "edit-background",
                copy::CONFIGURE_ADVANCED,
                copy::BACKGROUND_DIALOG_DESCRIPTION,
                cx,
                |this, cx| {
                    this.background_dialog_open = !this.background_dialog_open;
                    cx.notify();
                },
            ));
            if self.background_dialog_open {
                rows.push(self.background_dialog(theme, cx));
            }
            rows.push(
                actions
                    .child(
                        div()
                            .id("reset-background")
                            .px_2()
                            .py_1()
                            .rounded(theme.sizes.radius_sm)
                            .border_1()
                            .border_color(theme.colors.border)
                            .cursor_pointer()
                            .child(copy::RESET_BACKGROUND)
                            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                                this.reset_background(cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        self.section(theme, copy::BACKGROUND_ACTIVITY, None, rows)
    }

    fn background_dialog(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let background = self.model.background.clone();
        let controls = [
            (
                "git-fetch",
                copy::GIT_FETCH_INTERVAL,
                copy::GIT_FETCH_DESCRIPTION,
                background.git_fetch_seconds,
                "gitFetchIntervalSeconds",
            ),
            (
                "provider-health",
                copy::PROVIDER_HEALTH_INTERVAL,
                copy::PROVIDER_HEALTH_DESCRIPTION,
                background.provider_health_seconds,
                "providerHealthIntervalSeconds",
            ),
            (
                "active-host",
                copy::HOST_POWER_MONITOR,
                copy::HOST_POWER_DESCRIPTION,
                background.active_host_power_seconds,
                "activeHostPowerIntervalSeconds",
            ),
            (
                "idle-host",
                copy::IDLE_HOST_MONITOR,
                copy::IDLE_HOST_DESCRIPTION,
                background.idle_host_power_seconds,
                "idleHostPowerIntervalSeconds",
            ),
        ];
        let mut rows = vec![
            div()
                .text_color(theme.colors.muted_foreground)
                .text_size(theme.typography.text_2xs)
                .child(copy::BACKGROUND_DIALOG_DESCRIPTION)
                .into_any_element(),
            div()
                .child(copy::SHARED_POLICY)
                .child(copy::SHARED_POLICY_DESCRIPTION)
                .into_any_element(),
        ];
        for (id, label, description, value, key) in controls {
            let id_dec = format!("{id}-decrease");
            let id_inc = format!("{id}-increase");
            rows.push(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(
                        div().flex().flex_col().child(label).child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(description),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(id_dec))
                                    .cursor_pointer()
                                    .child("−")
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                                            this.set_background(
                                                &[(key, json!(value.saturating_sub(5).max(1)))],
                                                cx,
                                            );
                                        },
                                    )),
                            )
                            .child(value.to_string())
                            .child(copy::SECONDS)
                            .child(
                                div()
                                    .id(SharedString::from(id_inc))
                                    .cursor_pointer()
                                    .child("+")
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                                            this.set_background(&[(key, json!(value + 5))], cx);
                                        },
                                    )),
                            ),
                    )
                    .into_any_element(),
            );
        }
        rows.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .pt_2()
                .child(self.button(
                    theme,
                    "background-reset",
                    copy::RESET_ALL,
                    copy::RESET_ALL,
                    cx,
                    |this, cx| this.reset_background(cx),
                ))
                .child(self.button(
                    theme,
                    "background-done",
                    copy::DONE,
                    copy::DONE,
                    cx,
                    |this, cx| {
                        this.background_dialog_open = false;
                        cx.notify();
                    },
                ))
                .into_any_element(),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(theme.colors.border)
            .children(rows)
            .into_any_element()
    }
}

fn boolean_state_label(value: &str, yes: &'static str, no: &'static str) -> String {
    match value {
        "true" => yes.to_owned(),
        "false" => no.to_owned(),
        _ => copy::UNKNOWN.to_owned(),
    }
}

fn window_label(window_ms: i64) -> &'static str {
    match window_ms {
        300_000 => "5m",
        900_000 => "15m",
        1_800_000 => "30m",
        _ => "1h",
    }
}

/// Opens a window showing the screen with the recorded fixture; 900 px wide so the narrow
/// layout is what the picture run draws (issue #4176 asks for keyboard and 900 px).
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: DiagnosticsModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<DiagnosticsScreen>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(820.0)),
        })),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        cx.new(move |_| DiagnosticsScreen::new(theme, model, on_action))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S12";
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

//! Settings → Diagnostics (S12, #4176), following the web panels
//! `DiagnosticsSettings.tsx`, `ResourceMonitorDiagnostics.tsx`, `WarmDataDiagnostics.tsx` and
//! `BackgroundActivitySettings.tsx`. The running app reads the server; `fixture.json` is for
//! tests and pictures. Every interaction is one `DiagnosticsAction`.

mod server;
pub mod strings;
mod view;

pub use view::DiagnosticsScreen;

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
    pub child_pids: Vec<u64>,
    pub io_semantics: String,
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
    /// The values differ from the profile's own.
    pub advanced: bool,
    pub pause_when_host_locked: bool,
    pub pause_when_host_low_power: bool,
    pub pause_when_client_low_power: bool,
    pub pause_when_on_battery: bool,
}

pub const DEFAULT_BACKGROUND_ACTIVITY: BackgroundActivity = BackgroundActivity {
    profile: String::new(),
    mixed: false,
    git_fetch_seconds: 300,
    provider_health_seconds: 60,
    active_host_power_seconds: 30,
    idle_host_power_seconds: 120,
    advanced: false,
    pause_when_host_locked: true,
    pause_when_host_low_power: true,
    pause_when_client_low_power: true,
    pause_when_on_battery: false,
};

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticsModel {
    pub access: AccessState,
    pub can_maintain: bool,
    pub can_write_settings: bool,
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
            can_maintain: value["canMaintain"] == true,
            can_write_settings: value["canMaintain"] == true,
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
        if !self.can_write_settings {
            return;
        }
        let mut pairs = Vec::new();
        for (key, value) in changes {
            match *key {
                "backgroundActivityProfile" => {
                    if let Some(profile) = value.as_str() {
                        self.background.profile = profile.to_owned();
                        self.background.mixed = false;
                        self.background.advanced = false;
                    }
                }
                "sharedPolicy" => {
                    if let Some(profile) = value.as_str() {
                        self.background.profile = profile.to_owned();
                    }
                }
                "pauseWhenHostLocked" => {
                    self.background.pause_when_host_locked = value == &Value::Bool(true);
                }
                "pauseWhenHostLowPower" => {
                    self.background.pause_when_host_low_power = value == &Value::Bool(true);
                }
                "pauseWhenClientLowPower" => {
                    self.background.pause_when_client_low_power = value == &Value::Bool(true);
                }
                "pauseWhenOnBattery" => {
                    self.background.pause_when_on_battery = value == &Value::Bool(true);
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
        if !self.can_write_settings {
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
        rss_bytes: unsigned(value, "residentBytes").max(unsigned(value, "rssBytes")),
        child_pids: value["childPids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect(),
        io_semantics: text(value, "ioSemantics").unwrap_or_default(),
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
        advanced: value["advanced"] == true,
        pause_when_host_locked: value["pauseWhenHostLocked"] != false,
        pause_when_host_low_power: value["pauseWhenHostLowPower"] != false,
        pause_when_client_low_power: value["pauseWhenClientLowPower"] != false,
        pause_when_on_battery: value["pauseWhenOnBattery"] == true,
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

pub fn io_semantics_label(semantics: &str) -> &'static str {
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

pub const SCREEN_ID: &str = "S12";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        DiagnosticsScreen::live(theme, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;

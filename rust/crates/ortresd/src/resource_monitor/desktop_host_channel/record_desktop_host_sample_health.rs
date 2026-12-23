#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/DesktopHostChannel.ts` lines 305–814: the receiver
//! that reads the desktop app's messages, and the control messages sent back to it.
//!
//! The descriptors are injected as streams, because opening a raw descriptor needs `unsafe`.
//! Part 1's `DesktopHostChannelMessage`, `DesktopHostControlMessage` and
//! `DesktopShellEnvironmentSnapshot` do not match `packages/contracts/src/resourceMonitor.ts`
//! (other type tags, no `version`, no `null` for a removed variable), so the wire shapes here
//! follow the contract instead.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use ortres_shared::background_activity_settings::{
    ServerSettings, resolve_server_background_activity_settings,
};
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;

use super::{
    DEFAULT_HOST_POWER_ACTIVE_INTERVAL_MS, DEFAULT_HOST_POWER_IDLE_INTERVAL_MS,
    DesktopHostChannelError, DesktopHostChannelHealth, DesktopHostChannelService,
    DesktopHostControlError, DesktopHostControlFailed, DesktopHostControlStalled,
    DesktopHostDecodeFailed, DesktopHostDescriptorUnavailable, DesktopHostProtocolMismatch,
    DesktopHostStale, DesktopHostStreamClosed, DesktopHostStreamFailed, DesktopTrackSwitch,
    INITIAL_SAMPLE_DEADLINE_MS, STALE_CHECK_INTERVAL, initial_desktop_host_contact_at,
    is_desktop_host_contact_stale, resolve_desktop_host_snapshot_stale_after_ms,
};
use crate::resource_monitor::native_monitor_client::decode_monitor_event::event_version as message_version;
use crate::subscribe_before_snapshot::SnapshotSubscription;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A key that must be present, though its value may be `null`.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

/// A key that may be absent, though its value may not be `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackgroundBooleanState {
    #[serde(rename = "true")]
    True,
    #[serde(rename = "false")]
    False,
    #[serde(rename = "unknown")]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostPowerThermalState {
    Unknown,
    Nominal,
    Fair,
    Serious,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostPowerSource {
    Unknown,
    NodeMacosShell,
    NodeMacosNative,
    NodeLinux,
    NodeWindows,
    ElectronMain,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopHostPowerSnapshot {
    pub source: HostPowerSource,
    pub idle: BackgroundBooleanState,
    #[serde(deserialize_with = "nullable")]
    pub idle_seconds: Option<f64>,
    pub locked: BackgroundBooleanState,
    pub suspended: bool,
    pub on_battery: BackgroundBooleanState,
    pub low_power_mode: BackgroundBooleanState,
    pub thermal_state: HostPowerThermalState,
    pub stale: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopElectronProcessType {
    Browser,
    Tab,
    Utility,
    Zygote,
    #[serde(rename = "Sandbox helper")]
    SandboxHelper,
    #[serde(rename = "GPU")]
    Gpu,
    #[serde(rename = "Pepper Plugin")]
    PepperPlugin,
    #[serde(rename = "Pepper Plugin Broker")]
    PepperPluginBroker,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopElectronProcessMetric {
    pub pid: NonZeroU64,
    pub creation_time_ms: u64,
    #[serde(rename = "type")]
    pub kind: DesktopElectronProcessType,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub service_name: Option<String>,
    pub cpu_percent: f64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub cumulative_cpu_seconds: Option<f64>,
    pub idle_wakeups_per_second: f64,
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopMemoryPressureLevel {
    Normal,
    Elevated,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopMemoryPressure {
    pub level: DesktopMemoryPressureLevel,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub app_working_set_bytes: u64,
    pub sampled_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopHostSnapshot {
    pub version: u64,
    pub sequence: u64,
    pub sampled_at_unix_ms: i64,
    pub electron_pid: NonZeroU64,
    pub power: DesktopHostPowerSnapshot,
    #[serde(deserialize_with = "nullable")]
    pub speed_limit_percent: Option<f64>,
    pub electron_processes: Vec<DesktopElectronProcessMetric>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_pressure: Option<DesktopMemoryPressure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopUpdateRemoteOutcome {
    ReadyToInstall,
    UpToDate,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopUpdateStatus {
    Disabled,
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Downloaded,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopUpdateChannel {
    Latest,
    Nightly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopRuntimeArch {
    Arm64,
    X64,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopUpdateErrorContext {
    Check,
    Download,
    Install,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateReleaseNote {
    pub version: String,
    pub items: Vec<String>,
    pub total_items: f64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub released_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub intro: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub stats: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub footer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateTrackMismatch {
    pub build_channel: DesktopUpdateChannel,
}

/// A key whose value may only be `true`.
fn literal_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    if bool::deserialize(deserializer)? {
        Ok(Some(true))
    } else {
        Err(serde::de::Error::custom("expected true"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateState {
    pub enabled: bool,
    pub status: DesktopUpdateStatus,
    pub channel: DesktopUpdateChannel,
    pub current_version: String,
    pub host_arch: DesktopRuntimeArch,
    pub app_arch: DesktopRuntimeArch,
    pub running_under_arm64_translation: bool,
    #[serde(deserialize_with = "nullable")]
    pub available_version: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub downloaded_version: Option<String>,
    pub release_notes: Vec<DesktopUpdateReleaseNote>,
    pub omitted_release_count: f64,
    #[serde(deserialize_with = "nullable")]
    pub download_percent: Option<f64>,
    #[serde(deserialize_with = "nullable")]
    pub checked_at: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub message: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub error_context: Option<DesktopUpdateErrorContext>,
    pub can_retry: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub not_applied_version: Option<String>,
    #[serde(
        default,
        deserialize_with = "literal_true",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel_blocked_by_policy: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub track_mismatch: Option<DesktopUpdateTrackMismatch>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateStatusReport {
    pub version: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub request_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub prepared_request_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub outcome: Option<DesktopUpdateRemoteOutcome>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    pub state: DesktopUpdateState,
}

/// The variables a `ShellEnvironmentPatch` may carry; others are dropped.
const SHELL_ENVIRONMENT_PATCH_FIELDS: [&str; 30] = [
    "PATH",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSH_AUTH_SOCK",
    "HOMEBREW_PREFIX",
    "HOMEBREW_CELLAR",
    "HOMEBREW_REPOSITORY",
    "XDG_CONFIG_HOME",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    "WAYLAND_DISPLAY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "ORTRES_GITHUB_APP_CLIENT_ID",
    "ORTRES_FEATURE_FLAGS",
    "ORTRES_RELEASE_BASE_URL",
    "__MISE_DIFF",
    "JAVA_HOME",
    "PNPM_HOME",
    "FNM_DIR",
    "FNM_MULTISHELL_PATH",
];

fn shell_environment_patch<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, Option<String>>, D::Error> {
    let fields = HashMap::<String, Value>::deserialize(deserializer)?;
    SHELL_ENVIRONMENT_PATCH_FIELDS
        .iter()
        .filter_map(|name| fields.get_key_value(*name))
        .map(|(name, value)| match value {
            Value::Null => Ok((name.clone(), None)),
            Value::String(value) => Ok((name.clone(), Some(value.clone()))),
            _ => Err(serde::de::Error::custom(format!(
                "{name} is not a string or null"
            ))),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DesktopShellEnvironmentSnapshot {
    pub version: u64,
    pub discovered: bool,
    pub platform: String,
    /// `None` removes the variable.
    #[serde(deserialize_with = "shell_environment_patch")]
    pub environment: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
enum DesktopHostChannelMessage {
    #[serde(rename = "desktopHostHello")]
    Hello {
        #[serde(rename = "version")]
        _version: u64,
        #[serde(rename = "electronPid")]
        _electron_pid: NonZeroU64,
    },
    #[serde(rename = "shellEnvironment")]
    ShellEnvironment(DesktopShellEnvironmentSnapshot),
    #[serde(rename = "desktopHost")]
    DesktopHost(Box<DesktopHostSnapshot>),
    #[serde(rename = "desktopUpdateStatus")]
    UpdateStatus(Box<DesktopUpdateStatusReport>),
}

fn decode_message(value: Value) -> Result<DesktopHostChannelMessage, DesktopHostChannelError> {
    if let Some(version) = message_version(&value)
        && version != 1.0
    {
        return Err(DesktopHostChannelError::ProtocolMismatch(
            DesktopHostProtocolMismatch {
                expected_version: 1,
                received_version: version as i64,
            },
        ));
    }
    let failed =
        |cause: String| DesktopHostChannelError::DecodeFailed(DesktopHostDecodeFailed { cause });
    let mut message: DesktopHostChannelMessage =
        serde_json::from_value(value).map_err(|error| failed(error.to_string()))?;
    match &mut message {
        DesktopHostChannelMessage::DesktopHost(snapshot) => {
            iso_date(snapshot.sampled_at_unix_ms)
                .filter(|_| snapshot.sampled_at_unix_ms >= 0)
                .ok_or_else(|| failed("sampledAtUnixMs is not a date".to_string()))?;
            snapshot
                .power
                .updated_at
                .parse::<Timestamp>()
                .map_err(|error| failed(error.to_string()))?;
        }
        DesktopHostChannelMessage::UpdateStatus(report) => {
            for text in [
                &mut report.request_id,
                &mut report.prepared_request_id,
                &mut report.reason,
            ]
            .into_iter()
            .flatten()
            {
                *text = js_trim(text).to_string();
                if text.is_empty() {
                    return Err(failed("expected a non-empty string".to_string()));
                }
            }
        }
        _ => {}
    }
    Ok(message)
}

/// Millisecond Unix time as `Date.prototype.toISOString` writes it.
fn iso_date(unix_ms: i64) -> Option<String> {
    let timestamp = Timestamp::from_millisecond(unix_ms).ok()?;
    Some(timestamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// A sliding `PubSub`: slow subscribers lose the oldest changes.
type Changes<T> = broadcast::Sender<T>;

fn publish<T>(changes: &Changes<T>, value: T) {
    // Nobody may be listening.
    let _ = changes.send(value);
}

fn record_desktop_host_sample_health(
    health: &mut DesktopHostChannelHealth,
    health_changes: &Changes<DesktopHostChannelHealth>,
    sampled_at: Option<String>,
) {
    *health = DesktopHostChannelHealth {
        status: "healthy".to_string(),
        last_sample_at: Some(sampled_at),
        last_error: None,
    };
    publish(health_changes, health.clone());
}

fn normalize_receiver_error(error: DesktopHostChannelError) -> DesktopHostChannelError {
    match error {
        DesktopHostChannelError::StreamClosed(closed) => {
            DesktopHostChannelError::DecodeFailed(DesktopHostDecodeFailed {
                cause: closed.message(),
            })
        }
        error => error,
    }
}

pub async fn write_all_to_file_descriptor(
    fd: i64,
    descriptor: &mut (dyn AsyncWrite + Send + Unpin),
    payload: &[u8],
) -> Result<(), DesktopHostControlError> {
    let failed = |cause: std::io::Error| {
        DesktopHostControlError::Failed(DesktopHostControlFailed {
            fd,
            operation: "write".to_string(),
            cause: cause.to_string(),
        })
    };
    let mut remaining = payload;
    while !remaining.is_empty() {
        let written = descriptor.write(remaining).await.map_err(failed)?;
        require_desktop_host_write_progress(fd, remaining.len(), written)
            .map_err(DesktopHostControlError::Stalled)?;
        remaining = remaining.get(written..).unwrap_or_default();
    }
    descriptor.flush().await.map_err(failed)
}

pub fn require_desktop_host_write_progress(
    fd: i64,
    remaining_bytes: usize,
    written: usize,
) -> Result<(), DesktopHostControlStalled> {
    if written > 0 {
        Ok(())
    } else {
        Err(DesktopHostControlStalled {
            fd,
            remaining_bytes: i64::try_from(remaining_bytes).unwrap_or(i64::MAX),
        })
    }
}

/// `makeApplyDesktopShellEnvironmentSnapshot`'s result: applies a snapshot for this platform to
/// the environment and to TLS trust.
pub type ApplyShellEnvironment =
    Box<dyn FnMut(&mut HashMap<String, String>, &DesktopShellEnvironmentSnapshot) + Send>;

pub struct DesktopShellEnvironmentUpdates {
    environment: Arc<Mutex<HashMap<String, String>>>,
    apply_shell_environment: Mutex<ApplyShellEnvironment>,
    path_changes: watch::Sender<u64>,
}

pub fn make_desktop_shell_environment_updates(
    environment: Arc<Mutex<HashMap<String, String>>>,
    apply_shell_environment: ApplyShellEnvironment,
) -> DesktopShellEnvironmentUpdates {
    DesktopShellEnvironmentUpdates {
        environment,
        apply_shell_environment: Mutex::new(apply_shell_environment),
        path_changes: watch::Sender::new(0),
    }
}

impl DesktopShellEnvironmentUpdates {
    pub fn apply(&self, message: &DesktopShellEnvironmentSnapshot) {
        let read_path = |environment: &HashMap<String, String>| {
            environment
                .get("PATH")
                .or_else(|| environment.get("Path"))
                .cloned()
        };
        let mut environment = lock(&self.environment);
        let before = read_path(&environment);
        lock(&self.apply_shell_environment)(&mut environment, message);
        if read_path(&environment) != before {
            self.path_changes.send_modify(|changes| *changes += 1);
        }
    }

    /// Changes when a snapshot changes PATH. The last change is replayed, because the provider
    /// watcher may subscribe after the snapshot arrived.
    pub fn path_changes(&self) -> watch::Receiver<u64> {
        let mut changes = self.path_changes.subscribe();
        if *changes.borrow_and_update() > 0 {
            changes.mark_changed();
        }
        changes
    }
}

pub struct DesktopHostDescriptor<Stream> {
    pub fd: i64,
    pub stream: Stream,
}

/// The settings as they are now, and their changes since.
pub struct SettingsSubscription {
    pub settings: ServerSettings,
    pub changes: broadcast::Receiver<ServerSettings>,
}

pub struct MakeOptions {
    /// `ServerConfig.mode`.
    pub mode: String,
    pub desktop_host: Option<DesktopHostDescriptor<Box<dyn AsyncRead + Send + Unpin>>>,
    pub desktop_host_control: Option<DesktopHostDescriptor<Box<dyn AsyncWrite + Send + Unpin>>>,
    pub shell_environment: DesktopShellEnvironmentUpdates,
    pub settings: SettingsSubscription,
    /// The clock, in Unix milliseconds.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// Held together, so a snapshot, its health and its change are seen as one step.
struct State {
    latest: Option<DesktopHostSnapshot>,
    health: DesktopHostChannelHealth,
    last_contact_at_ms: Option<i64>,
    snapshot_stale_after_ms: i64,
    latest_update_report: Option<DesktopUpdateStatusReport>,
}

struct Inner {
    state: Mutex<State>,
    changes: Changes<DesktopHostSnapshot>,
    health_changes: Changes<DesktopHostChannelHealth>,
    update_report_changes: Changes<DesktopUpdateStatusReport>,
    control: tokio::sync::Mutex<Option<DesktopHostDescriptor<Box<dyn AsyncWrite + Send + Unpin>>>>,
    shell_environment: DesktopShellEnvironmentUpdates,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// Dropping it stops the receiver and closes both descriptors.
pub struct DesktopHostChannel {
    inner: Arc<Inner>,
    _tasks: JoinSet<()>,
}

pub async fn make(options: MakeOptions) -> DesktopHostChannel {
    let desktop_host_fd = options.desktop_host.as_ref().map(|host| host.fd);
    let has_control = options.desktop_host_control.is_some();
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            latest: None,
            health: DesktopHostChannelHealth {
                status: match desktop_host_fd {
                    None => "unavailable",
                    Some(_) => "starting",
                }
                .to_string(),
                last_sample_at: None,
                last_error: match desktop_host_fd {
                    None => Some(Some(
                        DesktopHostDescriptorUnavailable { mode: options.mode }.message(),
                    )),
                    Some(_) => None,
                },
            },
            last_contact_at_ms: initial_desktop_host_contact_at(
                desktop_host_fd,
                (options.now_ms)(),
            ),
            snapshot_stale_after_ms: resolve_desktop_host_snapshot_stale_after_ms(
                DEFAULT_HOST_POWER_ACTIVE_INTERVAL_MS as i64,
                DEFAULT_HOST_POWER_IDLE_INTERVAL_MS as i64,
            ),
            latest_update_report: None,
        }),
        changes: broadcast::Sender::new(8),
        health_changes: broadcast::Sender::new(4),
        update_report_changes: broadcast::Sender::new(16),
        control: tokio::sync::Mutex::new(options.desktop_host_control),
        shell_environment: options.shell_environment,
        now_ms: options.now_ms,
    });

    let mut tasks = JoinSet::new();
    if has_control {
        let SettingsSubscription {
            settings,
            mut changes,
        } = options.settings;
        if let Err(error) = inner.send_host_power_intervals(&settings).await {
            tracing::warn!(cause = %error.message(), "Failed to configure desktop host-power intervals");
        }
        let inner = Arc::clone(&inner);
        tasks.spawn(async move {
            loop {
                let settings = match changes.recv().await {
                    Ok(settings) => settings,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                };
                if let Err(error) = inner.send_host_power_intervals(&settings).await {
                    tracing::warn!(cause = %error.message(), "Failed to update desktop host-power intervals");
                }
            }
        });
    }
    if let Some(DesktopHostDescriptor { fd, stream }) = options.desktop_host {
        let receiver = Arc::clone(&inner);
        tasks.spawn(async move { receiver.receive(fd, stream).await });
        let inner = Arc::clone(&inner);
        tasks.spawn(async move {
            loop {
                tokio::time::sleep(STALE_CHECK_INTERVAL).await;
                inner.check_stale(fd, (inner.now_ms)());
            }
        });
    }
    DesktopHostChannel {
        inner,
        _tasks: tasks,
    }
}

impl Inner {
    fn update_health(&self, state: &mut State, status: &str, last_error: Option<String>) {
        state.health.status = status.to_string();
        state.health.last_error = last_error.map(Some);
        publish(&self.health_changes, state.health.clone());
    }

    async fn send_control_message(&self, message: Value) -> Result<(), DesktopHostControlError> {
        let mut control = self.control.lock().await;
        let Some(DesktopHostDescriptor { fd, stream }) = control.as_mut() else {
            return Ok(());
        };
        for name in ["requestId", "targetVersion"] {
            if message
                .get(name)
                .and_then(Value::as_str)
                .is_some_and(|text| js_trim(text).is_empty())
            {
                return Err(DesktopHostControlError::Failed(DesktopHostControlFailed {
                    fd: *fd,
                    operation: "encode".to_string(),
                    cause: format!("{name} is empty"),
                }));
            }
        }
        let result =
            write_all_to_file_descriptor(*fd, stream.as_mut(), format!("{message}\n").as_bytes())
                .await;
        if let Err(error) = &result {
            self.update_health(&mut lock(&self.state), "degraded", Some(error.message()));
        }
        result
    }

    async fn send_host_power_intervals(
        &self,
        settings: &ServerSettings,
    ) -> Result<(), DesktopHostControlError> {
        let resolved = resolve_server_background_activity_settings(settings);
        // `Math.max(1, Math.round(ms))`
        let interval = |ms: f64| ((ms + 0.5).floor() as i64).max(1);
        let active_interval_ms = interval(resolved.host_power_monitor_active_interval);
        let idle_interval_ms = interval(resolved.host_power_monitor_idle_interval);
        self.send_control_message(json!({
            "version": 1,
            "type": "setHostPowerIntervals",
            "activeIntervalMs": active_interval_ms,
            "idleIntervalMs": idle_interval_ms,
        }))
        .await?;
        lock(&self.state).snapshot_stale_after_ms =
            resolve_desktop_host_snapshot_stale_after_ms(active_interval_ms, idle_interval_ms);
        Ok(())
    }

    async fn receive(&self, fd: i64, stream: Box<dyn AsyncRead + Send + Unpin>) {
        let result = self.receive_messages(fd, stream).await;
        let mut state = lock(&self.state);
        match result {
            Ok(()) => {
                let closed = DesktopHostStreamClosed { fd }.message();
                self.update_health(&mut state, "stopped", Some(closed));
            }
            Err(error) => {
                let error = normalize_receiver_error(error);
                self.update_health(&mut state, "degraded", Some(error.message()));
            }
        }
    }

    async fn receive_messages(
        &self,
        fd: i64,
        stream: Box<dyn AsyncRead + Send + Unpin>,
    ) -> Result<(), DesktopHostChannelError> {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line).await.map_err(|cause| {
                DesktopHostChannelError::StreamFailed(DesktopHostStreamFailed {
                    fd,
                    cause: cause.to_string(),
                })
            })?;
            if read == 0 {
                return Ok(());
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\n', '\r']);
            if text.is_empty() {
                continue;
            }
            let value = serde_json::from_str(text).map_err(|error| {
                DesktopHostChannelError::DecodeFailed(DesktopHostDecodeFailed {
                    cause: error.to_string(),
                })
            })?;
            self.handle_message(decode_message(value)?);
        }
    }

    fn handle_message(&self, message: DesktopHostChannelMessage) {
        let mut state = lock(&self.state);
        state.last_contact_at_ms = Some((self.now_ms)());
        match message {
            DesktopHostChannelMessage::Hello { .. } => {
                self.update_health(&mut state, "healthy", None);
            }
            DesktopHostChannelMessage::ShellEnvironment(message) => {
                drop(state);
                self.shell_environment.apply(&message);
            }
            DesktopHostChannelMessage::UpdateStatus(report) => {
                state.latest_update_report = Some((*report).clone());
                publish(&self.update_report_changes, *report);
            }
            DesktopHostChannelMessage::DesktopHost(snapshot) => {
                let sampled_at = iso_date(snapshot.sampled_at_unix_ms);
                state.latest = Some((*snapshot).clone());
                record_desktop_host_sample_health(
                    &mut state.health,
                    &self.health_changes,
                    sampled_at,
                );
                publish(&self.changes, *snapshot);
            }
        }
    }

    fn check_stale(&self, fd: i64, now_ms: i64) {
        let mut state = lock(&self.state);
        let stale_after_ms = state.snapshot_stale_after_ms;
        let stale_snapshot = state
            .latest
            .as_mut()
            .filter(|latest| {
                !latest.power.stale && now_ms - latest.sampled_at_unix_ms >= stale_after_ms
            })
            .map(|latest| {
                latest.power.stale = true;
                latest.clone()
            });
        if let Some(stale_snapshot) = stale_snapshot {
            let (status, last_error) = if state.health.status == "stopped" {
                ("stopped", state.health.last_error.clone().flatten())
            } else {
                (
                    "degraded",
                    Some(DesktopHostStale { fd, stale_after_ms }.message()),
                )
            };
            self.update_health(&mut state, status, last_error);
            publish(&self.changes, stale_snapshot);
            return;
        }
        if !is_desktop_host_contact_stale(state.last_contact_at_ms, now_ms) {
            return;
        }
        let stale_message = DesktopHostStale {
            fd,
            stale_after_ms: INITIAL_SAMPLE_DEADLINE_MS as i64,
        }
        .message();
        let health = &state.health;
        if health.status == "stopped"
            || health.last_sample_at.is_some()
            || (health.status == "degraded"
                && health.last_error.as_ref().and_then(Option::as_deref) == Some(&stale_message))
        {
            return;
        }
        self.update_health(&mut state, "degraded", Some(stale_message));
    }
}

impl DesktopHostChannel {
    pub fn latest(&self) -> Option<DesktopHostSnapshot> {
        lock(&self.inner.state).latest.clone()
    }

    pub fn changes(&self) -> broadcast::Receiver<DesktopHostSnapshot> {
        self.inner.changes.subscribe()
    }

    pub fn subscribe(&self) -> SnapshotAndChanges<DesktopHostSnapshot> {
        let state = lock(&self.inner.state);
        SnapshotAndChanges {
            latest: state.latest.clone(),
            changes: self.inner.changes.subscribe(),
        }
    }

    /// Changes when a desktop shell environment changes this process's PATH; replays the last one.
    pub fn path_changes(&self) -> watch::Receiver<u64> {
        self.inner.shell_environment.path_changes()
    }

    pub fn health(&self) -> DesktopHostChannelHealth {
        lock(&self.inner.state).health.clone()
    }

    pub fn subscribe_health(&self) -> SnapshotSubscription<DesktopHostChannelHealth> {
        let state = lock(&self.inner.state);
        SnapshotSubscription {
            latest: state.health.clone(),
            changes: self.inner.health_changes.subscribe(),
        }
    }

    pub async fn set_diagnostics_demand(
        &self,
        enabled: bool,
    ) -> Result<(), DesktopHostControlError> {
        self.inner
            .send_control_message(
                json!({ "version": 1, "type": "setDiagnosticsDemand", "enabled": enabled }),
            )
            .await
    }

    /// Tells the desktop parent that the server accepts requests, so it can skip readiness polling.
    pub async fn announce_server_ready(&self) -> Result<(), DesktopHostControlError> {
        self.inner
            .send_control_message(json!({ "version": 1, "type": "serverReady" }))
            .await
    }

    pub async fn request_desktop_update(
        &self,
        request_id: &str,
        track_switch: Option<&DesktopTrackSwitch>,
    ) -> Result<(), DesktopHostControlError> {
        let mut message =
            json!({ "version": 1, "type": "requestDesktopUpdate", "requestId": request_id });
        if let Some(track_switch) = track_switch {
            message["channel"] = json!(track_switch.channel);
            message["targetVersion"] = json!(track_switch.target_version);
        }
        self.inner.send_control_message(message).await
    }

    pub async fn commit_desktop_update(
        &self,
        request_id: &str,
    ) -> Result<(), DesktopHostControlError> {
        self.inner
            .send_control_message(
                json!({ "version": 1, "type": "commitDesktopUpdate", "requestId": request_id }),
            )
            .await
    }

    pub async fn cancel_desktop_update(
        &self,
        request_id: &str,
    ) -> Result<(), DesktopHostControlError> {
        self.inner
            .send_control_message(
                json!({ "version": 1, "type": "cancelDesktopUpdate", "requestId": request_id }),
            )
            .await
    }

    pub fn desktop_updates(&self) -> SnapshotAndChanges<DesktopUpdateStatusReport> {
        let state = lock(&self.inner.state);
        SnapshotAndChanges {
            latest: state.latest_update_report.clone(),
            changes: self.inner.update_report_changes.subscribe(),
        }
    }
}

/// `{ latest: Option<T>; changes: Stream<T> }`.
#[derive(Debug)]
pub struct SnapshotAndChanges<T> {
    pub latest: Option<T>,
    pub changes: broadcast::Receiver<T>,
}

/// What `layer_test` answers instead of its defaults.
#[derive(Debug, Clone, Default)]
pub struct LayerTestOverrides {
    pub latest: Option<DesktopHostSnapshot>,
    pub health: Option<DesktopHostChannelHealth>,
    pub desktop_update: Option<DesktopUpdateStatusReport>,
}

/// `layerTest`: a channel without a desktop, whose control messages go nowhere.
pub fn layer_test(overrides: LayerTestOverrides) -> DesktopHostChannel {
    DesktopHostChannel {
        inner: Arc::new(Inner {
            state: Mutex::new(State {
                latest: overrides.latest,
                health: overrides
                    .health
                    .unwrap_or_else(|| DesktopHostChannelHealth {
                        status: "unavailable".to_string(),
                        last_sample_at: None,
                        last_error: Some(Some(
                            "Desktop host channel test implementation is unavailable.".to_string(),
                        )),
                    }),
                last_contact_at_ms: None,
                snapshot_stale_after_ms: i64::MAX,
                latest_update_report: overrides.desktop_update,
            }),
            changes: broadcast::Sender::new(8),
            health_changes: broadcast::Sender::new(4),
            update_report_changes: broadcast::Sender::new(16),
            control: tokio::sync::Mutex::new(None),
            shell_environment: make_desktop_shell_environment_updates(
                Arc::default(),
                Box::new(|_, _| {}),
            ),
            now_ms: Arc::new(|| 0),
        }),
        _tasks: JoinSet::new(),
    }
}

impl DesktopHostChannelService for DesktopHostChannel {
    fn latest(&self) -> Option<Value> {
        let mut value = serde_json::to_value(self.latest()?).ok()?;
        value["type"] = json!("desktopHost");
        Some(value)
    }

    fn health(&self) -> DesktopHostChannelHealth {
        self.health()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use ortres_shared::background_activity_settings::{
        BackgroundActivityOverrides, BackgroundActivityProfile, BackgroundActivityProfileSelection,
        BackgroundActivitySettings,
    };
    use ortres_shared::shell::is_command_available::apply_shell_environment;
    use tokio::io::{DuplexStream, duplex};

    use super::super::{
        CaCertificate, TlsCertificateStore, make_apply_desktop_shell_environment_snapshot,
        update_certificates,
    };
    use super::*;

    // TS: "models a zero-byte control write as a stalled descriptor"
    #[test]
    fn models_a_zero_byte_control_write_as_a_stalled_descriptor() {
        let error = require_desktop_host_write_progress(7, 42, 0).unwrap_err();
        assert_eq!(error.tag(), "DesktopHostControlStalled");
        assert_eq!((error.fd, error.remaining_bytes), (7, 42));
        assert_eq!(
            error.message(),
            "Desktop host channel control stalled on fd 7 with 42 bytes remaining."
        );
        require_desktop_host_write_progress(7, 42, 1).unwrap();
    }

    fn settings(profile: BackgroundActivityProfileSelection) -> ServerSettings {
        ServerSettings {
            background_activity: BackgroundActivitySettings {
                schema_version: 1,
                profile,
                base_profile: None,
                overrides: BackgroundActivityOverrides {
                    automatic_git_fetch_interval: None,
                    provider_health_refresh_interval: None,
                    host_power_monitor_active_interval: None,
                    host_power_monitor_idle_interval: None,
                    pause_when_host_locked: None,
                    pause_when_host_low_power: None,
                    pause_when_client_low_power: None,
                    pause_when_on_battery: None,
                },
            },
            background_activity_profile: BackgroundActivityProfile::Balanced,
            automatic_git_fetch_interval: 0.0,
            provider_health_refresh_interval: 0.0,
        }
    }

    struct Desktop {
        channel: DesktopHostChannel,
        host: DuplexStream,
        control: BufReader<DuplexStream>,
        settings: broadcast::Sender<ServerSettings>,
        environment: Arc<Mutex<HashMap<String, String>>>,
        now: Arc<AtomicI64>,
        health: broadcast::Receiver<DesktopHostChannelHealth>,
    }

    impl Desktop {
        async fn start() -> Self {
            let (host, host_reader) = duplex(65_536);
            let (control, control_writer) = duplex(65_536);
            let settings_changes = broadcast::Sender::new(4);
            let environment = Arc::new(Mutex::new(HashMap::from([(
                "PATH".to_string(),
                "/old/bin".to_string(),
            )])));
            let now = Arc::new(AtomicI64::new(1_000));
            let clock = Arc::clone(&now);
            let channel = make(MakeOptions {
                mode: "desktop".to_string(),
                desktop_host: Some(DesktopHostDescriptor {
                    fd: 3,
                    stream: Box::new(host_reader),
                }),
                desktop_host_control: Some(DesktopHostDescriptor {
                    fd: 4,
                    stream: Box::new(control_writer),
                }),
                shell_environment: make_desktop_shell_environment_updates(
                    Arc::clone(&environment),
                    Box::new(|environment, message| {
                        apply_shell_environment(
                            environment,
                            &message.environment,
                            &message.platform,
                        );
                    }),
                ),
                settings: SettingsSubscription {
                    settings: settings(BackgroundActivityProfileSelection::Performance),
                    changes: settings_changes.subscribe(),
                },
                now_ms: Arc::new(move || clock.load(Ordering::SeqCst)),
            })
            .await;
            let health = channel.subscribe_health().changes;
            Self {
                channel,
                host,
                control: BufReader::new(control),
                settings: settings_changes,
                environment,
                now,
                health,
            }
        }

        async fn send(&mut self, message: Value) {
            self.host
                .write_all(format!("{message}\n\n").as_bytes())
                .await
                .unwrap();
        }

        async fn control(&mut self) -> Value {
            let mut line = String::new();
            self.control.read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn check_stale(&self, now: i64) {
            self.channel.inner.check_stale(3, now);
        }
    }

    fn snapshot(sampled_at: i64) -> Value {
        json!({
            "version": 1,
            "type": "desktopHost",
            "sequence": 0,
            "sampledAtUnixMs": sampled_at,
            "electronPid": 42,
            "power": {
                "source": "electron-main",
                "idle": "false",
                "idleSeconds": null,
                "locked": "unknown",
                "suspended": false,
                "onBattery": "true",
                "lowPowerMode": "unknown",
                "thermalState": "nominal",
                "stale": false,
                "updatedAt": "2026-01-01T00:00:00.000Z",
            },
            "speedLimitPercent": null,
            "electronProcesses": [{
                "pid": 42,
                "creationTimeMs": 5,
                "type": "Sandbox helper",
                "cpuPercent": 1.5,
                "idleWakeupsPerSecond": 0.5,
                "workingSetBytes": 10,
                "peakWorkingSetBytes": 20,
            }],
        })
    }

    fn error(health: &DesktopHostChannelHealth) -> Option<&str> {
        health.last_error.as_ref()?.as_deref()
    }

    #[tokio::test]
    async fn a_server_without_a_desktop_is_unavailable_and_sends_nothing() {
        let (_sender, changes) = broadcast::channel(1);
        let channel = make(MakeOptions {
            mode: "web".to_string(),
            desktop_host: None,
            desktop_host_control: None,
            shell_environment: make_desktop_shell_environment_updates(
                Arc::default(),
                Box::new(|_, _| {}),
            ),
            settings: SettingsSubscription {
                settings: settings(BackgroundActivityProfileSelection::Balanced),
                changes,
            },
            now_ms: Arc::new(|| 0),
        })
        .await;
        assert_eq!(channel.health().status, "unavailable");
        assert_eq!(
            error(&channel.health()),
            Some("Desktop host channel descriptor is unavailable in 'web' mode.")
        );
        channel.announce_server_ready().await.unwrap();
    }

    #[tokio::test]
    async fn receives_snapshots_until_they_go_stale_and_the_stream_closes() {
        let mut desktop = Desktop::start().await;
        assert_eq!(desktop.channel.health().status, "starting");
        desktop
            .send(json!({ "version": 1, "type": "desktopHostHello", "electronPid": 42 }))
            .await;
        assert_eq!(desktop.health.recv().await.unwrap().status, "healthy");

        let mut changes = desktop.channel.subscribe().changes;
        desktop.send(snapshot(1_767_225_600_000)).await;
        let received = changes.recv().await.unwrap();
        assert_eq!(
            DesktopHostChannelService::latest(&desktop.channel),
            Some({
                let mut expected = snapshot(1_767_225_600_000);
                expected["electronProcesses"] =
                    serde_json::to_value(&received.electron_processes).unwrap();
                expected
            })
        );
        let health = desktop.health.recv().await.unwrap();
        assert_eq!(
            health.last_sample_at,
            Some(Some("2026-01-01T00:00:00.000Z".to_string()))
        );

        // Performance: 30s active, 120s idle, plus 30s of grace.
        desktop.check_stale(1_767_225_600_000 + 149_999);
        assert!(!desktop.channel.latest().unwrap().power.stale);
        desktop.check_stale(1_767_225_600_000 + 150_000);
        assert!(changes.recv().await.unwrap().power.stale);
        let health = desktop.health.recv().await.unwrap();
        assert_eq!(health.status, "degraded");
        assert_eq!(
            error(&health),
            Some("Desktop host channel on fd 3 has not updated for 150000ms.")
        );

        desktop.host.shutdown().await.unwrap();
        let health = desktop.health.recv().await.unwrap();
        assert_eq!(health.status, "stopped");
        assert_eq!(
            error(&health),
            Some("Desktop host channel stream on fd 3 closed.")
        );
    }

    #[tokio::test]
    async fn a_desktop_that_never_reports_degrades_once() {
        let mut desktop = Desktop::start().await;
        desktop.check_stale(1_000 + 89_999);
        assert_eq!(desktop.channel.health().status, "starting");
        desktop.check_stale(1_000 + 90_000);
        desktop.check_stale(1_000 + 120_000);
        assert_eq!(
            error(&desktop.health.recv().await.unwrap()),
            Some("Desktop host channel on fd 3 has not updated for 90000ms.")
        );
        assert!(desktop.health.try_recv().is_err());

        // A message counts as contact.
        desktop.now.store(500_000, Ordering::SeqCst);
        desktop
            .send(json!({ "version": 1, "type": "desktopHostHello", "electronPid": 42 }))
            .await;
        assert_eq!(desktop.health.recv().await.unwrap().status, "healthy");
        desktop.check_stale(500_000 + 89_999);
        assert_eq!(desktop.channel.health().status, "healthy");
    }

    #[tokio::test]
    async fn an_unreadable_message_degrades_the_channel() {
        for (message, expected) in [
            (
                json!({ "version": 2, "type": "desktopHostHello", "electronPid": 42 }),
                "Desktop host channel protocol 2 is incompatible with expected protocol 1.",
            ),
            (
                json!({ "type": "desktopHostHello", "electronPid": 42 }),
                "Failed to decode desktop host channel.",
            ),
            (
                json!({ "version": 1, "type": "desktopHostHello", "electronPid": 0 }),
                "Failed to decode desktop host channel.",
            ),
            (
                json!({ "version": 1, "type": "unknown" }),
                "Failed to decode desktop host channel.",
            ),
        ] {
            let mut desktop = Desktop::start().await;
            desktop.send(message).await;
            let health = desktop.health.recv().await.unwrap();
            assert_eq!(health.status, "degraded");
            assert_eq!(error(&health), Some(expected));
        }
    }

    #[tokio::test]
    async fn control_messages_follow_the_contract() {
        let mut desktop = Desktop::start().await;
        assert_eq!(
            desktop.control().await,
            json!({
                "version": 1,
                "type": "setHostPowerIntervals",
                "activeIntervalMs": 30_000,
                "idleIntervalMs": 120_000,
            })
        );
        desktop
            .settings
            .send(settings(BackgroundActivityProfileSelection::Balanced))
            .unwrap();
        assert_eq!(desktop.control().await["idleIntervalMs"], 300_000);

        desktop.channel.announce_server_ready().await.unwrap();
        desktop.channel.set_diagnostics_demand(true).await.unwrap();
        let track_switch = DesktopTrackSwitch {
            channel: "nightly".to_string(),
            target_version: "2.0.0".to_string(),
        };
        desktop
            .channel
            .request_desktop_update("r1", Some(&track_switch))
            .await
            .unwrap();
        desktop.channel.commit_desktop_update("r1").await.unwrap();
        desktop.channel.cancel_desktop_update("r1").await.unwrap();
        for expected in [
            json!({ "version": 1, "type": "serverReady" }),
            json!({ "version": 1, "type": "setDiagnosticsDemand", "enabled": true }),
            json!({
                "version": 1,
                "type": "requestDesktopUpdate",
                "requestId": "r1",
                "channel": "nightly",
                "targetVersion": "2.0.0",
            }),
            json!({ "version": 1, "type": "commitDesktopUpdate", "requestId": "r1" }),
            json!({ "version": 1, "type": "cancelDesktopUpdate", "requestId": "r1" }),
        ] {
            assert_eq!(desktop.control().await, expected);
        }
        assert_eq!(
            desktop
                .channel
                .commit_desktop_update(" ")
                .await
                .unwrap_err()
                .message(),
            "Desktop host channel control 'encode' failed on fd 4."
        );

        let Desktop {
            channel,
            control,
            mut health,
            ..
        } = desktop;
        drop(control);
        assert!(channel.announce_server_ready().await.is_err());
        let health = health.recv().await.unwrap();
        assert_eq!(health.status, "degraded");
        assert_eq!(
            error(&health),
            Some("Desktop host channel control 'write' failed on fd 4.")
        );
    }

    #[tokio::test]
    async fn shell_snapshots_patch_the_environment_and_replay_a_path_change() {
        let mut desktop = Desktop::start().await;
        let mut before = desktop.channel.path_changes();
        assert!(!before.has_changed().unwrap());
        desktop
            .send(json!({
                "version": 1,
                "type": "shellEnvironment",
                "discovered": true,
                "platform": "darwin",
                "environment": { "PATH": "/fresh/bin", "JAVA_HOME": null, "LD_PRELOAD": "/x" },
            }))
            .await;
        before.changed().await.unwrap();
        assert_eq!(
            *desktop.environment.lock().unwrap(),
            HashMap::from([("PATH".to_string(), "/fresh/bin".to_string())])
        );
        let late = desktop.channel.path_changes();
        assert!(late.has_changed().unwrap());
    }

    fn update_state() -> Value {
        json!({
            "enabled": true,
            "status": "up-to-date",
            "channel": "nightly",
            "currentVersion": "1.0.0",
            "hostArch": "arm64",
            "appArch": "x64",
            "runningUnderArm64Translation": true,
            "availableVersion": null,
            "downloadedVersion": null,
            "releaseNotes": [
                { "version": "1.0.0", "items": ["a"], "totalItems": 1.0, "intro": "Hi" },
            ],
            "omittedReleaseCount": 0.0,
            "downloadPercent": 12.5,
            "checkedAt": null,
            "message": null,
            "errorContext": "download",
            "canRetry": false,
            "channelBlockedByPolicy": true,
            "trackMismatch": { "buildChannel": "latest" },
        })
    }

    #[test]
    fn an_update_state_outside_the_contract_is_refused() {
        let decode = |state: &Value| {
            decode_message(json!({ "version": 1, "type": "desktopUpdateStatus", "state": state }))
        };
        assert!(decode(&update_state()).is_ok());
        for (name, value) in [
            ("status", json!("paused")),
            ("channelBlockedByPolicy", json!(false)),
            ("notAppliedVersion", Value::Null),
            ("releaseNotes", json!([{ "version": "1.0.0" }])),
        ] {
            let mut state = update_state();
            state[name] = value;
            assert!(decode(&state).is_err(), "{name}");
        }
        let mut state = update_state();
        state.as_object_mut().unwrap().remove("availableVersion");
        assert!(decode(&state).is_err());
    }

    #[tokio::test]
    async fn the_test_layer_is_unavailable_unless_overridden() {
        let channel = layer_test(LayerTestOverrides::default());
        assert_eq!(channel.latest(), None);
        assert_eq!(
            error(&channel.health()),
            Some("Desktop host channel test implementation is unavailable.")
        );
        channel.request_desktop_update("r1", None).await.unwrap();
        let latest: DesktopHostSnapshot = serde_json::from_value(snapshot(5)).unwrap();
        let channel = layer_test(LayerTestOverrides {
            latest: Some(latest.clone()),
            ..LayerTestOverrides::default()
        });
        assert_eq!(channel.subscribe().latest, Some(latest));
    }

    #[tokio::test]
    async fn desktop_update_reports_are_kept_for_later_subscribers() {
        let mut desktop = Desktop::start().await;
        let mut changes = desktop.channel.desktop_updates().changes;
        desktop
            .send(json!({
                "version": 1,
                "type": "desktopUpdateStatus",
                "requestId": " r1 ",
                "outcome": "ready-to-install",
                "state": update_state(),
            }))
            .await;
        let report = changes.recv().await.unwrap();
        assert_eq!(report.request_id.as_deref(), Some("r1"));
        assert_eq!(serde_json::to_value(&report.state).unwrap(), update_state());
        assert_eq!(
            report.outcome,
            Some(DesktopUpdateRemoteOutcome::ReadyToInstall)
        );
        assert_eq!(desktop.channel.desktop_updates().latest, Some(report));
    }

    /// Node's TLS store: a list with an unparseable certificate is refused as a whole.
    #[derive(Clone, Default)]
    struct TlsStore {
        extra: Vec<CaCertificate>,
        default: Arc<Mutex<Vec<CaCertificate>>>,
    }

    impl TlsStore {
        fn sorted(&self) -> Vec<CaCertificate> {
            let mut certificates = self.default.lock().unwrap().clone();
            certificates.sort_by_key(|certificate| format!("{certificate:?}"));
            certificates
        }
    }

    impl TlsCertificateStore for TlsStore {
        fn get_extra_certificates(&self) -> Vec<CaCertificate> {
            self.extra.clone()
        }

        fn get_default_certificates(&self) -> Vec<CaCertificate> {
            self.default.lock().unwrap().clone()
        }

        fn set_default_certificates(&self, certificates: &[CaCertificate]) -> Result<(), String> {
            if certificates.contains(&pem("invalid")) {
                return Err("PEM routines::bad base64 decode".to_string());
            }
            *self.default.lock().unwrap() = certificates.to_vec();
            Ok(())
        }
    }

    fn text(body: &str) -> String {
        format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----")
    }

    fn pem(body: &str) -> CaCertificate {
        CaCertificate::Pem(text(body))
    }

    fn shell_snapshot(
        platform: &str,
        discovered: bool,
        environment: &[(&str, Option<&str>)],
    ) -> DesktopShellEnvironmentSnapshot {
        DesktopShellEnvironmentSnapshot {
            version: 1,
            discovered,
            platform: platform.to_string(),
            environment: environment
                .iter()
                .map(|(name, value)| (name.to_string(), value.map(str::to_string)))
                .collect(),
        }
    }

    // TS: "preserves system and bundled roots when the first snapshot withdraws overlapping extras"
    #[test]
    fn preserves_system_and_bundled_roots_when_the_first_snapshot_withdraws_overlapping_extras() {
        let roots = vec![pem("bundled"), pem("shared"), pem("shared"), pem("system")];
        let extra = vec![pem("system"), pem("bundled"), pem("shared")];
        let tls = TlsStore {
            default: Arc::new(Mutex::new([roots.clone(), extra.clone()].concat())),
            extra,
        };
        let mut environment =
            HashMap::from([("NODE_EXTRA_CA_CERTS".to_string(), "startup.pem".to_string())]);
        make_apply_desktop_shell_environment_snapshot("darwin".to_string(), Box::new(tls.clone()))(
            &mut environment,
            &shell_snapshot("darwin", true, &[("NODE_EXTRA_CA_CERTS", None)]),
        );
        assert!(environment.is_empty());
        assert_eq!(tls.sorted(), roots);
    }

    // TS: "updates live TLS trust when shell certificates arrive after startup"
    #[test]
    fn updates_live_tls_trust_when_shell_certificates_arrive_after_startup() {
        const PENDING: &str = "ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING";
        const EXTRA_CERTS: &str = "NODE_EXTRA_CA_CERTS";
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("extra-ca.pem");
        let path = file.to_str().unwrap();
        let (baseline, extra, replacement) = (pem("a"), pem("b"), pem("c"));
        let tls = TlsStore {
            extra: Vec::new(),
            default: Arc::new(Mutex::new(vec![baseline.clone()])),
        };
        std::fs::write(&file, format!("{}\n{}", text("b"), text("c"))).unwrap();
        let mut environment = HashMap::from([(PENDING.to_string(), "1".to_string())]);
        let applier = |tls: &TlsStore| {
            make_apply_desktop_shell_environment_snapshot(
                "darwin".to_string(),
                Box::new(tls.clone()),
            )
        };
        let mut apply = applier(&tls);
        let message = shell_snapshot("darwin", true, &[(EXTRA_CERTS, Some(path))]);

        apply(
            &mut environment,
            &shell_snapshot("win32", true, &[(EXTRA_CERTS, Some(path))]),
        );
        assert_eq!(tls.sorted(), std::slice::from_ref(&baseline));
        assert_eq!(environment.get(PENDING).map(String::as_str), Some("1"));

        apply(&mut environment, &message);
        assert_eq!(
            tls.sorted(),
            [baseline.clone(), extra.clone(), replacement.clone()]
        );
        assert_eq!(environment.get(EXTRA_CERTS).map(String::as_str), Some(path));
        assert!(!environment.contains_key(PENDING));

        std::fs::write(&file, text("c")).unwrap();
        apply(&mut environment, &message);
        let replaced = [baseline.clone(), replacement];
        assert_eq!(tls.sorted(), replaced);

        std::fs::write(&file, text("invalid")).unwrap();
        apply(&mut environment, &message);
        assert_eq!(tls.sorted(), replaced);

        std::fs::remove_file(&file).unwrap();
        apply(&mut environment, &message);
        assert_eq!(
            update_certificates(&tls, std::slice::from_ref(&baseline), Some(path))
                .unwrap_err()
                .message(),
            "Failed to update desktop shell TLS certificates."
        );
        assert_eq!(tls.sorted(), replaced);

        apply(
            &mut environment,
            &shell_snapshot("darwin", true, &[(EXTRA_CERTS, None)]),
        );
        assert_eq!(tls.sorted(), [baseline]);
        assert!(!environment.contains_key(EXTRA_CERTS));

        let opaque = TlsStore::default();
        std::fs::write(&file, text("b")).unwrap();
        applier(&opaque)(&mut environment, &message);
        assert!(opaque.sorted().is_empty());
        assert_eq!(environment.get(EXTRA_CERTS).map(String::as_str), Some(path));
    }

    // TS: "applies platform=$platform discovered=$discovered with pending=$pending"
    #[test]
    fn applies_a_snapshot_by_platform_and_discovery() {
        let variables = |entries: &[(&str, &str)]| -> HashMap<String, String> {
            entries
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect()
        };
        for (platform, discovered, applied, pending) in [
            ("darwin", true, true, false),
            ("win32", true, false, true),
            ("darwin", false, true, true),
        ] {
            let mut environment = variables(&[
                ("PATH", "/old/bin"),
                ("JAVA_HOME", "/old/java"),
                ("UNRELATED", "keep"),
                ("ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING", "1"),
            ]);
            make_apply_desktop_shell_environment_snapshot(
                "darwin".to_string(),
                Box::new(TlsStore::default()),
            )(
                &mut environment,
                &shell_snapshot(
                    platform,
                    discovered,
                    &[("PATH", Some("/fresh/bin")), ("JAVA_HOME", None)],
                ),
            );
            let mut expected = variables(&[("UNRELATED", "keep")]);
            if applied {
                expected.extend(variables(&[("PATH", "/fresh/bin")]));
            } else {
                expected.extend(variables(&[
                    ("PATH", "/old/bin"),
                    ("JAVA_HOME", "/old/java"),
                ]));
            }
            if pending {
                expected.extend(variables(&[(
                    "ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING",
                    "1",
                )]));
            }
            assert_eq!(environment, expected, "{platform} {discovered}");
        }
    }
}

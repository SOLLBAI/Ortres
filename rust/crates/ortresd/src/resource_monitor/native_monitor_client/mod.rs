#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/NativeMonitorClient.ts`: constants, errors, health and
//! collection control. The client itself is in `apply_collection_control`.

pub mod apply_collection_control;
pub mod decode_monitor_event;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use self::apply_collection_control::ChildProcessHandle;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    BackgroundBooleanState, DesktopHostPowerSnapshot, HostPowerSource, HostPowerThermalState,
};
use crate::resource_monitor::model::ResourceMonitorSnapshotEvent;
use crate::resource_monitor::resource_monitor_binary::ResourceMonitorBinaryError;

pub const SAMPLE_INTERVAL_MS: i64 = 1_000;
pub const IDLE_SAMPLE_INTERVAL_MS: i64 = 0;
pub const BATTERY_SAMPLE_INTERVAL_MS: i64 = 5_000;
pub const CONSTRAINED_SAMPLE_INTERVAL_MS: i64 = 15_000;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub const SAMPLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub const PROCESS_TABLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub const HISTORY_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const INITIAL_RESTART_DELAY: Duration = Duration::from_millis(500);
pub const MAX_RESTART_DELAY: Duration = Duration::from_secs(10);
pub const FAILURE_WINDOW_MS: i64 = 60_000;
pub const MAX_FAILURES_PER_WINDOW: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorSpawnFailed {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl NativeMonitorSpawnFailed {
    pub fn message(&self) -> String {
        format!("Failed to start resource monitor '{}'.", self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorHandshakeTimedOut {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub timeout_ms: i64,
}

impl NativeMonitorHandshakeTimedOut {
    pub fn message(&self) -> String {
        format!(
            "Resource monitor handshake timed out after {}ms.",
            self.timeout_ms
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorRequestTimedOut {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub operation: String,
    pub timeout_ms: i64,
}

impl NativeMonitorRequestTimedOut {
    pub fn message(&self) -> String {
        format!(
            "Resource monitor '{}' request timed out after {}ms.",
            self.operation, self.timeout_ms
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorProtocolMismatch {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub expected_version: i64,
    pub received_version: serde_json::Number,
}

impl NativeMonitorProtocolMismatch {
    pub fn message(&self) -> String {
        format!(
            "Resource monitor protocol {} is incompatible with expected protocol {}.",
            self.received_version, self.expected_version
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorDecodeFailed {
    #[serde(rename = "_tag")]
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl NativeMonitorDecodeFailed {
    pub fn message(&self) -> String {
        "Failed to decode resource monitor output.".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorCommandFailed {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl NativeMonitorCommandFailed {
    pub fn message(&self) -> String {
        format!("Resource monitor command '{}' failed.", self.operation)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorExited {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub exit_code: i64,
}

impl NativeMonitorExited {
    pub fn message(&self) -> String {
        format!("Resource monitor exited with code {}.", self.exit_code)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorStreamClosed {
    #[serde(rename = "_tag")]
    pub tag: String,
}

impl NativeMonitorStreamClosed {
    pub fn message(&self) -> String {
        "Resource monitor event stream closed unexpectedly.".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorUnavailable {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub reason: String,
}

impl NativeMonitorUnavailable {
    pub fn message(&self) -> String {
        format!("Resource monitor is unavailable: {}", self.reason)
    }
}

/// `NativeMonitorClientError` (the binary errors plus every monitor lifecycle error).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NativeMonitorClientError {
    ResourceMonitorBinary(ResourceMonitorBinaryError),
    SpawnFailed(NativeMonitorSpawnFailed),
    HandshakeTimedOut(NativeMonitorHandshakeTimedOut),
    RequestTimedOut(NativeMonitorRequestTimedOut),
    ProtocolMismatch(NativeMonitorProtocolMismatch),
    DecodeFailed(NativeMonitorDecodeFailed),
    CommandFailed(NativeMonitorCommandFailed),
    Exited(NativeMonitorExited),
    StreamClosed(NativeMonitorStreamClosed),
    Unavailable(NativeMonitorUnavailable),
}

impl NativeMonitorClientError {
    pub fn tag(&self) -> &str {
        match self {
            Self::ResourceMonitorBinary(error) => error.tag(),
            Self::SpawnFailed(error) => &error.tag,
            Self::HandshakeTimedOut(error) => &error.tag,
            Self::RequestTimedOut(error) => &error.tag,
            Self::ProtocolMismatch(error) => &error.tag,
            Self::DecodeFailed(error) => &error.tag,
            Self::CommandFailed(error) => &error.tag,
            Self::Exited(error) => &error.tag,
            Self::StreamClosed(error) => &error.tag,
            Self::Unavailable(error) => &error.tag,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::ResourceMonitorBinary(error) => error.message(),
            Self::SpawnFailed(error) => error.message(),
            Self::HandshakeTimedOut(error) => error.message(),
            Self::RequestTimedOut(error) => error.message(),
            Self::ProtocolMismatch(error) => error.message(),
            Self::DecodeFailed(error) => error.message(),
            Self::CommandFailed(error) => error.message(),
            Self::Exited(error) => error.message(),
            Self::StreamClosed(error) => error.message(),
            Self::Unavailable(error) => error.message(),
        }
    }
}

impl std::fmt::Display for NativeMonitorClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for NativeMonitorClientError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorClientHealth {
    pub status: String,
    pub hello: Option<Value>,
    pub last_sample_at: Option<String>,
    pub last_error: Option<String>,
    pub restart_count: i64,
    pub sample_interval_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMonitorSnapshot {
    pub generation: i64,
    pub snapshot: Value,
}

#[derive(Clone)]
pub struct ClientState {
    pub status: String,
    pub handle: Option<Arc<ChildProcessHandle>>,
    pub hello: Option<Value>,
    pub last_sample_at: Option<String>,
    pub last_error: Option<String>,
    pub restart_count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionControl {
    pub host_power: DesktopHostPowerSnapshot,
    pub live_subscriber_count: i64,
    pub sample_interval_ms: i64,
}

pub struct PendingHistoryRequest {
    pub deferred: tokio::sync::oneshot::Sender<
        Result<Vec<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>,
    >,
    pub snapshots: Vec<ResourceMonitorSnapshotEvent>,
}

/// `initialState`: status `"starting"`, no handle/hello/sample/error, zero restarts.
pub fn initial_state() -> ClientState {
    ClientState {
        status: "starting".to_owned(),
        handle: None,
        hello: None,
        last_sample_at: None,
        last_error: None,
        restart_count: 0,
    }
}

pub fn to_health(state: &ClientState, sample_interval_ms: i64) -> NativeMonitorClientHealth {
    NativeMonitorClientHealth {
        status: state.status.clone(),
        hello: state.hello.clone(),
        last_sample_at: state.last_sample_at.clone(),
        last_error: state.last_error.clone(),
        restart_count: state.restart_count,
        sample_interval_ms,
    }
}

fn is_thermally_constrained(snapshot: &DesktopHostPowerSnapshot) -> bool {
    matches!(
        snapshot.thermal_state,
        HostPowerThermalState::Serious | HostPowerThermalState::Critical
    )
}

/// Without a live subscriber the sidecar does not sample on a timer, so an idle server never walks
/// the process table. History then covers only time with a subscriber.
fn resolve_native_sample_interval_ms(
    snapshot: &DesktopHostPowerSnapshot,
    live_subscriber_count: i64,
) -> i64 {
    if live_subscriber_count == 0 {
        return IDLE_SAMPLE_INTERVAL_MS;
    }
    if snapshot.stale || snapshot.source == HostPowerSource::Unknown {
        return SAMPLE_INTERVAL_MS;
    }
    if snapshot.suspended
        || snapshot.locked == BackgroundBooleanState::True
        || snapshot.low_power_mode == BackgroundBooleanState::True
        || is_thermally_constrained(snapshot)
    {
        return CONSTRAINED_SAMPLE_INTERVAL_MS;
    }
    if snapshot.on_battery == BackgroundBooleanState::True {
        return BATTERY_SAMPLE_INTERVAL_MS;
    }
    SAMPLE_INTERVAL_MS
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records the wanted state even when `apply` fails, so the next update sends what is missing.
pub async fn commit_collection_control_update<E, F>(
    desired_state: &Mutex<CollectionControl>,
    applied_state: &Mutex<CollectionControl>,
    update: impl FnOnce(&CollectionControl) -> CollectionControl,
    apply: impl FnOnce(CollectionControl, CollectionControl) -> F,
) -> Result<(CollectionControl, CollectionControl), E>
where
    F: Future<Output = Result<(), E>>,
{
    let (previous_desired, next) = {
        let mut desired = lock(desired_state);
        let next = update(&desired);
        (std::mem::replace(&mut *desired, next.clone()), next)
    };
    let previous_applied = lock(applied_state).clone();
    apply(previous_applied, next.clone()).await?;
    *lock(applied_state) = next.clone();
    Ok((previous_desired, next))
}

pub async fn synchronize_collection_control_on_start<E, F>(
    mutex: &Semaphore,
    desired_state: &Mutex<CollectionControl>,
    applied_state: &Mutex<CollectionControl>,
    apply: impl FnOnce(CollectionControl) -> F,
    mark_ready: impl FnOnce(),
) -> Result<CollectionControl, E>
where
    F: Future<Output = Result<(), E>>,
{
    let _permit = mutex.acquire().await.ok();
    let control = lock(desired_state).clone();
    apply(control.clone()).await?;
    *lock(applied_state) = control.clone();
    mark_ready();
    Ok(control)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn base_power() -> DesktopHostPowerSnapshot {
        DesktopHostPowerSnapshot {
            source: HostPowerSource::ElectronMain,
            idle: BackgroundBooleanState::False,
            idle_seconds: Some(0.0),
            locked: BackgroundBooleanState::False,
            suspended: false,
            on_battery: BackgroundBooleanState::False,
            low_power_mode: BackgroundBooleanState::False,
            thermal_state: HostPowerThermalState::Nominal,
            stale: false,
            updated_at: "2026-06-17T12:00:00.000Z".to_owned(),
        }
    }

    fn control(live: i64, interval: i64) -> CollectionControl {
        CollectionControl {
            host_power: base_power(),
            live_subscriber_count: live,
            sample_interval_ms: interval,
        }
    }

    #[test]
    fn constants_match_the_typescript_values() {
        assert_eq!(SAMPLE_INTERVAL_MS, 1_000);
        assert_eq!(IDLE_SAMPLE_INTERVAL_MS, 0);
        assert_eq!(BATTERY_SAMPLE_INTERVAL_MS, 5_000);
        assert_eq!(CONSTRAINED_SAMPLE_INTERVAL_MS, 15_000);
        assert_eq!(HANDSHAKE_TIMEOUT, Duration::from_secs(5));
        assert_eq!(SAMPLE_REQUEST_TIMEOUT, Duration::from_secs(5));
        assert_eq!(PROCESS_TABLE_REQUEST_TIMEOUT, Duration::from_secs(5));
        assert_eq!(HISTORY_REQUEST_TIMEOUT, Duration::from_secs(15));
        assert_eq!(INITIAL_RESTART_DELAY, Duration::from_millis(500));
        assert_eq!(MAX_RESTART_DELAY, Duration::from_secs(10));
        assert_eq!(FAILURE_WINDOW_MS, 60_000);
        assert_eq!(MAX_FAILURES_PER_WINDOW, 5);
    }

    #[test]
    fn formats_every_error_message_and_tag() {
        let spawn = NativeMonitorClientError::SpawnFailed(NativeMonitorSpawnFailed {
            tag: "NativeMonitorSpawnFailed".to_owned(),
            path: "/bin/monitor".to_owned(),
            cause: Some(json!("boom")),
        });
        assert_eq!(spawn.tag(), "NativeMonitorSpawnFailed");
        assert_eq!(
            spawn.message(),
            "Failed to start resource monitor '/bin/monitor'."
        );
        let handshake =
            NativeMonitorClientError::HandshakeTimedOut(NativeMonitorHandshakeTimedOut {
                tag: "NativeMonitorHandshakeTimedOut".to_owned(),
                timeout_ms: 5_000,
            });
        assert_eq!(
            handshake.message(),
            "Resource monitor handshake timed out after 5000ms."
        );
        let request = NativeMonitorClientError::RequestTimedOut(NativeMonitorRequestTimedOut {
            tag: "NativeMonitorRequestTimedOut".to_owned(),
            operation: "sampleNow".to_owned(),
            timeout_ms: 5_000,
        });
        assert_eq!(
            request.message(),
            "Resource monitor 'sampleNow' request timed out after 5000ms."
        );
        let mismatch = NativeMonitorClientError::ProtocolMismatch(NativeMonitorProtocolMismatch {
            tag: "NativeMonitorProtocolMismatch".to_owned(),
            expected_version: 2,
            received_version: 1.into(),
        });
        assert_eq!(
            mismatch.message(),
            "Resource monitor protocol 1 is incompatible with expected protocol 2."
        );
        assert_eq!(
            NativeMonitorClientError::DecodeFailed(NativeMonitorDecodeFailed {
                tag: "NativeMonitorDecodeFailed".to_owned(),
                cause: None,
            })
            .message(),
            "Failed to decode resource monitor output."
        );
        assert_eq!(
            NativeMonitorClientError::CommandFailed(NativeMonitorCommandFailed {
                tag: "NativeMonitorCommandFailed".to_owned(),
                operation: "sample".to_owned(),
                cause: Some(json!("io")),
            })
            .message(),
            "Resource monitor command 'sample' failed."
        );
        assert_eq!(
            NativeMonitorClientError::Exited(NativeMonitorExited {
                tag: "NativeMonitorExited".to_owned(),
                exit_code: 3,
            })
            .message(),
            "Resource monitor exited with code 3."
        );
        assert_eq!(
            NativeMonitorClientError::StreamClosed(NativeMonitorStreamClosed {
                tag: "NativeMonitorStreamClosed".to_owned(),
            })
            .message(),
            "Resource monitor event stream closed unexpectedly."
        );
        assert_eq!(
            NativeMonitorClientError::Unavailable(NativeMonitorUnavailable {
                tag: "NativeMonitorUnavailable".to_owned(),
                reason: "timeout".to_owned(),
            })
            .message(),
            "Resource monitor is unavailable: timeout"
        );
        let binary = NativeMonitorClientError::ResourceMonitorBinary(
            ResourceMonitorBinaryError::Unsupported(
                crate::resource_monitor::resource_monitor_binary::ResourceMonitorBinaryUnsupported::new(
                    "linux", "ia32",
                ),
            ),
        );
        assert_eq!(binary.tag(), "ResourceMonitorBinaryUnsupported");
    }

    #[test]
    fn exposes_the_initial_state_as_starting_health() {
        let state = initial_state();
        assert_eq!(state.status, "starting");
        assert!(state.handle.is_none());
        assert_eq!(state.restart_count, 0);
        assert_eq!(
            serde_json::to_string(&to_health(&state, 1_000)).unwrap(),
            r#"{"status":"starting","hello":null,"lastSampleAt":null,"lastError":null,"restartCount":0,"sampleIntervalMs":1000}"#
        );
    }

    #[test]
    fn picks_the_sample_interval_from_subscribers_and_host_power() {
        let with = |change: fn(&mut DesktopHostPowerSnapshot)| {
            let mut power = base_power();
            change(&mut power);
            resolve_native_sample_interval_ms(&power, 1)
        };
        assert_eq!(resolve_native_sample_interval_ms(&base_power(), 0), 0);
        assert_eq!(resolve_native_sample_interval_ms(&base_power(), 2), 1_000);
        assert_eq!(with(|power| power.suspended = true), 15_000);
        assert_eq!(
            with(|power| power.locked = BackgroundBooleanState::True),
            15_000
        );
        assert_eq!(
            with(|power| power.low_power_mode = BackgroundBooleanState::True),
            15_000
        );
        assert_eq!(
            with(|power| power.thermal_state = HostPowerThermalState::Serious),
            15_000
        );
        assert_eq!(
            with(|power| power.thermal_state = HostPowerThermalState::Critical),
            15_000
        );
        assert_eq!(
            with(|power| power.on_battery = BackgroundBooleanState::True),
            5_000
        );
        assert_eq!(
            with(|power| {
                power.stale = true;
                power.suspended = true;
            }),
            1_000
        );
        assert_eq!(
            with(|power| {
                power.source = HostPowerSource::Unknown;
                power.suspended = true;
            }),
            1_000
        );
    }

    #[tokio::test]
    async fn retains_desired_demand_and_retries_unapplied_sidecar_state() {
        let initial = control(0, 5_000);
        let desired = Mutex::new(initial.clone());
        let applied = Mutex::new(initial.clone());
        let received_states = Mutex::new(Vec::new());
        let record = |previous: &CollectionControl, next: &CollectionControl| {
            lock(&received_states).push((previous.sample_interval_ms, next.sample_interval_ms));
        };

        let received = commit_collection_control_update(
            &desired,
            &applied,
            |current| CollectionControl {
                live_subscriber_count: 1,
                sample_interval_ms: 1_000,
                ..current.clone()
            },
            |previous, next| {
                record(&previous, &next);
                async { Err("sidecar write failed") }
            },
        )
        .await;

        assert_eq!(received, Err("sidecar write failed"));
        assert_eq!(*lock(&desired), control(1, 1_000));
        assert_eq!(*lock(&applied), initial);

        commit_collection_control_update(&desired, &applied, CollectionControl::clone, |p, n| {
            record(&p, &n);
            async { Ok::<_, ()>(()) }
        })
        .await
        .unwrap();
        assert_eq!(
            *lock(&received_states),
            vec![(5_000, 1_000), (5_000, 1_000)]
        );
        assert_eq!(*lock(&applied), *lock(&desired));
    }

    #[tokio::test]
    async fn serializes_startup_synchronization_with_runtime_control_updates() {
        let initial = control(0, 5_000);
        let desired = Arc::new(Mutex::new(initial.clone()));
        let applied = Arc::new(Mutex::new(initial.clone()));
        let ready = Arc::new(Mutex::new(false));
        let mutex = Arc::new(Semaphore::new(1));
        let applied_intervals = Arc::new(Mutex::new(Vec::new()));
        let (startup_applying, applying) = tokio::sync::oneshot::channel();
        let (release_startup, released) = tokio::sync::oneshot::channel::<()>();

        let startup = tokio::spawn({
            let (desired, applied) = (Arc::clone(&desired), Arc::clone(&applied));
            let (ready, mutex) = (Arc::clone(&ready), Arc::clone(&mutex));
            let applied_intervals = Arc::clone(&applied_intervals);
            async move {
                synchronize_collection_control_on_start(
                    &mutex,
                    &desired,
                    &applied,
                    |control| async move {
                        lock(&applied_intervals).push(control.sample_interval_ms);
                        startup_applying.send(()).unwrap();
                        released.await
                    },
                    || *lock(&ready) = true,
                )
                .await
                .unwrap();
            }
        });
        applying.await.unwrap();

        let update = tokio::spawn({
            let (desired, applied) = (Arc::clone(&desired), Arc::clone(&applied));
            let applied_intervals = Arc::clone(&applied_intervals);
            async move {
                let _permit = mutex.acquire().await.unwrap();
                commit_collection_control_update(
                    &desired,
                    &applied,
                    |current| CollectionControl {
                        live_subscriber_count: 1,
                        sample_interval_ms: 1_000,
                        ..current.clone()
                    },
                    |_, next| async move {
                        assert!(*lock(&ready));
                        lock(&applied_intervals).push(next.sample_interval_ms);
                        Ok::<_, ()>(())
                    },
                )
                .await
                .unwrap();
            }
        });
        tokio::task::yield_now().await;
        assert_eq!(*lock(&desired), initial);

        release_startup.send(()).unwrap();
        startup.await.unwrap();
        update.await.unwrap();

        assert_eq!(*lock(&applied_intervals), vec![5_000, 1_000]);
        assert_eq!(*lock(&applied), *lock(&desired));
    }
}

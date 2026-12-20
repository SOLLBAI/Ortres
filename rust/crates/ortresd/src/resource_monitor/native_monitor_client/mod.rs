#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/NativeMonitorClient.ts` lines 1–316 (part 1 base).

pub mod decode_monitor_event;

use std::sync::MutexGuard;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
pub const MAX_FAILURES_PER_WINDOW: i64 = 5;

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
    pub received_version: i64,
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

/// `NativeMonitorClient` service tag (methods live in the later parts of the split port).
pub struct NativeMonitorClient;

#[derive(Debug, Clone, PartialEq)]
pub struct ClientState {
    pub status: String,
    pub handle: Option<Value>,
    pub hello: Option<Value>,
    pub last_sample_at: Option<String>,
    pub last_error: Option<String>,
    pub restart_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionControl {
    pub host_power: Value,
    pub live_subscriber_count: i64,
    pub sample_interval_ms: i64,
}

pub struct PendingHistoryRequest {
    pub deferred: tokio::sync::oneshot::Sender<Result<Vec<Value>, NativeMonitorClientError>>,
    pub snapshots: Vec<Value>,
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

fn is_thermally_constrained(snapshot: &Value) -> bool {
    matches!(
        snapshot.get("thermalState").and_then(Value::as_str),
        Some("serious" | "critical")
    )
}

fn resolve_native_sample_interval_ms(snapshot: &Value, live_subscriber_count: i64) -> i64 {
    if live_subscriber_count == 0 {
        return IDLE_SAMPLE_INTERVAL_MS;
    }
    let truthy_bool = |key: &str| snapshot.get(key).and_then(Value::as_bool) == Some(true);
    let string_is_true = |key: &str| snapshot.get(key).and_then(Value::as_str) == Some("true");
    if truthy_bool("stale") || snapshot.get("source").and_then(Value::as_str) == Some("unknown") {
        return SAMPLE_INTERVAL_MS;
    }
    if truthy_bool("suspended")
        || string_is_true("locked")
        || string_is_true("lowPowerMode")
        || is_thermally_constrained(snapshot)
    {
        return CONSTRAINED_SAMPLE_INTERVAL_MS;
    }
    if string_is_true("onBattery") {
        return BATTERY_SAMPLE_INTERVAL_MS;
    }
    SAMPLE_INTERVAL_MS
}

pub fn commit_collection_control_update<E>(
    desired_state: &mut CollectionControl,
    applied_state: &mut CollectionControl,
    update: impl FnOnce(&CollectionControl) -> CollectionControl,
    apply: impl FnOnce(&CollectionControl, &CollectionControl) -> Result<(), E>,
) -> Result<(CollectionControl, CollectionControl), E> {
    let previous_desired = desired_state.clone();
    let next = update(desired_state);
    *desired_state = next.clone();
    let previous_applied = applied_state.clone();
    apply(&previous_applied, &next)?;
    *applied_state = next.clone();
    Ok((previous_desired, next))
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub fn synchronize_collection_control_on_start<E>(
    mutex: &std::sync::Mutex<()>,
    desired_state: &std::sync::Mutex<CollectionControl>,
    applied_state: &std::sync::Mutex<CollectionControl>,
    apply: impl FnOnce(&CollectionControl) -> Result<(), E>,
    mark_ready: impl FnOnce() -> Result<(), E>,
) -> Result<CollectionControl, E> {
    let _permit = lock(mutex);
    let control = lock(desired_state).clone();
    apply(&control)?;
    *lock(applied_state) = control.clone();
    mark_ready()?;
    Ok(control)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn control(live: i64, interval: i64) -> CollectionControl {
        CollectionControl {
            host_power: json!({"source": "desktop"}),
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
            received_version: 1,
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
        assert_eq!(state.handle, None);
        assert_eq!(state.restart_count, 0);
        assert_eq!(
            serde_json::to_string(&to_health(&state, 1_000)).unwrap(),
            r#"{"status":"starting","hello":null,"lastSampleAt":null,"lastError":null,"restartCount":0,"sampleIntervalMs":1000}"#
        );
    }

    #[test]
    fn picks_the_sample_interval_from_subscribers_and_host_power() {
        let normal = json!({"source": "desktop", "stale": false});
        assert_eq!(resolve_native_sample_interval_ms(&normal, 0), 0);
        assert_eq!(resolve_native_sample_interval_ms(&normal, 2), 1_000);
        assert_eq!(
            resolve_native_sample_interval_ms(&json!({"source": "unknown"}), 1),
            1_000
        );
        assert_eq!(
            resolve_native_sample_interval_ms(&json!({"stale": true}), 1),
            1_000
        );
        for constrained in [
            json!({"suspended": true}),
            json!({"locked": "true"}),
            json!({"lowPowerMode": "true"}),
            json!({"thermalState": "serious"}),
            json!({"thermalState": "critical"}),
        ] {
            assert_eq!(
                resolve_native_sample_interval_ms(&constrained, 1),
                15_000,
                "{constrained}"
            );
        }
        assert_eq!(
            resolve_native_sample_interval_ms(&json!({"onBattery": "true"}), 1),
            5_000
        );
    }

    #[test]
    fn commits_control_updates_and_rolls_applied_state_only_after_apply_succeeds() {
        let mut desired = control(1, 1_000);
        let mut applied = control(0, 0);
        let result = commit_collection_control_update(
            &mut desired,
            &mut applied,
            |current| CollectionControl {
                live_subscriber_count: current.live_subscriber_count + 1,
                ..current.clone()
            },
            |previous, next| {
                assert_eq!(previous.live_subscriber_count, 0);
                assert_eq!(next.live_subscriber_count, 2);
                Ok::<(), &'static str>(())
            },
        )
        .unwrap();
        assert_eq!(result.0.live_subscriber_count, 1);
        assert_eq!(result.1.live_subscriber_count, 2);
        assert_eq!(desired.live_subscriber_count, 2);
        assert_eq!(applied.live_subscriber_count, 2);

        let mut failed_applied = control(0, 0);
        let failed: Result<_, &str> = commit_collection_control_update(
            &mut desired,
            &mut failed_applied,
            |current| current.clone(),
            |_, _| Err("apply failed"),
        );
        assert_eq!(failed, Err("apply failed"));
        assert_eq!(failed_applied, control(0, 0));
    }

    #[test]
    fn synchronizes_control_under_the_mutex_and_marks_ready_last() {
        let mutex = std::sync::Mutex::new(());
        let desired = std::sync::Mutex::new(control(2, 1_000));
        let applied = std::sync::Mutex::new(control(0, 0));
        let result = synchronize_collection_control_on_start(
            &mutex,
            &desired,
            &applied,
            |control| {
                assert_eq!(control.live_subscriber_count, 2);
                Ok::<(), ()>(())
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(result.live_subscriber_count, 2);
        assert_eq!(*applied.lock().unwrap(), control(2, 1_000));

        let desired_error = std::sync::Mutex::new(control(2, 1_000));
        let applied_error = std::sync::Mutex::new(control(0, 0));
        let mut ready_called = false;
        let failed = synchronize_collection_control_on_start(
            &mutex,
            &desired_error,
            &applied_error,
            |_| Err(()),
            || {
                ready_called = true;
                Ok(())
            },
        );
        assert!(failed.is_err());
        assert!(!ready_called);
        assert_eq!(*applied_error.lock().unwrap(), control(0, 0));
    }
}

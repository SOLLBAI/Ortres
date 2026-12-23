#![allow(dead_code)]

//! `apps/server/src/resourceMonitor/NativeMonitorClient.ts` lines 317–364: event decoding,
//! command encoding, event versioning, restart backoff, failure retention and sidecar guards.

use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::{
    FAILURE_WINDOW_MS, INITIAL_RESTART_DELAY, MAX_RESTART_DELAY, NativeMonitorClientError,
};
use crate::resource_monitor::model::ResourceMonitorSnapshotEvent;

pub const RESOURCE_MONITOR_PROTOCOL_VERSION: u64 = 3;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64")]
struct NonNegativeInt(u64);

impl TryFrom<u64> for NonNegativeInt {
    type Error = &'static str;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if value > MAX_SAFE_INTEGER {
            return Err("Expected a safe integer");
        }
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64")]
struct PositiveInt(u64);

impl TryFrom<u64> for PositiveInt {
    type Error = &'static str;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if value == 0 || value > MAX_SAFE_INTEGER {
            return Err("Expected a positive safe integer");
        }
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
struct TrimmedNonEmptyString(String);

impl TryFrom<String> for TrimmedNonEmptyString {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let trimmed = js_trim(&value);
        if trimmed.is_empty() {
            return Err("Expected a non-empty string");
        }
        Ok(Self(trimmed.to_owned()))
    }
}

/// A key that may be absent, though its value may not be `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceMonitorCapabilities {
    cumulative_cpu_time: bool,
    current_cpu_percent: bool,
    resident_memory: bool,
    virtual_memory: bool,
    io_bytes: bool,
    process_start_time: bool,
    process_tree: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceMonitorHelloEvent {
    version: NonNegativeInt,
    r#type: String,
    sidecar_version: TrimmedNonEmptyString,
    sidecar_pid: PositiveInt,
    platform: TrimmedNonEmptyString,
    arch: TrimmedNonEmptyString,
    capabilities: ResourceMonitorCapabilities,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceMonitorExternalProcess {
    pid: PositiveInt,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    start_time_ms: Option<NonNegativeInt>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ProcessIoSemantics {
    Storage,
    AllIo,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessSample {
    pid: PositiveInt,
    ppid: NonNegativeInt,
    start_time_ms: NonNegativeInt,
    run_time_ms: NonNegativeInt,
    name: String,
    command: String,
    status: String,
    cpu_percent: f64,
    cpu_time_ms: NonNegativeInt,
    resident_bytes: NonNegativeInt,
    virtual_bytes: NonNegativeInt,
    io_read_bytes: NonNegativeInt,
    io_write_bytes: NonNegativeInt,
    io_semantics: ProcessIoSemantics,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotEvent {
    version: NonNegativeInt,
    r#type: String,
    sequence: NonNegativeInt,
    sampled_at_unix_ms: NonNegativeInt,
    collection_duration_micros: NonNegativeInt,
    scanned_process_count: NonNegativeInt,
    retained_process_count: NonNegativeInt,
    inaccessible_process_count: NonNegativeInt,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    request_id: Option<TrimmedNonEmptyString>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    external_processes: Option<Vec<ResourceMonitorExternalProcess>>,
    processes: Vec<ProcessSample>,
}

/// The contract's `ResourceMonitorProcessTableEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResourceMonitorProcessTableEntry {
    pub pid: u64,
    pub ppid: u64,
    pub name: String,
}

#[derive(Deserialize)]
struct ProcessTableEntry {
    pid: PositiveInt,
    ppid: NonNegativeInt,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessTableEvent {
    request_id: TrimmedNonEmptyString,
    processes: Vec<ProcessTableEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryChunkEvent {
    request_id: TrimmedNonEmptyString,
    done: bool,
    snapshots: Vec<SnapshotEvent>,
}

#[derive(Deserialize)]
struct ErrorEvent {
    code: TrimmedNonEmptyString,
    message: TrimmedNonEmptyString,
    recoverable: bool,
}

/// The contract's `ResourceMonitorEvent`. `Hello` and `Snapshot` keep the event as JSON, the form
/// the health and the snapshot stream carry.
#[derive(Debug, Clone, PartialEq)]
pub enum ResourceMonitorEvent {
    Hello(Value),
    Snapshot {
        request_id: Option<String>,
        sampled_at_unix_ms: i64,
        event: Value,
    },
    ProcessTable {
        request_id: String,
        processes: Vec<ResourceMonitorProcessTableEntry>,
    },
    HistoryChunk {
        request_id: String,
        done: bool,
        snapshots: Vec<ResourceMonitorSnapshotEvent>,
    },
    Error {
        code: String,
        message: String,
        recoverable: bool,
    },
}

fn read<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn write(event: &impl Serialize) -> Result<Value, String> {
    serde_json::to_value(event).map_err(|error| error.to_string())
}

/// `decodeMonitorEvent`.
pub fn decode_monitor_event(value: Value) -> Result<ResourceMonitorEvent, String> {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if value.get("version").and_then(Value::as_u64) != Some(RESOURCE_MONITOR_PROTOCOL_VERSION) {
        return Err(format!(
            "Expected resource monitor protocol version {RESOURCE_MONITOR_PROTOCOL_VERSION}"
        ));
    }
    Ok(match kind.as_str() {
        "hello" => ResourceMonitorEvent::Hello(write(&read::<ResourceMonitorHelloEvent>(value)?)?),
        "snapshot" => {
            let event = read::<SnapshotEvent>(value)?;
            ResourceMonitorEvent::Snapshot {
                request_id: event.request_id.as_ref().map(|id| id.0.clone()),
                sampled_at_unix_ms: i64::try_from(event.sampled_at_unix_ms.0)
                    .map_err(|error| error.to_string())?,
                event: write(&event)?,
            }
        }
        "processTable" => {
            let event = read::<ProcessTableEvent>(value)?;
            ResourceMonitorEvent::ProcessTable {
                request_id: event.request_id.0,
                processes: event
                    .processes
                    .into_iter()
                    .map(|entry| ResourceMonitorProcessTableEntry {
                        pid: entry.pid.0,
                        ppid: entry.ppid.0,
                        name: entry.name,
                    })
                    .collect(),
            }
        }
        "historyChunk" => {
            let event = read::<HistoryChunkEvent>(value)?;
            let snapshots = event
                .snapshots
                .iter()
                .map(|snapshot| {
                    if snapshot.version.0 != RESOURCE_MONITOR_PROTOCOL_VERSION
                        || snapshot.r#type != "snapshot"
                    {
                        return Err("Expected a resource monitor snapshot".to_owned());
                    }
                    read(write(snapshot)?)
                })
                .collect::<Result<_, _>>()?;
            ResourceMonitorEvent::HistoryChunk {
                request_id: event.request_id.0,
                done: event.done,
                snapshots,
            }
        }
        "error" => {
            let event = read::<ErrorEvent>(value)?;
            ResourceMonitorEvent::Error {
                code: event.code.0,
                message: event.message.0,
                recoverable: event.recoverable,
            }
        }
        other => return Err(format!("Unknown resource monitor event type {other:?}")),
    })
}

/// `encodeMonitorCommand`: serialize a command as the JSON line sent on stdin (without `\n`).
pub fn encode_monitor_command(command: &Value) -> Result<String, String> {
    serde_json::to_string(command).map_err(|error| error.to_string())
}

pub fn is_protocol_mismatch(error: &NativeMonitorClientError) -> bool {
    matches!(error, NativeMonitorClientError::ProtocolMismatch(_))
}

pub fn is_decode_failed(error: &NativeMonitorClientError) -> bool {
    matches!(error, NativeMonitorClientError::DecodeFailed(_))
}

pub fn is_command_failed(error: &NativeMonitorClientError) -> bool {
    matches!(error, NativeMonitorClientError::CommandFailed(_))
}

/// The `version` field when it is a JSON number.
pub fn event_version(value: &Value) -> Option<f64> {
    let object = value.as_object()?;
    object.get("version").and_then(Value::as_f64)
}

/// `Duration.min(INITIAL_RESTART_DELAY * 2 ** attempt, MAX_RESTART_DELAY)`.
pub fn restart_delay(attempt: u32) -> Duration {
    if attempt >= 5 {
        return MAX_RESTART_DELAY;
    }
    let initial_ms = INITIAL_RESTART_DELAY.as_millis() as u64;
    let max_ms = MAX_RESTART_DELAY.as_millis() as u64;
    Duration::from_millis((initial_ms << attempt).min(max_ms))
}

/// Keeps failures that happened within `FAILURE_WINDOW_MS` of `now` (inclusive).
pub fn retain_recent_native_monitor_failures(failures: &[i64], now: i64) -> Vec<i64> {
    failures
        .iter()
        .copied()
        .filter(|failed_at| now.saturating_sub(*failed_at) <= FAILURE_WINDOW_MS)
        .collect()
}

pub fn error_message(error: &NativeMonitorClientError) -> String {
    error.message()
}

pub fn can_request_native_monitor_retry(status: &str, has_handle: bool) -> bool {
    status != "healthy" && status != "starting" && !has_handle
}

pub fn can_command_native_monitor_sidecar(status: &str, has_handle: bool) -> bool {
    has_handle && (status == "healthy" || status == "degraded")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::resource_monitor::native_monitor_client::{
        NativeMonitorCommandFailed, NativeMonitorDecodeFailed, NativeMonitorProtocolMismatch,
    };

    #[test]
    fn reads_event_versions_from_objects_only() {
        assert_eq!(event_version(&json!({"version": 3})), Some(3.0));
        assert_eq!(event_version(&json!({"version": 1.5})), Some(1.5));
        assert_eq!(event_version(&json!({"version": "3"})), None);
        assert_eq!(event_version(&json!({"type": "hello"})), None);
        assert_eq!(event_version(&json!([3])), None);
        assert_eq!(event_version(&Value::Null), None);
    }

    #[test]
    fn schedules_restart_backoff_up_to_the_cap() {
        assert_eq!(restart_delay(0), Duration::from_millis(500));
        assert_eq!(restart_delay(1), Duration::from_millis(1_000));
        assert_eq!(restart_delay(2), Duration::from_millis(2_000));
        assert_eq!(restart_delay(3), Duration::from_millis(4_000));
        assert_eq!(restart_delay(4), Duration::from_millis(8_000));
        assert_eq!(restart_delay(5), Duration::from_secs(10));
        assert_eq!(restart_delay(30), Duration::from_secs(10));
    }

    #[test]
    fn retains_failures_inside_the_window_including_the_edge() {
        assert_eq!(
            retain_recent_native_monitor_failures(
                &[0, 39_999, 40_000, 40_001, 99_999, 100_000],
                100_000
            ),
            vec![40_000, 40_001, 99_999, 100_000]
        );
        assert_eq!(
            retain_recent_native_monitor_failures(&[], 100_000),
            Vec::<i64>::new()
        );
    }

    #[test]
    fn classifies_error_messages_and_guards() {
        let mismatch = NativeMonitorClientError::ProtocolMismatch(NativeMonitorProtocolMismatch {
            tag: "NativeMonitorProtocolMismatch".to_owned(),
            expected_version: 3,
            received_version: 2.into(),
        });
        let decode = NativeMonitorClientError::DecodeFailed(NativeMonitorDecodeFailed {
            tag: "NativeMonitorDecodeFailed".to_owned(),
            cause: None,
        });
        let command = NativeMonitorClientError::CommandFailed(NativeMonitorCommandFailed {
            tag: "NativeMonitorCommandFailed".to_owned(),
            operation: "configure".to_owned(),
            cause: None,
        });
        assert!(is_protocol_mismatch(&mismatch));
        assert!(!is_decode_failed(&mismatch));
        assert!(is_decode_failed(&decode));
        assert!(is_command_failed(&command));
        assert!(!is_command_failed(&decode));
        assert_eq!(
            error_message(&command),
            "Resource monitor command 'configure' failed."
        );
        assert_eq!(
            error_message(&decode),
            "Failed to decode resource monitor output."
        );
    }

    #[test]
    fn decides_when_retry_and_sidecar_commands_are_allowed() {
        for status in ["healthy", "starting"] {
            assert!(!can_request_native_monitor_retry(status, false));
        }
        assert!(!can_request_native_monitor_retry("degraded", true));
        for status in ["degraded", "unavailable", "stopped"] {
            assert!(can_request_native_monitor_retry(status, false));
        }
        for status in ["healthy", "degraded"] {
            assert!(can_command_native_monitor_sidecar(status, true));
            assert!(!can_command_native_monitor_sidecar(status, false));
        }
        for status in ["starting", "unavailable", "stopped"] {
            assert!(!can_command_native_monitor_sidecar(status, true));
        }
    }

    fn snapshot() -> Value {
        json!({
            "version": 3, "type": "snapshot", "sequence": 1, "sampledAtUnixMs": 1_000,
            "collectionDurationMicros": 300, "scannedProcessCount": 80,
            "retainedProcessCount": 1, "inaccessibleProcessCount": 0,
            "requestId": " request-1 ",
            "externalProcesses": [{"pid": 7, "startTimeMs": 100}, {"pid": 8}],
            "processes": [{
                "pid": 7, "ppid": 0, "startTimeMs": 100, "runTimeMs": 900, "name": "codex",
                "command": "codex app-server", "status": "Run", "cpuPercent": 1.5,
                "cpuTimeMs": 40, "residentBytes": 1024, "virtualBytes": 2048,
                "ioReadBytes": 1, "ioWriteBytes": 2, "ioSemantics": "all-io",
            }],
        })
    }

    #[test]
    fn decodes_every_event_the_sidecar_writes() {
        let hello = json!({
            "version": 3, "type": "hello", "sidecarVersion": "0.1.0", "sidecarPid": 42,
            "platform": "linux", "arch": "x86_64",
            "capabilities": {
                "cumulativeCpuTime": true, "currentCpuPercent": true, "residentMemory": true,
                "virtualMemory": true, "ioBytes": true, "processStartTime": true,
                "processTree": true,
            },
        });
        assert_eq!(
            decode_monitor_event(hello.clone()),
            Ok(ResourceMonitorEvent::Hello(hello))
        );

        let mut decoded = snapshot();
        decoded["requestId"] = json!("request-1");
        let mut with_unknown_key = snapshot();
        with_unknown_key["added"] = json!(true);
        assert_eq!(
            decode_monitor_event(with_unknown_key),
            Ok(ResourceMonitorEvent::Snapshot {
                request_id: Some("request-1".to_owned()),
                sampled_at_unix_ms: 1_000,
                event: decoded.clone(),
            })
        );
        assert_eq!(
            decode_monitor_event(json!({
                "version": 3, "type": "historyChunk", "requestId": "h", "done": true,
                "snapshots": [snapshot()],
            })),
            Ok(ResourceMonitorEvent::HistoryChunk {
                request_id: "h".to_owned(),
                done: true,
                snapshots: vec![serde_json::from_value(decoded).unwrap()],
            })
        );
        assert_eq!(
            decode_monitor_event(json!({
                "version": 3, "type": "processTable", "requestId": "t",
                "processes": [{"pid": 7, "ppid": 0, "name": "codex"}],
            })),
            Ok(ResourceMonitorEvent::ProcessTable {
                request_id: "t".to_owned(),
                processes: vec![ResourceMonitorProcessTableEntry {
                    pid: 7,
                    ppid: 0,
                    name: "codex".to_owned(),
                }],
            })
        );
        assert_eq!(
            decode_monitor_event(json!({
                "version": 3, "type": "error", "code": "not-configured",
                "message": "configure first", "recoverable": true,
            })),
            Ok(ResourceMonitorEvent::Error {
                code: "not-configured".to_owned(),
                message: "configure first".to_owned(),
                recoverable: true,
            })
        );
    }

    #[test]
    fn rejects_events_outside_the_contract() {
        let with = |key: &str, value: Value| {
            let mut event = snapshot();
            event[key] = value;
            event
        };
        for event in [
            json!("text"),
            json!({"version": 3}),
            json!({"version": 3, "type": "other"}),
            json!({"version": 3, "type": "hello"}),
            with("version", json!(2)),
            with("sequence", json!(-1)),
            with("sampledAtUnixMs", json!(MAX_SAFE_INTEGER + 1)),
            with("requestId", json!("  ")),
            with("requestId", Value::Null),
            with(
                "externalProcesses",
                json!([{"pid": 7, "startTimeMs": null}]),
            ),
            with("externalProcesses", json!([{"pid": 0}])),
            json!({
                "version": 3, "type": "historyChunk", "requestId": "h", "done": true,
                "snapshots": [with("type", json!("hello"))],
            }),
        ] {
            assert!(decode_monitor_event(event.clone()).is_err(), "{event}");
        }
    }

    #[test]
    fn encodes_commands_as_one_json_line() {
        let command = json!({"version": 3, "type": "setStreaming", "enabled": true});
        assert_eq!(
            encode_monitor_command(&command),
            Ok(r#"{"version":3,"type":"setStreaming","enabled":true}"#.to_owned())
        );
    }
}

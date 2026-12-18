#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/NativeMonitorClient.ts` lines 317–778:
//! monitor event decoding/encoding, error guards and small retry/status helpers.

use std::time::Duration;

use serde_json::{Map, Value};

use super::{
    FAILURE_WINDOW_MS, INITIAL_RESTART_DELAY, MAX_RESTART_DELAY, NativeMonitorClientError,
    NativeMonitorCommandFailed, NativeMonitorDecodeFailed,
};
use crate::settings_plain::js_trim;

const RESOURCE_MONITOR_PROTOCOL_VERSION: i64 = 3;

fn trimmed_non_empty(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !js_trim(text).is_empty())
}

fn positive_int(value: &Value) -> bool {
    value.as_i64().is_some_and(|number| number > 0)
        || value.as_f64().is_some_and(|number| {
            number.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&number)
        })
}

fn non_negative_int(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|number| number <= 9_007_199_254_740_991)
        || value.as_i64().is_some_and(|number| number >= 0)
        || value.as_f64().is_some_and(|number| {
            number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number)
        })
}

fn is_object_array(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_object))
}

fn decode_failed() -> NativeMonitorDecodeFailed {
    NativeMonitorDecodeFailed {
        tag: "NativeMonitorDecodeFailed".to_owned(),
        cause: Some(Value::String("SchemaError".to_owned())),
    }
}

fn version_field_is_current(object: &Map<String, Value>) -> bool {
    object.get("version").is_some_and(|version| {
        version
            .as_i64()
            .is_some_and(|value| value == RESOURCE_MONITOR_PROTOCOL_VERSION)
    })
}

fn valid_snapshot_event(object: &Map<String, Value>) -> bool {
    version_field_is_current(object)
        && object.get("type").and_then(Value::as_str) == Some("snapshot")
        && [
            "sequence",
            "sampledAtUnixMs",
            "collectionDurationMicros",
            "scannedProcessCount",
            "retainedProcessCount",
            "inaccessibleProcessCount",
        ]
        .iter()
        .all(|key| object.get(*key).is_some_and(non_negative_int))
        && object.get("requestId").is_none_or(trimmed_non_empty)
        && object.get("processes").is_some_and(Value::is_array)
}

/// `decodeMonitorEvent`: validates a `ResourceMonitorEvent` against the protocol union.
pub fn decode_monitor_event(value: &Value) -> Result<Value, NativeMonitorDecodeFailed> {
    let Some(object) = value.as_object() else {
        return Err(decode_failed());
    };
    if !version_field_is_current(object) {
        return Err(decode_failed());
    }
    let valid = match object.get("type").and_then(Value::as_str) {
        Some("hello") => {
            object.get("sidecarVersion").is_some_and(trimmed_non_empty)
                && object.get("sidecarPid").is_some_and(positive_int)
                && object.get("platform").is_some_and(trimmed_non_empty)
                && object.get("arch").is_some_and(trimmed_non_empty)
                && object.get("capabilities").is_some_and(Value::is_object)
        }
        Some("snapshot") => valid_snapshot_event(object),
        Some("processTable") => {
            object.get("requestId").is_some_and(trimmed_non_empty)
                && object.get("processes").is_some_and(is_object_array)
        }
        Some("historyChunk") => {
            object.get("requestId").is_some_and(trimmed_non_empty)
                && object.get("done").is_some_and(Value::is_boolean)
                && object
                    .get("snapshots")
                    .and_then(Value::as_array)
                    .is_some_and(|snapshots| {
                        snapshots
                            .iter()
                            .all(|snapshot| snapshot.as_object().is_some_and(valid_snapshot_event))
                    })
        }
        Some("error") => {
            object.get("code").is_some_and(trimmed_non_empty)
                && object.get("message").is_some_and(trimmed_non_empty)
                && object.get("recoverable").is_some_and(Value::is_boolean)
        }
        _ => false,
    };
    if valid {
        Ok(value.clone())
    } else {
        Err(decode_failed())
    }
}

/// `encodeMonitorCommand`: the NDJSON payload for one monitor command.
pub fn encode_monitor_command(command: &Value) -> Option<String> {
    let object = command.as_object()?;
    let command_type = object.get("type")?.as_str()?;
    if !matches!(
        command_type,
        "configure"
            | "setExternalProcesses"
            | "setSampleInterval"
            | "setStreaming"
            | "sampleNow"
            | "processTable"
            | "readHistory"
            | "shutdown"
    ) {
        return None;
    }
    serde_json::to_string(command).ok()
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

pub fn event_version(value: &Value) -> Option<f64> {
    let object = value.as_object()?;
    object.get("version").and_then(Value::as_f64)
}

pub fn restart_delay(attempt: u32) -> Duration {
    let initial_ms = INITIAL_RESTART_DELAY.as_millis() as f64;
    let max_ms = MAX_RESTART_DELAY.as_millis() as f64;
    let exponent = attempt.min(30);
    let delay_ms = (initial_ms * 2f64.powi(exponent as i32)).min(max_ms);
    Duration::from_millis(delay_ms as u64)
}

pub fn retain_recent_native_monitor_failures(failures: &[i64], now: i64) -> Vec<i64> {
    failures
        .iter()
        .copied()
        .filter(|failed_at| now - failed_at <= FAILURE_WINDOW_MS)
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

/// Error conversion used when a command cannot be encoded (`writeCommand` maps schema errors to
/// `NativeMonitorCommandFailed` with the command type as operation).
pub fn command_failed(operation: &str, cause: Value) -> NativeMonitorCommandFailed {
    NativeMonitorCommandFailed {
        tag: "NativeMonitorCommandFailed".to_owned(),
        operation: operation.to_owned(),
        cause: Some(cause),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::resource_monitor::native_monitor_client::{
        NativeMonitorProtocolMismatch, NativeMonitorRequestTimedOut,
    };

    fn snapshot() -> Value {
        json!({
            "version": 3, "type": "snapshot", "sequence": 1, "sampledAtUnixMs": 1_700_000_000_000_u64,
            "collectionDurationMicros": 120, "scannedProcessCount": 10, "retainedProcessCount": 4,
            "inaccessibleProcessCount": 0, "processes": []
        })
    }

    #[test]
    fn decodes_every_monitor_event_type() {
        for event in [
            json!({"version": 3, "type": "hello", "sidecarVersion": "1.0.0", "sidecarPid": 42, "platform": "win32", "arch": "x64", "capabilities": {}}),
            snapshot(),
            json!({"version": 3, "type": "processTable", "requestId": "req-1", "processes": [{"pid": 1, "ppid": 0, "name": "init"}]}),
            json!({"version": 3, "type": "historyChunk", "requestId": "req-2", "done": false, "snapshots": [snapshot()]}),
            json!({"version": 3, "type": "error", "code": "E", "message": "boom", "recoverable": true}),
        ] {
            assert_eq!(decode_monitor_event(&event).unwrap(), event, "{event}");
        }
    }

    #[test]
    fn rejects_wrong_versions_types_and_field_shapes() {
        let bad_events = [
            json!("hello"),
            json!({"version": 2, "type": "error", "code": "E", "message": "m", "recoverable": true}),
            json!({"version": 3, "type": "nope"}),
            json!({"version": 3, "type": "hello", "sidecarVersion": "  ", "sidecarPid": 1, "platform": "p", "arch": "a", "capabilities": {}}),
            json!({"version": 3, "type": "snapshot", "sequence": -1, "sampledAtUnixMs": 0, "collectionDurationMicros": 0, "scannedProcessCount": 0, "retainedProcessCount": 0, "inaccessibleProcessCount": 0, "processes": []}),
            json!({"version": 3, "type": "processTable", "requestId": "", "processes": []}),
            json!({"version": 3, "type": "historyChunk", "requestId": "r", "done": "no", "snapshots": []}),
        ];
        for event in bad_events {
            let error = decode_monitor_event(&event).unwrap_err();
            assert_eq!(error.tag, "NativeMonitorDecodeFailed");
            assert_eq!(error.message(), "Failed to decode resource monitor output.");
            assert_eq!(error.cause, Some(json!("SchemaError")));
        }
    }

    #[test]
    fn encodes_known_monitor_commands_only() {
        let command = json!({"version": 3, "type": "setStreaming", "enabled": true});
        assert_eq!(
            encode_monitor_command(&command).as_deref(),
            Some(r#"{"version":3,"type":"setStreaming","enabled":true}"#)
        );
        assert_eq!(encode_monitor_command(&json!({"type": "unknown"})), None);
        assert_eq!(encode_monitor_command(&json!([])), None);
    }

    #[test]
    fn guards_recognise_the_expected_error_variants() {
        let mismatch = NativeMonitorClientError::ProtocolMismatch(NativeMonitorProtocolMismatch {
            tag: "NativeMonitorProtocolMismatch".to_owned(),
            expected_version: 3,
            received_version: 2,
        });
        let command = NativeMonitorClientError::CommandFailed(command_failed(
            "sampleNow",
            json!("encode failed"),
        ));
        let request = NativeMonitorClientError::RequestTimedOut(NativeMonitorRequestTimedOut {
            tag: "NativeMonitorRequestTimedOut".to_owned(),
            operation: "sampleNow".to_owned(),
            timeout_ms: 5_000,
        });
        assert!(is_protocol_mismatch(&mismatch));
        assert!(!is_decode_failed(&mismatch));
        assert!(!is_command_failed(&mismatch));
        assert!(is_command_failed(&command));
        assert!(!is_protocol_mismatch(&request));
        assert!(!is_decode_failed(&request));
        assert!(!is_command_failed(&request));
        assert_eq!(
            error_message(&request),
            "Resource monitor 'sampleNow' request timed out after 5000ms."
        );
    }

    #[test]
    fn reads_numeric_event_versions_only() {
        assert_eq!(event_version(&json!({"version": 3})), Some(3.0));
        assert_eq!(event_version(&json!({"version": "3"})), None);
        assert_eq!(event_version(&json!({"type": "hello"})), None);
        assert_eq!(event_version(&json!(3)), None);
        assert_eq!(event_version(&Value::Null), None);
    }

    #[test]
    fn backs_off_restarts_and_keeps_only_recent_failures() {
        assert_eq!(restart_delay(0), Duration::from_millis(500));
        assert_eq!(restart_delay(1), Duration::from_millis(1_000));
        assert_eq!(restart_delay(2), Duration::from_millis(2_000));
        assert_eq!(restart_delay(10), Duration::from_secs(10));
        assert_eq!(restart_delay(100), Duration::from_secs(10));

        let failures = [1_000, 50_000, 90_000];
        assert_eq!(
            retain_recent_native_monitor_failures(&failures, 100_000),
            vec![50_000, 90_000]
        );
        assert_eq!(
            retain_recent_native_monitor_failures(&failures, 160_000),
            Vec::<i64>::new()
        );
        assert_eq!(
            retain_recent_native_monitor_failures(&[40_000], 100_000),
            vec![40_000]
        );
    }

    #[test]
    fn retry_and_command_gates_depend_on_status_and_handle() {
        assert!(!can_request_native_monitor_retry("healthy", false));
        assert!(!can_request_native_monitor_retry("starting", false));
        assert!(!can_request_native_monitor_retry("degraded", true));
        assert!(can_request_native_monitor_retry("degraded", false));
        assert!(can_request_native_monitor_retry("unavailable", false));

        assert!(can_command_native_monitor_sidecar("healthy", true));
        assert!(can_command_native_monitor_sidecar("degraded", true));
        assert!(!can_command_native_monitor_sidecar("starting", true));
        assert!(!can_command_native_monitor_sidecar("healthy", false));
    }
}

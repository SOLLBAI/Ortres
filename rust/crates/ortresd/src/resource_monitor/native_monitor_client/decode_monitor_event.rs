#![allow(dead_code)]

//! `apps/server/src/resourceMonitor/NativeMonitorClient.ts` lines 317–778: event decoding,
//! command encoding, event versioning, restart backoff, failure retention and sidecar guards.
//! The rest of `make` (lines 365–778) is the state/supervisor setup inside a function that finishes
//! in part 3 (#2257), so the function itself is listed as NOT DONE.

use std::time::Duration;

use serde_json::Value;

use super::{
    FAILURE_WINDOW_MS, INITIAL_RESTART_DELAY, MAX_RESTART_DELAY, NativeMonitorClientError,
};

const RESOURCE_MONITOR_PROTOCOL_VERSION: i64 = 3;

/// `decodeMonitorEvent`: decode a parsed NDJSON event into the resource monitor event shape.
/// Contract-generated event types are not in `ortres-types` yet, so the value is validated for the
/// event envelope and returned as JSON.
pub fn decode_monitor_event(value: &Value) -> Result<Value, String> {
    let Some(object) = value.as_object() else {
        return Err(value.to_string());
    };
    let event_type = object.get("type").and_then(Value::as_str);
    if !matches!(
        event_type,
        Some("hello" | "snapshot" | "processTable" | "historyChunk" | "error")
    ) {
        return Err(value.to_string());
    }
    if object.get("version").and_then(Value::as_i64) != Some(RESOURCE_MONITOR_PROTOCOL_VERSION) {
        return Err(value.to_string());
    }
    Ok(value.clone())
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
            received_version: 2,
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

    #[test]
    fn decodes_event_envelopes_and_encodes_commands() {
        for event_type in ["hello", "snapshot", "processTable", "historyChunk", "error"] {
            let value = json!({"version": 3, "type": event_type});
            assert_eq!(decode_monitor_event(&value), Ok(value));
        }
        assert!(decode_monitor_event(&json!({"version": 2, "type": "hello"})).is_err());
        assert!(decode_monitor_event(&json!({"version": 3, "type": "other"})).is_err());
        assert!(decode_monitor_event(&json!({"version": 3})).is_err());
        assert!(decode_monitor_event(&json!("text")).is_err());
        let command = json!({"version": 3, "type": "setStreaming", "enabled": true});
        assert_eq!(
            encode_monitor_command(&command),
            Ok(r#"{"version":3,"type":"setStreaming","enabled":true}"#.to_owned())
        );
    }
}

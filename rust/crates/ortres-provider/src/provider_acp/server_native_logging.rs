#![allow(dead_code)]
//! Port of `packages/provider-acp/src/server/nativeLogging.ts`.
//!
//! NOT PORTED: the `Effect.catchCause` branch that logs a warning on writer failure (the Rust
//! functions return `Err` and the caller logs), and writer interruption (no Effect runtime here).
//! `AcpSessionRequestLogEvent` is borrowed here because its TS declaration (`AcpSessionRuntime.ts`)
//! is not ported yet.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use ortres_shared::error_tag::cause_error_tag;

use crate::provider_core::server_native_protocol_logging::{
    structural_protocol_method, summarize_native_protocol_payload,
};

/// `AcpSessionRequestLogEvent` (fields used by `formatRequestLogPayload`). `cause` is the
/// serialized Effect `Cause`, whose `reasons` array is counted.
pub struct AcpSessionRequestLogEvent<'a> {
    pub method: &'a str,
    pub status: &'a str,
    pub payload: &'a Value,
    pub result: Option<&'a Value>,
    pub cause: Option<&'a Value>,
}

fn summary_object(summary: BTreeMap<String, Value>) -> Value {
    Value::Object(summary.into_iter().collect::<Map<String, Value>>())
}

/// `formatRequestLogPayload`
pub fn format_request_log_payload(event: &AcpSessionRequestLogEvent<'_>) -> Value {
    let mut output = Map::new();
    output.insert(
        "method".to_string(),
        Value::String(structural_protocol_method(event.method)),
    );
    output.insert(
        "status".to_string(),
        Value::String(event.status.to_string()),
    );
    output.insert(
        "request".to_string(),
        summary_object(summarize_native_protocol_payload(event.payload)),
    );
    if let Some(result) = event.result {
        output.insert(
            "result".to_string(),
            summary_object(summarize_native_protocol_payload(result)),
        );
    }
    if let Some(cause) = event.cause {
        let reason_count = cause
            .get("reasons")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        output.insert(
            "errorTag".to_string(),
            Value::String(cause_error_tag(cause)),
        );
        output.insert("reasonCount".to_string(), Value::from(reason_count as u64));
    }
    Value::Object(output)
}

/// `nativeEventLogger.write`
pub type NativeEventWrite<'a> = dyn Fn(&Value, &str) -> Result<(), String> + 'a;

/// The dependencies of `makeAcpNativeLoggerFactory`'s returned logger.
pub struct AcpNativeLogger<'a> {
    /// `input.nativeEventLogger.write(record, threadId)`; `None` when the logger is undefined.
    pub native_event_logger: Option<&'a NativeEventWrite<'a>>,
    /// `input.provider`
    pub provider: &'a str,
    /// `input.threadId`
    pub thread_id: &'a str,
    /// `DateTime.formatIso(yield* DateTime.now)`
    pub now_iso: &'a dyn Fn() -> String,
    /// `random.uuidV4()`
    pub uuid_v4: &'a dyn Fn() -> String,
}

impl AcpNativeLogger<'_> {
    /// `writeNativeAcpLog`, which `requestLogger` calls with kind `request`.
    fn write_native_acp_log(&self, kind: &str, payload: Value) -> Result<(), String> {
        let Some(write) = self.native_event_logger else {
            return Ok(());
        };
        let observed_at = (self.now_iso)();
        let record = json!({
            "observedAt": observed_at,
            "event": {
                "id": (self.uuid_v4)(),
                "kind": kind,
                "provider": self.provider,
                "createdAt": observed_at,
                "threadId": self.thread_id,
                "payload": payload,
            },
        });
        write(&record, self.thread_id)
    }

    /// `requestLogger`
    pub fn request_logger(&self, event: &AcpSessionRequestLogEvent<'_>) -> Result<(), String> {
        self.write_native_acp_log("request", format_request_log_payload(event))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;

    use pretty_assertions::assert_eq;

    use super::*;

    // TS: "records bounded request diagnostics without raw payloads"
    #[test]
    fn records_bounded_request_diagnostics_without_raw_payloads() {
        let records: RefCell<Vec<Value>> = RefCell::new(Vec::new());
        let write = |record: &Value, _thread_id: &str| -> Result<(), String> {
            records.borrow_mut().push(record.clone());
            Ok(())
        };
        let now = || "2026-01-01T00:00:00.000Z".to_string();
        let uuid = || "event-1".to_string();
        let logger = AcpNativeLogger {
            native_event_logger: Some(&write),
            provider: "cursor",
            thread_id: "thread-1",
            now_iso: &now,
            uuid_v4: &uuid,
        };
        let secret = "secret-token-value";
        let payload = json!({ "prompt": secret, "sessionId": secret });
        let cause = json!({
            "reasons": [{
                "_tag": "Fail",
                "error": { "_tag": "AcpRequestError", "message": secret, "data": { "token": secret } }
            }]
        });
        logger
            .request_logger(&AcpSessionRequestLogEvent {
                method: "session/prompt",
                status: "failed",
                payload: &payload,
                result: None,
                cause: Some(&cause),
            })
            .unwrap();
        let serialized = serde_json::to_string(&*records.borrow()).unwrap();
        assert!(!serialized.contains(secret));
        assert!(serialized.contains(r#""method":"session/prompt""#));
        assert!(serialized.contains(r#""errorTag":"AcpRequestError""#));
        assert!(serialized.contains(r#""reasonCount":1"#));
    }

    #[test]
    fn writes_nothing_without_a_native_event_logger() {
        let now = || "2026-01-01T00:00:00.000Z".to_string();
        let uuid = || "event-1".to_string();
        let logger = AcpNativeLogger {
            native_event_logger: None,
            provider: "cursor",
            thread_id: "thread-1",
            now_iso: &now,
            uuid_v4: &uuid,
        };
        let payload = json!({});
        assert_eq!(
            logger.request_logger(&AcpSessionRequestLogEvent {
                method: "session/prompt",
                status: "started",
                payload: &payload,
                result: None,
                cause: None,
            }),
            Ok(())
        );
    }
}

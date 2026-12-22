#![allow(dead_code)]
//! Port of `packages/provider-acp/src/server/nativeLogging.ts`.
//!
//! Effect interruption is Rust future cancellation: dropping the logger's future drops the writer's
//! future with it, and nothing is logged.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use ortres_shared::error_tag::cause_error_tag;

use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_acp::server_adapter::{
    AcpAdapterV2NativeLogging, AcpSessionRequestLogEvent, AcpSessionRequestStatus,
};
use crate::provider_core::server_native_protocol_logging::{
    structural_protocol_method, summarize_native_protocol_payload,
};

fn summary_object(summary: BTreeMap<String, Value>) -> Value {
    Value::Object(summary.into_iter().collect::<Map<String, Value>>())
}

fn status_name(status: AcpSessionRequestStatus) -> &'static str {
    match status {
        AcpSessionRequestStatus::Started => "started",
        AcpSessionRequestStatus::Succeeded => "succeeded",
        AcpSessionRequestStatus::Failed => "failed",
    }
}

/// `formatRequestLogPayload`
pub fn format_request_log_payload(event: &AcpSessionRequestLogEvent) -> Value {
    let mut output = Map::new();
    output.insert(
        "method".to_string(),
        Value::String(structural_protocol_method(&event.method)),
    );
    output.insert(
        "status".to_string(),
        Value::String(status_name(event.status).to_string()),
    );
    output.insert(
        "request".to_string(),
        summary_object(summarize_native_protocol_payload(&event.payload)),
    );
    if let Some(result) = &event.result {
        output.insert(
            "result".to_string(),
            summary_object(summarize_native_protocol_payload(result)),
        );
    }
    if let Some(error) = &event.cause {
        // `Cause.fail(error)`: the one reason an ACP request failure carries.
        let cause = json!({ "reasons": [{ "_tag": "Fail", "error": { "_tag": error.tag() } }] });
        output.insert(
            "errorTag".to_string(),
            Value::String(cause_error_tag(&cause)),
        );
        output.insert("reasonCount".to_string(), Value::from(1));
    }
    Value::Object(output)
}

/// `nativeEventLogger.write(record, threadId)`; `Err` is the serialized Effect `Cause`.
pub type NativeEventWrite =
    Arc<dyn Fn(Value, String) -> BoxFuture<'static, Result<(), Value>> + Send + Sync>;

/// The attributes of the writer-failure warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLogWriteWarning {
    pub error_tag: String,
    pub reason_count: usize,
    pub provider: String,
    pub thread_id: String,
}

/// The input and services of `makeAcpNativeLoggerFactory`'s returned logger.
#[derive(Clone)]
pub struct AcpNativeLogger {
    /// `None` when the logger is undefined.
    pub native_event_logger: Option<NativeEventWrite>,
    pub provider: String,
    pub thread_id: String,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
    pub uuid_v4: Arc<dyn Fn() -> String + Send + Sync>,
    /// `Effect.logWarning("Failed to write native ACP event log.", ...)`
    pub log_warning: Arc<dyn Fn(NativeLogWriteWarning) + Send + Sync>,
}

impl AcpNativeLogger {
    /// The logger with the process clock, random ids and stderr warnings.
    pub fn new(
        native_event_logger: Option<NativeEventWrite>,
        provider: String,
        thread_id: String,
    ) -> Self {
        Self {
            native_event_logger,
            provider,
            thread_id,
            now_iso: Arc::new(|| {
                let millis = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_millis());
                iso_from_epoch_ms(i64::try_from(millis).unwrap_or(i64::MAX))
            }),
            uuid_v4: Arc::new(|| uuid::Uuid::new_v4().to_string()),
            log_warning: Arc::new(|warning| {
                eprintln!(
                    "Failed to write native ACP event log. errorTag={} reasonCount={} provider={} threadId={}",
                    warning.error_tag, warning.reason_count, warning.provider, warning.thread_id
                );
            }),
        }
    }

    /// `writeNativeAcpLog`, which `requestLogger` calls with kind `request`.
    async fn write_native_acp_log(&self, kind: &str, payload: Value) {
        let Some(write) = &self.native_event_logger else {
            return;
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
        if let Err(cause) = write(record, self.thread_id.clone()).await {
            (self.log_warning)(NativeLogWriteWarning {
                error_tag: cause_error_tag(&cause),
                reason_count: cause
                    .get("reasons")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
                provider: self.provider.clone(),
                thread_id: self.thread_id.clone(),
            });
        }
    }

    /// `requestLogger`
    pub async fn request_logger(&self, event: &AcpSessionRequestLogEvent) {
        self.write_native_acp_log("request", format_request_log_payload(event))
            .await;
    }

    /// What the factory returns: `requestLogger` only, so no `protocolLogging`.
    pub fn into_native_logging(self) -> AcpAdapterV2NativeLogging {
        let logger = Arc::new(self);
        AcpAdapterV2NativeLogging {
            request_logger: Some(Arc::new(move |event: AcpSessionRequestLogEvent| {
                let logger = logger.clone();
                Box::pin(async move { logger.request_logger(&event).await })
            })),
            protocol_logging: None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use pretty_assertions::assert_eq;

    use crate::server_acp_session_router::AcpError;

    use super::*;

    fn logger(write: Option<NativeEventWrite>) -> AcpNativeLogger {
        AcpNativeLogger::new(write, "cursor".to_string(), "thread-1".to_string())
    }

    fn event(
        status: AcpSessionRequestStatus,
        payload: Value,
        cause: Option<AcpError>,
    ) -> AcpSessionRequestLogEvent {
        AcpSessionRequestLogEvent {
            method: "session/prompt".to_string(),
            status,
            payload,
            result: None,
            cause,
        }
    }

    // TS: "records bounded request diagnostics without raw payloads"
    #[tokio::test]
    async fn records_bounded_request_diagnostics_without_raw_payloads() {
        let records: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = records.clone();
        let write: NativeEventWrite = Arc::new(move |record, _thread_id| {
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(record);
            Box::pin(async { Ok(()) })
        });
        let secret = "secret-token-value";
        let mut cause = AcpError::invalid_params(secret);
        cause.data = Some(json!({ "token": secret }));
        let request_logger = logger(Some(write))
            .into_native_logging()
            .request_logger
            .expect("requestLogger");
        request_logger(event(
            AcpSessionRequestStatus::Failed,
            json!({ "prompt": secret, "sessionId": secret }),
            Some(cause),
        ))
        .await;
        let serialized =
            serde_json::to_string(&*records.lock().unwrap_or_else(PoisonError::into_inner))
                .unwrap();
        assert!(!serialized.contains(secret));
        assert!(serialized.contains(r#""method":"session/prompt""#));
        assert!(serialized.contains(r#""errorTag":"AcpRequestError""#));
        assert!(serialized.contains(r#""reasonCount":1"#));
    }

    // TS: "preserves native writer interruption"
    #[tokio::test]
    async fn preserves_native_writer_interruption() {
        let (started, writing) = tokio::sync::oneshot::channel::<()>();
        let started = Mutex::new(Some(started));
        let write: NativeEventWrite = Arc::new(move |_record, _thread_id| {
            if let Some(started) = started
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = started.send(());
            }
            Box::pin(std::future::pending())
        });
        let mut interrupted = logger(Some(write));
        interrupted.log_warning = Arc::new(|warning| panic!("interruption logged: {warning:?}"));
        let call = tokio::spawn(async move {
            interrupted
                .request_logger(&event(AcpSessionRequestStatus::Started, json!({}), None))
                .await;
        });
        writing.await.unwrap();
        call.abort();
        assert!(call.await.expect_err("interrupted").is_cancelled());
    }

    #[tokio::test]
    async fn warns_when_the_writer_fails() {
        let write: NativeEventWrite = Arc::new(|_record, _thread_id| {
            Box::pin(async { Err(json!({ "reasons": [{ "_tag": "Die" }] })) })
        });
        let warnings: Arc<Mutex<Vec<NativeLogWriteWarning>>> = Arc::default();
        let sink = warnings.clone();
        let mut failing = logger(Some(write));
        failing.log_warning = Arc::new(move |warning| {
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(warning);
        });
        failing
            .request_logger(&event(AcpSessionRequestStatus::Started, json!({}), None))
            .await;
        assert_eq!(
            *warnings.lock().unwrap_or_else(PoisonError::into_inner),
            [NativeLogWriteWarning {
                error_tag: "Die".to_string(),
                reason_count: 1,
                provider: "cursor".to_string(),
                thread_id: "thread-1".to_string(),
            }]
        );
    }
}

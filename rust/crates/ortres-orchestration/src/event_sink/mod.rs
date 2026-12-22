#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/EventSink.ts` lines 1–469 (part 1). Part 2 (942–1315) is commit_rejected_project_command_effect.rs.

//! Original part 1 continues below: port of lines 1–469.

pub mod commit_rejected_project_command_effect;
pub mod write_effect;

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSinkWriteError {
    pub event_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl EventSinkWriteError {
    pub fn message(&self) -> String {
        format!(
            "Failed to write {} orchestration V2 event(s).",
            self.event_count
        )
    }
}

impl std::fmt::Display for EventSinkWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for EventSinkWriteError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSinkStreamError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl EventSinkStreamError {
    pub fn message(&self) -> String {
        match &self.thread_id {
            None => "Failed to stream orchestration V2 events.".to_string(),
            Some(thread_id) => {
                format!("Failed to stream orchestration V2 events for thread {thread_id}.")
            }
        }
    }
}

impl std::fmt::Display for EventSinkStreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for EventSinkStreamError {}

/// `EventSinkV2Error = Schema.Union([EventSinkWriteError, EventSinkStreamError])`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EventSinkV2Error {
    Write(EventSinkWriteError),
    Stream(EventSinkStreamError),
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `ProviderBatchPublication`.
pub struct ProviderBatchPublication {
    pub publish: Vec<BoxFuture<'static, ()>>,
    /// `ProjectionStore.ProviderBatchProjection` is not ported yet; kept as JSON.
    pub projection: Value,
    /// The projection high-water mark, recorded once before the batch commits.
    pub projected_sequence: Option<u64>,
    pub event_count: u64,
}

/// `CurrentProviderBatch` Context.Reference marker (default value `undefined`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CurrentProviderBatch;

/// Projecting `provider-thread.updated` also rewrites its app thread's row.
pub fn projected_thread_ids(events: &[Value]) -> Vec<String> {
    let mut ids = Vec::new();
    for event in events {
        let thread_id = event
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let app_thread_id = (event.get("type").and_then(Value::as_str)
            == Some("provider-thread.updated"))
        .then(|| {
            event
                .get("payload")
                .and_then(|payload| payload.get("appThreadId"))
        })
        .flatten()
        .filter(|value| !value.is_null())
        .and_then(Value::as_str)
        .map(str::to_string);
        match app_thread_id {
            Some(app_thread_id) => {
                ids.push(thread_id);
                ids.push(app_thread_id);
            }
            None => ids.push(thread_id),
        }
    }
    ids
}

/// `EventSinkV2` Context.Service marker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventSinkV2;

/// The service surface in `EventSinkV2Shape`. It is declared here as a trait so later parts can
/// implement it once the missing contract/projection types and Effect streams exist; the full
/// method signatures are NOT DONE in this part (see report).
pub trait EventSinkV2Shape: Send + Sync {}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn write_error_message_matches_the_ts() {
        let error = EventSinkWriteError {
            event_count: 3,
            command_id: Some("cmd-1".to_string()),
            cause: None,
        };
        assert_eq!(
            error.message(),
            "Failed to write 3 orchestration V2 event(s)."
        );
        assert_eq!(error.to_string(), error.message());
        assert_eq!(
            EventSinkWriteError {
                event_count: 0,
                command_id: None,
                cause: None,
            }
            .message(),
            "Failed to write 0 orchestration V2 event(s)."
        );
    }

    #[test]
    fn stream_error_message_has_both_branches() {
        let without_thread = EventSinkStreamError {
            thread_id: None,
            after_sequence: Some(4.0),
            cause: None,
        };
        assert_eq!(
            without_thread.message(),
            "Failed to stream orchestration V2 events."
        );
        let with_thread = EventSinkStreamError {
            thread_id: Some("thread-1".to_string()),
            after_sequence: None,
            cause: None,
        };
        assert_eq!(
            with_thread.message(),
            "Failed to stream orchestration V2 events for thread thread-1."
        );
    }

    #[test]
    fn error_union_round_trips_through_json() {
        let write = EventSinkV2Error::Write(EventSinkWriteError {
            event_count: 1,
            command_id: None,
            cause: Some(json!("db down")),
        });
        let encoded = serde_json::to_string(&write).expect("encode write");
        assert_eq!(encoded, r#"{"eventCount":1,"cause":"db down"}"#);
        assert_eq!(
            serde_json::from_str::<EventSinkV2Error>(&encoded).expect("decode write"),
            write
        );

        let stream = EventSinkV2Error::Stream(EventSinkStreamError {
            thread_id: Some("thread-1".to_string()),
            after_sequence: Some(7.0),
            cause: None,
        });
        let encoded = serde_json::to_string(&stream).expect("encode stream");
        assert_eq!(encoded, r#"{"threadId":"thread-1","afterSequence":7.0}"#);
        assert_eq!(
            serde_json::from_str::<EventSinkV2Error>(&encoded).expect("decode stream"),
            stream
        );
    }

    #[test]
    fn projected_thread_ids_appends_changed_app_thread_ids() {
        let events = vec![
            json!({"threadId": "t1", "type": "provider-thread.updated", "payload": {"appThreadId": "a1"}}),
            json!({"threadId": "t2", "type": "provider-thread.updated", "payload": {"appThreadId": null}}),
            json!({"threadId": "t3", "type": "run.updated", "payload": {"appThreadId": "ignored"}}),
        ];
        assert_eq!(projected_thread_ids(&events), ["t1", "a1", "t2", "t3"]);
    }

    #[test]
    fn publication_and_markers_hold_their_fields() {
        let publication = ProviderBatchPublication {
            publish: Vec::new(),
            projection: json!({"providerThreads": []}),
            projected_sequence: Some(12),
            event_count: 4,
        };
        assert_eq!(publication.projected_sequence, Some(12));
        assert_eq!(publication.event_count, 4);
        assert_eq!(CurrentProviderBatch, CurrentProviderBatch);
        assert_eq!(EventSinkV2, EventSinkV2);
    }
}

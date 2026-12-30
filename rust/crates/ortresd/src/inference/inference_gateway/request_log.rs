//! `record` of `apps/server/src/persistence/InferenceRequests.ts`, and the cause of a failure from
//! `apps/server/src/inference/InferenceDiagnostics.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::Failure;
use rusqlite::{Connection, params};

use super::usage_meter::InferenceUsage;
use crate::inference::inference_admission::InferenceRequestPurpose;
use crate::inference_stops::InferenceStopReason;
use crate::owned_tables::{Caller, OwnedTables, Written, now_millis};

const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
const PRUNE_EVERY_MS: i64 = 60 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceRequestStatus {
    Completed,
    Failed,
    Cancelled,
    Rejected,
}

impl InferenceRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
        }
    }
}

/// What the gateway itself saw of a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceSignal {
    Transport,
    Cancelled,
    Watchdog(InferenceStopReason),
    Unknown,
}

/// `inferenceFailureCause`.
pub fn inference_failure_cause(signal: InferenceSignal, status: Option<u16>) -> &'static str {
    match (signal, status) {
        (InferenceSignal::Watchdog(InferenceStopReason::Loop), _) => "watchdog-loop",
        (InferenceSignal::Watchdog(InferenceStopReason::ReasoningLimit), _) => {
            "watchdog-reasoning-limit"
        }
        (InferenceSignal::Watchdog(InferenceStopReason::Idle), _) => "watchdog-idle",
        (InferenceSignal::Transport, _) => "transport",
        (InferenceSignal::Cancelled, _) => "cancelled",
        (InferenceSignal::Unknown, Some(422)) => "tool-format",
        (InferenceSignal::Unknown, Some(413)) => "context-overflow",
        (InferenceSignal::Unknown, Some(400..=499 | 501)) => "unsupported-field",
        (InferenceSignal::Unknown, _) => "unknown",
    }
}

/// Milliseconds are measured from when the gateway received the request.
#[derive(Debug, Clone)]
pub struct InferenceRequestRecord {
    pub request_id: String,
    pub server_id: String,
    pub model: String,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    /// The run that delegated this request's thread, when the thread is a delegated child.
    pub parent_run_id: Option<String>,
    pub purpose: InferenceRequestPurpose,
    pub status: InferenceRequestStatus,
    /// Set when another server served the request its credential's server could not take.
    pub fallback_from: Option<String>,
    /// Short hash of the request's static prefix (system text and tools); never the text itself.
    pub static_prefix_hash: Option<String>,
    pub received_at: i64,
    pub queue_wait_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    /// From first content to completion: the denominator of decode speed.
    pub decode_ms: Option<i64>,
    pub duration_ms: i64,
    pub usage: InferenceUsage,
    pub failure_cause: Option<&'static str>,
    pub upstream_http_status: Option<u16>,
}

/// Never fails: losing a log row must not fail the request it describes.
pub type RecordRequest =
    Arc<dyn Fn(InferenceRequestRecord) -> BoxFuture<'static, ()> + Send + Sync>;

fn purpose(purpose: InferenceRequestPurpose) -> &'static str {
    match purpose {
        InferenceRequestPurpose::Interactive => "interactive",
        InferenceRequestPurpose::Scheduled => "scheduled",
        InferenceRequestPurpose::Background => "background",
    }
}

pub fn insert(connection: &Connection, entry: &InferenceRequestRecord) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO inference_requests (
           request_id, server_id, model, thread_id, run_id, parent_run_id, purpose, status,
           fallback_from, static_prefix_hash, received_at, queue_wait_ms, ttft_ms, decode_ms,
           duration_ms, prompt_tokens, cached_prompt_tokens, completion_tokens, failure_cause,
           upstream_http_status, reasoning_tokens
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
           ?18, ?19, ?20, ?21)",
        params![
            entry.request_id,
            entry.server_id,
            entry.model,
            entry.thread_id,
            entry.run_id,
            entry.parent_run_id,
            purpose(entry.purpose),
            entry.status.as_str(),
            entry.fallback_from,
            entry.static_prefix_hash,
            entry.received_at,
            entry.queue_wait_ms,
            entry.ttft_ms,
            entry.decode_ms,
            entry.duration_ms,
            entry.usage.prompt_tokens,
            entry.usage.cached_prompt_tokens,
            entry.usage.completion_tokens,
            entry.failure_cause,
            entry.upstream_http_status,
            entry.usage.reasoning_tokens,
        ],
    )?;
    Ok(())
}

fn prune(connection: &Connection, now: i64) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM inference_requests WHERE received_at < ?1",
        [now - RETENTION_MS],
    )?;
    Ok(())
}

fn failure(error: rusqlite::Error) -> Failure {
    Failure::Die(serde_json::json!(error.to_string()))
}

/// Writes to the database of this process.
pub fn record_in(tables: Arc<OwnedTables>) -> RecordRequest {
    // The first write prunes.
    let last_pruned = Arc::new(AtomicI64::new(i64::MIN));
    Arc::new(move |entry| {
        let (tables, last_pruned) = (Arc::clone(&tables), Arc::clone(&last_pruned));
        async move {
            let now = now_millis();
            let due = now.saturating_sub(last_pruned.load(Ordering::Relaxed)) >= PRUNE_EVERY_MS;
            if due {
                last_pruned.store(now, Ordering::Relaxed);
            }
            let write = move |connection: &Connection| {
                insert(connection, &entry).map_err(failure)?;
                if due {
                    prune(connection, now).map_err(failure)?;
                }
                Ok(Written::unchanged(()))
            };
            let written = tables.write(Caller::Node, failure, write).await;
            if let Err(cause) = written {
                tracing::warn!(?cause, "could not log an inference request");
            }
        }
        .boxed()
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_the_cause_of_each_failure() {
        for (status, cause) in [
            (None, "unknown"),
            (Some(200), "unknown"),
            (Some(307), "unknown"),
            (Some(400), "unsupported-field"),
            (Some(499), "unsupported-field"),
            (Some(413), "context-overflow"),
            (Some(422), "tool-format"),
            (Some(500), "unknown"),
            (Some(501), "unsupported-field"),
        ] {
            let found = inference_failure_cause(InferenceSignal::Unknown, status);
            assert_eq!(found, cause, "{status:?}");
        }
        let stopped = InferenceSignal::Watchdog(InferenceStopReason::Idle);
        assert_eq!(inference_failure_cause(stopped, Some(422)), "watchdog-idle");
        let gone = InferenceSignal::Cancelled;
        assert_eq!(inference_failure_cause(gone, Some(422)), "cancelled");
        let unreachable = InferenceSignal::Transport;
        assert_eq!(inference_failure_cause(unreachable, None), "transport");
    }

    #[test]
    fn forgets_requests_after_thirty_days() {
        let connection = Connection::open_in_memory().unwrap();
        let table = "CREATE TABLE inference_requests (received_at INTEGER NOT NULL)";
        connection.execute(table, []).unwrap();
        for age in [RETENTION_MS + 1, RETENTION_MS] {
            let insert = "INSERT INTO inference_requests VALUES (?1)";
            connection
                .execute(insert, [RETENTION_MS * 2 - age])
                .unwrap();
        }
        prune(&connection, RETENTION_MS * 2).unwrap();
        let count = "SELECT count(*) FROM inference_requests";
        let left: i64 = connection.query_row(count, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 1);
    }
}

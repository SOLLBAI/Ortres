#![allow(dead_code)]
//! Port of `apps/server/src/provider/EventNdjsonLogger.ts` lines 612–795 (part 3).

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use ortres_shared::error_tag::error_tag;
use ortres_shared::logging::{RotatingFileSinkOptions, make_async_rotating_file_sink};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use super::summarize_provider_event::{
    DrainInput, MakeSink, RetentionInput, SinkWrite, bound_provider_event_for_logging,
    drain_pending, enforce_retention, resolve_options, summarize_provider_event,
};
use super::{
    EventNdjsonLogDirectoryError, EventNdjsonLogStore, EventNdjsonLogStoreError,
    EventNdjsonLogStoreOptions, EventNdjsonLogger, EventNdjsonStream, MAX_RECORD_CHARACTERS,
    PendingRecord, ResolvedOptions, StoreState, encode_unknown_json_string, log_warning,
    provider_log_prefix, resolve_stream_label, resolve_thread_segment,
    should_persist_provider_event,
};
use crate::resource_attribution::ResourceAttributionRecord;

pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn serialize_event(event: &Value) -> Option<String> {
    match encode_unknown_json_string(event) {
        Ok(payload) => Some(payload),
        Err(_) => {
            log_warning(
                "failed to serialize provider event log record",
                &json!({ "errorTag": "SchemaError" }),
            );
            None
        }
    }
}

struct Store {
    directory: String,
    file_prefix: String,
    options: ResolvedOptions,
    make_sink: Box<MakeSink>,
    clock: Clock,
    state: Mutex<StoreState>,
    timers: std::sync::Mutex<JoinSet<()>>,
}

impl Store {
    async fn flush(&self, timer_fired: bool, close: bool) {
        let started_at = (self.clock)();
        let mut state = self.state.lock().await;
        let result = drain_pending(
            DrainInput {
                directory: &self.directory,
                options: &self.options,
                file_prefix: &self.file_prefix,
                now: started_at,
                timer_fired,
                close,
                make_sink: self.make_sink.as_ref(),
            },
            &mut state,
        )
        .await;
        drop(state);
        for failure in &result.failures {
            log_warning(
                "provider event log write or retention failed",
                &json!({ "filePath": failure.file_path, "errorTag": error_tag(&failure.cause) }),
            );
        }
        let Some(attribution) = &self.options.attribution else {
            return;
        };
        if result.attributions.is_empty() {
            return;
        }
        let duration_ms = ((self.clock)() - started_at).max(0) as f64;
        let total_bytes: i64 = result
            .attributions
            .iter()
            .map(|entry| entry.logical_write_bytes)
            .sum();
        for entry in &result.attributions {
            attribution
                .record(ResourceAttributionRecord {
                    component: "provider-event-log".to_string(),
                    operation: format!("{}.append", entry.stream),
                    logical_read_bytes: None,
                    logical_write_bytes: Some(entry.logical_write_bytes as f64),
                    count: Some(entry.count as f64),
                    duration_ms: Some(if total_bytes == 0 {
                        0.0
                    } else {
                        (duration_ms * (entry.logical_write_bytes as f64 / total_bytes as f64))
                            .round()
                    }),
                })
                .await;
        }
    }

    fn schedule_flush(self: &Arc<Self>) {
        let store = self.clone();
        let window = Duration::from_millis(self.options.batch_window_ms.max(0) as u64);
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while timers.try_join_next().is_some() {}
        timers.spawn(async move {
            tokio::time::sleep(window).await;
            // A flush that started must finish even when the store closes its timers.
            let flush = tokio::spawn(async move { store.flush(true, false).await });
            let _ = flush.await;
        });
    }

    async fn close(&self) {
        self.flush(false, true).await;
        self.timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .abort_all();
    }

    async fn write(
        self: Arc<Self>,
        stream: EventNdjsonStream,
        event: Value,
        thread_id: Option<String>,
    ) {
        if !should_persist_provider_event(stream, &event) {
            return;
        }
        let Some(mut payload) = serialize_event(&bound_provider_event_for_logging(&event)) else {
            return;
        };
        // Escaping can expand strings beyond their input size.
        if payload.len() > MAX_RECORD_CHARACTERS {
            let Some(summary) = serialize_event(&summarize_provider_event(&event)) else {
                return;
            };
            payload = summary;
        }
        let observed_at = crate::iso::format((self.clock)() as f64).unwrap_or_default();
        let line = format!(
            "[{observed_at}] {}: {payload}\n",
            resolve_stream_label(stream)
        );
        let bytes = line.len() as i64;
        let thread_segment = resolve_thread_segment(thread_id.as_deref());
        let flush = {
            let mut state = self.state.lock().await;
            if state.closed {
                false
            } else {
                state.pending.push(PendingRecord {
                    stream,
                    thread_segment,
                    line,
                    bytes,
                });
                state.pending_bytes += bytes;
                let flush = self.options.batch_window_ms == 0
                    || state.pending.len() >= self.options.max_buffered_records
                    || state.pending_bytes >= self.options.max_buffered_bytes;
                if !flush && !state.flush_scheduled {
                    state.flush_scheduled = true;
                    self.schedule_flush();
                }
                flush
            }
        };
        if flush {
            // Records already taken from the queue must reach disk even if the caller is dropped.
            let _ = tokio::spawn(async move { self.flush(false, false).await }).await;
        }
    }
}

type Done = Pin<Box<dyn Future<Output = ()> + Send>>;

pub async fn make_event_ndjson_log_store(
    file_path: &str,
    options: EventNdjsonLogStoreOptions,
) -> Result<EventNdjsonLogStore, EventNdjsonLogStoreError> {
    let clock: Clock = Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_millis() as i64)
    });
    make_event_ndjson_log_store_with_clock(file_path, options, clock).await
}

pub(crate) async fn make_event_ndjson_log_store_with_clock(
    file_path: &str,
    options: EventNdjsonLogStoreOptions,
    clock: Clock,
) -> Result<EventNdjsonLogStore, EventNdjsonLogStoreError> {
    open_store(file_path, options, clock, Arc::new(|sink| sink)).await
}

/// Lets a test stand between the store and its files.
type WrapSink = Arc<dyn Fn(Box<dyn SinkWrite>) -> Box<dyn SinkWrite> + Send + Sync>;

async fn open_store(
    file_path: &str,
    options: EventNdjsonLogStoreOptions,
    clock: Clock,
    wrap_sink: WrapSink,
) -> Result<EventNdjsonLogStore, EventNdjsonLogStoreError> {
    let resolved = resolve_options(&options);
    let directory = match std::path::Path::new(file_path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        _ => ".".to_string(),
    };
    let file_prefix = provider_log_prefix(file_path);
    std::fs::create_dir_all(&directory).map_err(|cause| EventNdjsonLogDirectoryError {
        directory: directory.clone(),
        cause: json!({ "name": "Error", "message": cause.to_string() }),
    })?;
    let (max_bytes, max_files) = (resolved.max_bytes, resolved.max_files);
    let make_sink: Box<MakeSink> = Box::new(move |file_path| {
        let wrap_sink = wrap_sink.clone();
        Box::pin(async move {
            let sink = make_async_rotating_file_sink(RotatingFileSinkOptions {
                file_path,
                max_bytes,
                max_files,
                throw_on_error: None,
            })
            .await?;
            Ok(wrap_sink(Box::new(sink)))
        })
    });

    let initialized_at = clock();
    let initial_retention = enforce_retention(&RetentionInput {
        directory: &directory,
        max_total_bytes: resolved.max_total_bytes,
        max_age_ms: resolved.max_age_ms,
        active_file_paths: &HashSet::new(),
        file_prefix: &file_prefix,
        now: initialized_at,
    });
    for failure in &initial_retention.failures {
        log_warning(
            "provider event log retention failed",
            &json!({ "filePath": failure.file_path, "errorTag": error_tag(&failure.cause) }),
        );
    }

    let store = Arc::new(Store {
        directory,
        file_prefix,
        options: resolved,
        make_sink,
        clock,
        state: Mutex::new(StoreState {
            pending: Vec::new(),
            pending_bytes: 0,
            sinks: IndexMap::new(),
            written_since_retention: HashSet::new(),
            flush_scheduled: false,
            closed: false,
            last_retention_at: initialized_at,
        }),
        timers: std::sync::Mutex::new(JoinSet::new()),
    });

    let logger_store = store.clone();
    let logger_path = file_path.to_string();
    let logger = Arc::new(move |stream| {
        let store = logger_store.clone();
        EventNdjsonLogger {
            file_path: logger_path.clone(),
            write: Arc::new(move |event, thread_id| -> Done {
                Box::pin(store.clone().write(stream, event, thread_id))
            }),
            close: Arc::new(|| -> Done { Box::pin(async {}) }),
        }
    });
    Ok(EventNdjsonLogStore {
        file_path: file_path.to_string(),
        logger,
        close: Arc::new(move || -> Done {
            let store = store.clone();
            Box::pin(async move { store.close().await })
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    fn temp() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("events.log").to_string_lossy().into_owned();
        (dir, base)
    }

    fn log_path(base: &str, segment: &str) -> PathBuf {
        Path::new(base).with_file_name(format!("events.{segment}.log"))
    }

    fn payloads(base: &str, segment: &str) -> Vec<String> {
        std::fs::read_to_string(log_path(base, segment))
            .expect("log")
            .trim()
            .split('\n')
            .map(|line| line.splitn(3, ' ').nth(2).expect("payload").to_string())
            .collect()
    }

    async fn store(base: &str, batch_window_ms: Option<i64>) -> EventNdjsonLogStore {
        make_event_ndjson_log_store(
            base,
            EventNdjsonLogStoreOptions {
                batch_window_ms,
                ..Default::default()
            },
        )
        .await
        .expect("store")
    }

    fn now_millis() -> Clock {
        Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |now| now.as_millis() as i64)
        })
    }

    fn records(base: &str, segment: &str) -> Vec<Value> {
        payloads(base, segment)
            .iter()
            .map(|line| serde_json::from_str(line).expect("json"))
            .collect()
    }

    fn contents(base: &str, segment: &str) -> String {
        std::fs::read_to_string(log_path(base, segment)).expect("log")
    }

    #[tokio::test]
    async fn summarizes_circular_events_without_exposing_their_contents() {
        let (_dir, base) = temp();
        let store = store(&base, None).await;
        // A JSON value cannot refer to itself; nesting past the depth limit reads the same.
        let secret = "secret-circular-event-value";
        let mut circular = json!({ "secret": secret });
        for _ in 0..100 {
            circular = json!({ "secret": secret, "self": circular });
        }
        store
            .logger(EventNdjsonStream::Native)
            .write(circular, Some("thread-1".into()))
            .await;
        store.close().await;
        assert_eq!(payloads(&base, "thread-1"), [r#"{"truncated":true}"#]);
    }

    #[tokio::test]
    async fn keeps_long_thread_ids_that_share_a_prefix_in_separate_files() {
        let (dir, base) = temp();
        let prefix = "thread:delegated-task:command%3Amcp%3A00000000-0000-4000-8000-000000000000%3Adelegate-task%3A";
        let store = store(&base, Some(0)).await;
        let logger = store.logger(EventNdjsonStream::Native);
        logger
            .write(
                json!({ "id": "first" }),
                Some(format!("{prefix}review-the-diff")),
            )
            .await;
        logger
            .write(
                json!({ "id": "second" }),
                Some(format!("{prefix}write-the-tests")),
            )
            .await;
        store.close().await;
        let mut files: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .map(|entry| {
                let text = std::fs::read_to_string(entry.expect("entry").path()).expect("log");
                text.trim()
                    .splitn(3, ' ')
                    .nth(2)
                    .expect("payload")
                    .to_string()
            })
            .collect();
        files.sort();
        assert_eq!(files, [r#"{"id":"first"}"#, r#"{"id":"second"}"#]);
    }

    #[tokio::test]
    async fn keeps_shared_store_views_non_owning_when_one_adapter_closes() {
        let (_dir, base) = temp();
        let store = store(&base, Some(0)).await;
        let native = store.logger(EventNdjsonStream::Native);
        let canonical = store.logger(EventNdjsonStream::Canonical);
        let thread = || Some("thread-shared-close".to_string());
        native
            .write(json!({ "id": "before-close" }), thread())
            .await;
        native.close().await;
        canonical
            .write(
                json!({ "type": "item.completed", "id": "after-close" }),
                thread(),
            )
            .await;
        store.close().await;
        let lines: Vec<String> = contents(&base, "thread-shared-close")
            .trim()
            .split('\n')
            .map(|line| line.split_once(' ').expect("stream").1.to_string())
            .collect();
        assert_eq!(
            lines,
            [
                r#"NTIVE: {"id":"before-close"}"#,
                r#"CANON: {"type":"item.completed","id":"after-close"}"#,
            ]
        );
    }

    #[tokio::test]
    async fn does_not_strand_a_later_batch_after_an_interrupted_write() {
        let (_dir, base) = temp();
        let store = store(&base, Some(1_000)).await;
        let logger = store.logger(EventNdjsonStream::Native);
        let thread = || Some("thread-interrupted".to_string());
        let interrupted = tokio::spawn({
            let logger = logger.clone();
            let thread = thread();
            async move {
                logger
                    .write(json!({ "id": "possibly-interrupted" }), thread)
                    .await;
            }
        });
        tokio::task::yield_now().await;
        interrupted.abort();
        logger.write(json!({ "id": "accepted" }), thread()).await;
        store.close().await;
        assert!(contents(&base, "thread-interrupted").contains(r#"{"id":"accepted"}"#));
    }

    #[tokio::test]
    async fn drops_cursor_streaming_deltas_while_keeping_its_lifecycle_updates() {
        let (_dir, base) = temp();
        let cursor_update = |update: Value| {
            json!({ "provider": "cursor", "kind": "protocol", "event": {
                "direction": "incoming", "stage": "decoded",
                "payload": { "type": "interaction.update", "runId": "run-1", "update": update },
            } })
        };
        let tool_call = json!({ "type": "shell", "args": { "command": "ls" } });
        let transient = [
            json!({ "type": "text-delta", "text": "Hel" }),
            json!({ "type": "thinking-delta", "text": "Hmm" }),
            json!({ "type": "token-delta", "tokens": 3 }),
            json!({ "type": "shell-output-delta", "event": { "stdout": "a.ts\n" } }),
            json!({ "type": "partial-tool-call", "callId": "call-1", "modelCallId": "m-1",
                "toolCall": tool_call }),
            json!({ "type": "tool-call-delta", "callId": "call-1", "modelCallId": "m-1",
                "taskUpdate": { "type": "text-delta", "text": "Sub" } }),
        ]
        .map(cursor_update);
        let retained = [
            json!({ "type": "tool-call-started", "callId": "call-1", "modelCallId": "m-1",
                "toolCall": tool_call }),
            json!({ "type": "tool-call-delta", "callId": "call-1", "modelCallId": "m-1",
                "taskUpdate": { "type": "tool-call-completed", "callId": "call-2",
                    "toolCall": tool_call } }),
            json!({ "type": "tool-call-completed", "callId": "call-1", "modelCallId": "m-1",
                "toolCall": tool_call }),
            json!({ "type": "turn-ended" }),
        ]
        .map(cursor_update);
        let store = store(&base, Some(0)).await;
        let native = store.logger(EventNdjsonStream::Native);
        for event in transient.iter().chain(&retained) {
            native
                .write(event.clone(), Some("cursor-deltas".into()))
                .await;
        }
        store.close().await;
        assert_eq!(records(&base, "cursor-deltas"), retained);
    }

    #[tokio::test]
    async fn bounds_canonical_diff_snapshots_before_serializing_their_duplicate_payloads() {
        let (_dir, base) = temp();
        let diff = "diff-payload".repeat(128 * 1_024);
        let store = store(&base, Some(0)).await;
        store
            .logger(EventNdjsonStream::Canonical)
            .write(
                json!({ "type": "turn.diff.updated", "threadId": "large-diff",
                    "turnId": "native-turn",
                    "raw": { "method": "turn/diff/updated", "payload": { "diff": diff } },
                    "payload": { "unifiedDiff": diff } }),
                Some("large-diff".into()),
            )
            .await;
        store.close().await;
        assert!(contents(&base, "large-diff").len() < 2_048);
        let record = records(&base, "large-diff").remove(0);
        assert_eq!(record["type"], "turn.diff.updated");
        assert_eq!(record["threadId"], "large-diff");
        assert_eq!(record["turnId"], "native-turn");
    }

    #[tokio::test]
    async fn serializes_concurrent_first_writes_for_the_same_segment() {
        let (_dir, base) = temp();
        let store = store(&base, Some(0)).await;
        let logger = store.logger(EventNdjsonStream::Canonical);
        tokio::join!(
            logger.write(json!({ "id": "evt-concurrent-1" }), None),
            logger.write(json!({ "id": "evt-concurrent-2" }), None),
        );
        store.close().await;
        let mut lines = payloads(&base, "_global");
        lines.sort();
        assert_eq!(
            lines,
            [
                r#"{"id":"evt-concurrent-1"}"#,
                r#"{"id":"evt-concurrent-2"}"#
            ]
        );
    }

    #[tokio::test]
    async fn rotates_per_thread_files_when_max_size_is_exceeded() {
        let (dir, base) = temp();
        let store = make_event_ndjson_log_store(
            &base,
            EventNdjsonLogStoreOptions {
                max_bytes: Some(120),
                max_files: Some(2),
                batch_window_ms: Some(0),
                ..Default::default()
            },
        )
        .await
        .expect("store");
        let native = store.logger(EventNdjsonStream::Native);
        let canonical = store.logger(EventNdjsonStream::Canonical);
        for index in 0..10 {
            let logger = if index % 2 == 0 { &native } else { &canonical };
            logger
                .write(
                    json!({ "type": "session.started", "threadId": "provider-thread-rotate",
                        "id": format!("evt-{index}"), "payload": "x".repeat(40) }),
                    Some("thread-rotate".into()),
                )
                .await;
        }
        store.close().await;
        let stem = "events.thread-rotate.log";
        let files: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(files.contains(&format!("{stem}.1")));
        assert!(files.contains(&stem.to_string()) || files.contains(&format!("{stem}.2")));
        assert!(!files.contains(&format!("{stem}.3")));
    }

    struct Held {
        sink: Box<dyn SinkWrite>,
        gate: Arc<Gate>,
    }

    #[derive(Default)]
    struct Gate {
        writes: AtomicI64,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl SinkWrite for Held {
        fn write_chunk<'a>(
            &'a self,
            chunk: &'a [u8],
        ) -> Pin<
            Box<
                dyn Future<Output = Result<(), ortres_shared::logging::RotatingFileSinkError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if self.gate.writes.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.gate.started.notify_one();
                    self.gate.release.notified().await;
                }
                self.sink.write_chunk(chunk).await
            })
        }
    }

    #[tokio::test]
    async fn keeps_unrelated_work_responsive_and_drains_before_close_while_a_write_is_held() {
        let (_dir, base) = temp();
        let gate = Arc::new(Gate::default());
        let held = gate.clone();
        let store = open_store(
            &base,
            EventNdjsonLogStoreOptions {
                batch_window_ms: Some(0),
                ..Default::default()
            },
            now_millis(),
            Arc::new(move |sink| {
                Box::new(Held {
                    sink,
                    gate: held.clone(),
                })
            }),
        )
        .await
        .expect("store");
        let logger = store.logger(EventNdjsonStream::Native);
        let first = tokio::spawn(async move {
            logger
                .write(json!({ "id": "first" }), Some("held".into()))
                .await;
        });
        gate.started.notified().await;
        let closing = store.close.clone();
        let close = tokio::spawn(async move { closing().await });
        tokio::spawn(async {}).await.expect("heartbeat");
        assert!(!close.is_finished());
        gate.release.notify_one();
        first.await.expect("write");
        close.await.expect("close");
        assert!(contents(&base, "held").contains(r#"{"id":"first"}"#));
    }

    #[tokio::test]
    async fn falls_back_to_a_global_segment() {
        let (_dir, base) = temp();
        let store = store(&base, None).await;
        let logger = store.logger(EventNdjsonStream::Orchestration);
        logger.write(json!({ "id": "evt-no-thread" }), None).await;
        logger
            .write(json!({ "id": "evt-invalid-thread" }), Some("!!!".into()))
            .await;
        store.close().await;
        for line in contents(&base, "_global").trim().split('\n') {
            let (observed_at, rest) = line.split_once(' ').expect("stream");
            assert!(
                observed_at
                    .trim_matches(['[', ']'])
                    .parse::<jiff::Timestamp>()
                    .is_ok()
            );
            assert!(rest.starts_with("ORCH: "));
        }
        assert_eq!(
            payloads(&base, "_global"),
            [
                r#"{"id":"evt-no-thread"}"#,
                r#"{"id":"evt-invalid-thread"}"#
            ]
        );
    }

    #[tokio::test]
    async fn summarizes_large_histories() {
        let (_dir, base) = temp();
        let store = store(&base, None).await;
        let turns = vec![Value::Null; 10_000];
        store
            .logger(EventNdjsonStream::Native)
            .write(
                json!({ "provider": "codex", "event": { "direction": "incoming", "stage": "decoded",
                    "payload": { "id": 42, "result": { "thread": { "id": "native-thread", "turns": turns } } } } }),
                Some("large-history".into()),
            )
            .await;
        store.close().await;
        let line = payloads(&base, "large-history").remove(0);
        assert!(line.len() < 2_048);
        let record: Value = serde_json::from_str(&line).expect("json");
        let payload = &record["event"]["payload"];
        assert_eq!(payload["id"], 42);
        assert_eq!(payload["result"]["thread"]["id"], "native-thread");
        assert_eq!(payload["result"]["thread"]["turns"]["itemCount"], 10_000);
    }

    #[tokio::test]
    async fn bounds_oversized_records_while_retaining_failure_details() {
        let (_dir, base) = temp();
        let store = store(&base, None).await;
        let logger = store.logger(EventNdjsonStream::Native);
        logger
            .write(
                json!({ "method": "error", "params": { "threadId": "native-thread",
                    "turnId": "native-turn",
                    "error": { "message": "The provider is unavailable.", "code": "overloaded" },
                    "output": "x".repeat(128 * 1_024) } }),
                Some("large-error".into()),
            )
            .await;
        logger
            .write(
                json!({ "id": "escaped", "output": "\u{0}".repeat(20_000) }),
                Some("large-error".into()),
            )
            .await;
        store.close().await;
        let records: Vec<Value> = payloads(&base, "large-error")
            .iter()
            .map(|line| serde_json::from_str(line).expect("json"))
            .collect();
        assert!(contents(&base, "large-error").len() < 64 * 1_024);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["params"]["threadId"], "native-thread");
        assert_eq!(records[0]["params"]["turnId"], "native-turn");
        assert_eq!(
            records[0]["params"]["error"]["message"],
            "The provider is unavailable."
        );
        assert_eq!(records[0]["params"]["error"]["code"], "overloaded");
        assert_eq!(records[1]["id"], "escaped");
    }

    #[tokio::test]
    async fn retires_a_thread_log_once_a_retention_interval_passes_without_writes() {
        let (_dir, base) = temp();
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64;
        let now = Arc::new(AtomicI64::new(start));
        let clock_now = now.clone();
        let store = make_event_ndjson_log_store_with_clock(
            &base,
            EventNdjsonLogStoreOptions {
                batch_window_ms: Some(0),
                ..Default::default()
            },
            Arc::new(move || clock_now.load(Ordering::SeqCst)),
        )
        .await
        .expect("store");
        let logger = store.logger(EventNdjsonStream::Native);
        let write = |id: &'static str, thread: &'static str| {
            logger.write(json!({ "id": id }), Some(thread.into()))
        };
        write("finished-first", "finished").await;
        now.fetch_add(5 * 60_000, Ordering::SeqCst);
        write("active-first", "active").await;
        let finished = log_path(&base, "finished");
        assert!(finished.exists());
        std::fs::OpenOptions::new()
            .write(true)
            .open(&finished)
            .and_then(|file| file.set_len(512 * 1024 * 1024 + 1))
            .expect("grow");
        now.fetch_add(5 * 60_000, Ordering::SeqCst);
        write("active-second", "active").await;
        assert!(!finished.exists());
        assert!(log_path(&base, "active").exists());
        write("finished-again", "finished").await;
        store.close().await;
        assert_eq!(payloads(&base, "finished"), [r#"{"id":"finished-again"}"#]);
    }
}

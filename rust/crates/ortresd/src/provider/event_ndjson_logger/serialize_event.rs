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
    DrainInput, MakeSink, RetentionInput, bound_provider_event_for_logging, drain_pending,
    enforce_retention, resolve_options, summarize_provider_event,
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
            self.flush(false, false).await;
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
        Box::pin(make_async_rotating_file_sink(RotatingFileSinkOptions {
            file_path,
            max_bytes,
            max_files,
            throw_on_error: None,
        }))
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

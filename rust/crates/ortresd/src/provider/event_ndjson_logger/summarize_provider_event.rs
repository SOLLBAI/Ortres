#![allow(dead_code)]
//! Port of `apps/server/src/provider/EventNdjsonLogger.ts` lines 310–611 (part 2).

use std::collections::HashSet;
use std::future::Future;
use std::io::Read as _;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use ortres_shared::js_text::locale_compare;
use ortres_shared::logging::RotatingFileSinkError;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{
    AsyncFileSink, AttributionSummary, DEFAULT_BATCH_WINDOW_MS, DEFAULT_MAX_AGE_MS,
    DEFAULT_MAX_BUFFERED_BYTES, DEFAULT_MAX_BUFFERED_RECORDS, DEFAULT_MAX_BYTES, DEFAULT_MAX_FILES,
    DEFAULT_MAX_TOTAL_BYTES, DEFAULT_RETENTION_CHECK_INTERVAL_MS, DrainResult,
    EventNdjsonLogStoreOptions, FileOperationFailure, MAX_RECORD_CHARACTERS, MAX_RECORD_DEPTH,
    MAX_RECORD_FIELDS, PendingRecord, ResolvedOptions, RetentionResult, SUMMARY_FIELDS, StoreState,
    provider_log_path,
};

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

struct Summarizer {
    remaining_fields: usize,
    remaining_characters: usize,
}

impl Summarizer {
    fn summarize(&mut self, value: &Value, depth: usize) -> Value {
        match value {
            Value::String(text) => {
                let length = utf16_len(text);
                if length > self.remaining_characters.min(1_024) {
                    return json!({ "omittedCharacters": length });
                }
                self.remaining_characters -= length;
                value.clone()
            }
            Value::Null | Value::Number(_) | Value::Bool(_) => value.clone(),
            Value::Array(items) => json!({ "itemCount": items.len() }),
            Value::Object(object) => {
                let mut summary = Map::new();
                summary.insert("truncated".to_string(), Value::Bool(true));
                if depth >= 6 {
                    return Value::Object(summary);
                }
                for key in SUMMARY_FIELDS {
                    if self.remaining_fields == 0 {
                        break;
                    }
                    let Some(nested) = object.get(key) else {
                        continue;
                    };
                    self.remaining_fields -= 1;
                    let nested = self.summarize(nested, depth + 1);
                    summary.insert(key.to_string(), nested);
                }
                Value::Object(summary)
            }
        }
    }
}

pub(super) fn summarize_provider_event(event: &Value) -> Value {
    Summarizer {
        remaining_fields: 128,
        remaining_characters: 8 * 1024,
    }
    .summarize(event, 0)
}

struct Fit {
    remaining_characters: i64,
    remaining_fields: i64,
}

impl Fit {
    fn entry(&mut self, key_length: usize, value: &Value, depth: usize) -> bool {
        self.remaining_fields -= 1;
        self.remaining_characters -= key_length as i64;
        self.remaining_fields >= 0 && self.remaining_characters >= 0 && self.fits(value, depth + 1)
    }

    fn fits(&mut self, value: &Value, depth: usize) -> bool {
        match value {
            Value::String(text) => {
                self.remaining_characters -= utf16_len(text) as i64;
                self.remaining_characters >= 0
            }
            Value::Array(items) => {
                depth <= MAX_RECORD_DEPTH
                    && items.len() as i64 <= self.remaining_fields
                    && items
                        .iter()
                        .enumerate()
                        .all(|(index, item)| self.entry(index.to_string().len(), item, depth))
            }
            Value::Object(object) => {
                depth <= MAX_RECORD_DEPTH
                    && object
                        .iter()
                        .all(|(key, nested)| self.entry(utf16_len(key), nested, depth))
            }
            _ => true,
        }
    }
}

pub fn bound_provider_event_for_logging(event: &Value) -> Value {
    let mut fit = Fit {
        remaining_characters: MAX_RECORD_CHARACTERS as i64,
        remaining_fields: MAX_RECORD_FIELDS as i64,
    };
    if fit.fits(event, 0) {
        event.clone()
    } else {
        summarize_provider_event(event)
    }
}

/// The `{ write }` of an async rotating file sink.
pub(crate) trait SinkWrite: Send + Sync {
    fn write_chunk<'a>(
        &'a self,
        chunk: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), RotatingFileSinkError>> + Send + 'a>>;
}

impl SinkWrite for AsyncFileSink {
    fn write_chunk<'a>(
        &'a self,
        chunk: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), RotatingFileSinkError>> + Send + 'a>> {
        Box::pin(self.write(chunk))
    }
}

pub(crate) async fn write_batched_messages(
    sink: &dyn SinkWrite,
    records: &[PendingRecord],
    max_bytes: i64,
    mut on_written: impl FnMut(&[PendingRecord]) + Send,
) -> Result<(), RotatingFileSinkError> {
    let mut start = 0;
    let mut pending_bytes = 0i64;
    let mut ranges = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if pending_bytes > 0 && pending_bytes + record.bytes > max_bytes {
            ranges.push(start..index);
            start = index;
            pending_bytes = 0;
        }
        pending_bytes += record.bytes;
        if pending_bytes >= max_bytes {
            ranges.push(start..index + 1);
            start = index + 1;
            pending_bytes = 0;
        }
    }
    if start < records.len() {
        ranges.push(start..records.len());
    }
    for range in ranges {
        let written = &records[range];
        let chunk: String = written.iter().map(|record| record.line.as_str()).collect();
        sink.write_chunk(chunk.as_bytes()).await?;
        on_written(written);
    }
    Ok(())
}

static LOG_FILE_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\.log(?:\.[0-9]+)?$").ok());
static LOG_HEADER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\[[^\]\r\n]+\] (?:NTIVE|CANON|ORCH): ").ok());

fn is_provider_log_file(
    file_path: &std::path::Path,
    file_name: &str,
    file_prefix: &str,
) -> std::io::Result<bool> {
    if !LOG_FILE_NAME
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(file_name))
    {
        return Ok(false);
    }
    if file_name.starts_with(file_prefix) {
        return Ok(true);
    }
    let mut header = [0u8; 256];
    let bytes_read = std::fs::File::open(file_path)?.read(&mut header)?;
    let header = String::from_utf8_lossy(&header[..bytes_read]);
    Ok(LOG_HEADER
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(&header)))
}

fn io_failure(file_path: &str, cause: &std::io::Error) -> FileOperationFailure {
    FileOperationFailure {
        file_path: file_path.to_string(),
        cause: json!({ "name": "Error", "message": cause.to_string() }),
    }
}

pub(crate) struct RetentionInput<'a> {
    pub directory: &'a str,
    pub max_total_bytes: i64,
    pub max_age_ms: i64,
    pub active_file_paths: &'a HashSet<String>,
    pub file_prefix: &'a str,
    pub now: i64,
}

struct LogFile {
    file_path: String,
    mtime_ms: i64,
    size: i64,
}

pub(crate) fn enforce_retention(input: &RetentionInput<'_>) -> RetentionResult {
    let mut failures = Vec::new();
    let mut files = Vec::new();
    let entries = match std::fs::read_dir(input.directory)
        .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>())
    {
        Ok(entries) => entries,
        Err(cause) => {
            return RetentionResult {
                failures: vec![io_failure(input.directory, &cause)],
            };
        }
    };
    for entry in entries {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let file_path = provider_file_path(input.directory, &name);
        let found = is_provider_log_file(&path, &name, input.file_prefix).and_then(|is_log| {
            if !is_log {
                return Ok(None);
            }
            let metadata = std::fs::metadata(&path)?;
            let mtime_ms = metadata
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_or(0, |age| age.as_millis() as i64);
            Ok(Some((mtime_ms, metadata.len() as i64)))
        });
        match found {
            Ok(Some((mtime_ms, size))) => files.push(LogFile {
                file_path,
                mtime_ms,
                size,
            }),
            Ok(None) => {}
            Err(cause) => failures.push(io_failure(&file_path, &cause)),
        }
    }

    let mut total_bytes: i64 = files.iter().map(|file| file.size).sum();
    let mut remove = |file: &LogFile, total_bytes: &mut i64| {
        if input.active_file_paths.contains(&file.file_path) {
            return false;
        }
        match std::fs::remove_file(&file.file_path) {
            Err(cause) if cause.kind() != std::io::ErrorKind::NotFound => {
                failures.push(io_failure(&file.file_path, &cause));
                false
            }
            _ => {
                *total_bytes -= file.size;
                true
            }
        }
    };
    let mut retained: Vec<&LogFile> = Vec::new();
    for file in &files {
        if input.now - file.mtime_ms <= input.max_age_ms || !remove(file, &mut total_bytes) {
            retained.push(file);
        }
    }
    retained.sort_by(|left, right| {
        left.mtime_ms
            .cmp(&right.mtime_ms)
            .then_with(|| locale_compare(&left.file_path, &right.file_path))
    });
    for file in retained {
        if total_bytes <= input.max_total_bytes {
            break;
        }
        remove(file, &mut total_bytes);
    }
    RetentionResult { failures }
}

/// `path.join(directory, name)`, spelled like `provider_log_path` so active files match.
fn provider_file_path(directory: &str, name: &str) -> String {
    std::path::Path::new(&provider_log_path(directory, "", "_"))
        .with_file_name(name)
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn resolve_options(options: &EventNdjsonLogStoreOptions) -> ResolvedOptions {
    ResolvedOptions {
        max_bytes: options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES),
        max_files: options.max_files.unwrap_or(DEFAULT_MAX_FILES),
        batch_window_ms: options.batch_window_ms.unwrap_or(DEFAULT_BATCH_WINDOW_MS),
        max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
        max_age_ms: DEFAULT_MAX_AGE_MS,
        retention_check_interval_ms: DEFAULT_RETENTION_CHECK_INTERVAL_MS,
        max_buffered_bytes: DEFAULT_MAX_BUFFERED_BYTES,
        max_buffered_records: DEFAULT_MAX_BUFFERED_RECORDS,
        attribution: options.attribution.clone(),
    }
}

pub(crate) type MakeSink = dyn Fn(
        String,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<Box<dyn SinkWrite>, Box<dyn std::error::Error + Send + Sync>>,
                > + Send,
        >,
    > + Send
    + Sync;

pub(crate) struct DrainInput<'a> {
    pub directory: &'a str,
    pub options: &'a ResolvedOptions,
    pub file_prefix: &'a str,
    pub now: i64,
    pub timer_fired: bool,
    pub close: bool,
    pub make_sink: &'a MakeSink,
}

pub(crate) async fn drain_pending(input: DrainInput<'_>, state: &mut StoreState) -> DrainResult {
    if state.closed {
        return DrainResult {
            attributions: Vec::new(),
            failures: Vec::new(),
        };
    }
    let mut written_segments = std::mem::take(&mut state.written_since_retention);
    let mut failures = Vec::new();
    let mut attribution_by_stream = IndexMap::new();
    let mut records_by_segment: IndexMap<String, Vec<PendingRecord>> = IndexMap::new();
    for record in std::mem::take(&mut state.pending) {
        records_by_segment
            .entry(record.thread_segment.clone())
            .or_default()
            .push(record);
    }

    for (thread_segment, records) in &records_by_segment {
        let file_path = provider_log_path(input.directory, input.file_prefix, thread_segment);
        if !state.sinks.contains_key(thread_segment) {
            match (input.make_sink)(file_path.clone()).await {
                Ok(sink) => {
                    state.sinks.insert(thread_segment.clone(), sink);
                }
                Err(cause) => {
                    failures.push(FileOperationFailure {
                        file_path,
                        cause: json!({ "name": "Error", "message": cause.to_string() }),
                    });
                    continue;
                }
            }
        }
        written_segments.insert(thread_segment.clone());
        let Some(sink) = state.sinks.get(thread_segment) else {
            continue;
        };
        let written = write_batched_messages(
            sink.as_ref(),
            records,
            input.options.max_bytes,
            |written_records| {
                for record in written_records {
                    let current: &mut (i64, i64) =
                        attribution_by_stream.entry(record.stream).or_default();
                    current.0 += 1;
                    current.1 += record.bytes;
                }
            },
        )
        .await;
        if let Err(cause) = written {
            state.sinks.shift_remove(thread_segment);
            failures.push(FileOperationFailure {
                file_path,
                cause: json!({ "_tag": "RotatingFileSinkError", "message": cause.message() }),
            });
        }
    }

    let retention_due =
        input.now - state.last_retention_at >= input.options.retention_check_interval_ms;
    if retention_due {
        // A sink idle for a whole retention interval reopens from disk on its next
        // write, so retention may remove its files without leaving a stale size.
        state
            .sinks
            .retain(|thread_segment, _| written_segments.contains(thread_segment));
        let active_file_paths: HashSet<String> = state
            .sinks
            .keys()
            .map(|segment| provider_log_path(input.directory, input.file_prefix, segment))
            .collect();
        failures.extend(
            enforce_retention(&RetentionInput {
                directory: input.directory,
                max_total_bytes: input.options.max_total_bytes,
                max_age_ms: input.options.max_age_ms,
                active_file_paths: &active_file_paths,
                file_prefix: input.file_prefix,
                now: input.now,
            })
            .failures,
        );
        state.last_retention_at = input.now;
    } else {
        state.written_since_retention = written_segments;
    }
    state.pending_bytes = 0;
    if input.timer_fired {
        state.flush_scheduled = false;
    }
    state.closed = input.close;

    DrainResult {
        attributions: attribution_by_stream
            .into_iter()
            .map(
                |(stream, (count, logical_write_bytes))| AttributionSummary {
                    stream,
                    count,
                    logical_write_bytes,
                },
            )
            .collect(),
        failures,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::super::EventNdjsonStream;
    use super::*;

    struct FailsSecond(Mutex<usize>);

    impl SinkWrite for FailsSecond {
        fn write_chunk<'a>(
            &'a self,
            _chunk: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<(), RotatingFileSinkError>> + Send + 'a>> {
            let mut writes = self.0.lock().expect("writes");
            *writes += 1;
            let fail = *writes == 2;
            Box::pin(async move {
                if fail {
                    Err(RotatingFileSinkError {
                        operation: "write".to_string(),
                        file_path: "test.log".to_string(),
                        cause: "simulated disk exhaustion".to_string(),
                    })
                } else {
                    Ok(())
                }
            })
        }
    }

    #[tokio::test]
    async fn attributes_batches_written_before_a_later_chunk_fails() {
        let record = |stream, line: &str| PendingRecord {
            stream,
            thread_segment: "thread".into(),
            line: line.into(),
            bytes: line.len() as i64,
        };
        let records = [
            record(EventNdjsonStream::Native, "first"),
            record(EventNdjsonStream::Canonical, "second"),
        ];
        let mut attributed = Vec::new();
        let sink = FailsSecond(Mutex::new(0));
        let result = write_batched_messages(&sink, &records, 5, |written| {
            attributed.extend_from_slice(written)
        })
        .await;
        assert!(result.is_err());
        assert_eq!(attributed, records[..1]);
    }
}

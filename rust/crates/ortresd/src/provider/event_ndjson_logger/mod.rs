#![allow(dead_code, clippy::type_complexity)]

pub mod serialize_event;
pub mod summarize_provider_event;

use std::fmt;
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::sync::Arc;

use indexmap::IndexMap;
use ortres_shared::logging::AsyncRotatingFileSink;
use ortres_store::attachment_segment::to_safe_thread_attachment_segment;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_attribution::ResourceAttribution;

const MEBIBYTE: i64 = 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const DEFAULT_MAX_BYTES: i64 = 10 * MEBIBYTE;
const DEFAULT_MAX_FILES: i64 = 10;
const DEFAULT_BATCH_WINDOW_MS: i64 = 1_000;
const DEFAULT_MAX_TOTAL_BYTES: i64 = 512 * MEBIBYTE;
const DEFAULT_MAX_AGE_MS: i64 = 14 * DAY_MS;
const DEFAULT_RETENTION_CHECK_INTERVAL_MS: i64 = 5 * 60 * 1_000;
const DEFAULT_MAX_BUFFERED_BYTES: i64 = MEBIBYTE;
const DEFAULT_MAX_BUFFERED_RECORDS: usize = 512;
const MAX_RECORD_CHARACTERS: usize = 64 * 1024;
const MAX_RECORD_FIELDS: usize = 1_024;
const MAX_RECORD_DEPTH: usize = 16;
const GLOBAL_THREAD_SEGMENT: &str = "_global";
const LOG_SCOPE: &str = "provider-observability";
const ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS: usize = 80;

const TRANSIENT_CANONICAL_EVENT_TYPES: [&str; 7] = [
    "content.delta",
    "hook.progress",
    "item.updated",
    "task.progress",
    "thread.realtime.audio.delta",
    "tool.progress",
    "turn.proposed.delta",
];
const TRANSIENT_NATIVE_METHODS: [&str; 9] = [
    "item/agentMessage/delta",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/textDelta",
    "thread/realtime/outputAudio/delta",
    "thread/realtime/transcript/delta",
    "turn/diff/updated",
];
const TRANSIENT_ACP_UPDATES: [&str; 2] = ["agent_message_chunk", "agent_thought_chunk"];
const TRANSIENT_CURSOR_UPDATES: [&str; 5] = [
    "text-delta",
    "thinking-delta",
    "token-delta",
    "shell-output-delta",
    "partial-tool-call",
];

pub(crate) const SUMMARY_FIELDS: [&str; 33] = [
    "provider",
    "protocol",
    "kind",
    "providerSessionId",
    "direction",
    "stage",
    "type",
    "subtype",
    "method",
    "id",
    "threadId",
    "turnId",
    "requestId",
    "session_id",
    "status",
    "is_error",
    "api_error_status",
    "terminal_reason",
    "stop_reason",
    "operation",
    "code",
    "willRetry",
    "message",
    "event",
    "payload",
    "params",
    "result",
    "thread",
    "turn",
    "error",
    "turns",
    "items",
    "content",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventNdjsonStream {
    Native,
    Canonical,
    Orchestration,
}

impl fmt::Display for EventNdjsonStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Native => "native",
            Self::Canonical => "canonical",
            Self::Orchestration => "orchestration",
        })
    }
}

#[derive(Clone)]
pub struct EventNdjsonLogStore {
    pub file_path: String,
    pub logger: Arc<dyn Fn(EventNdjsonStream) -> EventNdjsonLogger + Send + Sync>,
    pub close: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
}

impl EventNdjsonLogStore {
    pub fn logger(&self, stream: EventNdjsonStream) -> EventNdjsonLogger {
        (self.logger)(stream)
    }

    pub async fn close(&self) {
        (self.close)().await;
    }
}

#[derive(Clone, Default)]
pub struct EventNdjsonLogStoreOptions {
    pub max_bytes: Option<i64>,
    pub max_files: Option<i64>,
    pub batch_window_ms: Option<i64>,
    pub attribution: Option<Arc<ResourceAttribution>>,
}

#[derive(Clone)]
pub struct EventNdjsonLogger {
    pub file_path: String,
    pub write: Arc<
        dyn Fn(Value, Option<String>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
    >,
    pub close: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
}

impl EventNdjsonLogger {
    pub async fn write(&self, event: Value, thread_id: Option<String>) {
        (self.write)(event, thread_id).await;
    }

    pub async fn close(&self) {
        (self.close)().await;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventNdjsonLogDirectoryError {
    pub directory: String,
    pub cause: Value,
}

impl EventNdjsonLogDirectoryError {
    pub fn message(&self) -> String {
        format!(
            "Failed to create provider event log directory '{}'",
            self.directory
        )
    }
}

impl fmt::Display for EventNdjsonLogDirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EventNdjsonLogDirectoryError {}

pub type EventNdjsonLogStoreError = EventNdjsonLogDirectoryError;

#[derive(Clone)]
pub(crate) struct ResolvedOptions {
    pub(crate) max_bytes: i64,
    pub(crate) max_files: i64,
    pub(crate) batch_window_ms: i64,
    pub(crate) max_total_bytes: i64,
    pub(crate) max_age_ms: i64,
    pub(crate) retention_check_interval_ms: i64,
    pub(crate) max_buffered_bytes: i64,
    pub(crate) max_buffered_records: usize,
    pub(crate) attribution: Option<Arc<ResourceAttribution>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecord {
    pub stream: EventNdjsonStream,
    pub thread_segment: String,
    pub line: String,
    pub bytes: i64,
}

pub(crate) type AsyncFileSink = AsyncRotatingFileSink;

pub(crate) struct StoreState {
    pub(crate) pending: Vec<PendingRecord>,
    pub(crate) pending_bytes: i64,
    pub(crate) sinks: IndexMap<String, Box<dyn summarize_provider_event::SinkWrite>>,
    pub(crate) written_since_retention: std::collections::HashSet<String>,
    pub(crate) flush_scheduled: bool,
    pub(crate) closed: bool,
    pub(crate) last_retention_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttributionSummary {
    pub(crate) stream: EventNdjsonStream,
    pub(crate) count: i64,
    pub(crate) logical_write_bytes: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FileOperationFailure {
    pub(crate) file_path: String,
    pub(crate) cause: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RetentionResult {
    pub(crate) failures: Vec<FileOperationFailure>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DrainResult {
    pub(crate) attributions: Vec<AttributionSummary>,
    pub(crate) failures: Vec<FileOperationFailure>,
}

pub fn encode_unknown_json_string(value: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

pub(crate) fn log_warning(message: &str, context: &Value) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "[{LOG_SCOPE}] WARN {message} {context}");
}

pub(crate) fn resolve_thread_segment(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return GLOBAL_THREAD_SEGMENT.to_string();
    };
    let Some(normalized) = to_safe_thread_attachment_segment(raw) else {
        return GLOBAL_THREAD_SEGMENT.to_string();
    };
    if raw.encode_utf16().count() <= ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS {
        return normalized;
    }
    let hash = Sha256::digest(raw.as_bytes());
    let suffix = hex::encode(hash);
    format!("{normalized}-{}", &suffix[..16])
}

pub(crate) fn resolve_stream_label(stream: EventNdjsonStream) -> &'static str {
    match stream {
        EventNdjsonStream::Native => "NTIVE",
        EventNdjsonStream::Orchestration => "ORCH",
        EventNdjsonStream::Canonical => "CANON",
    }
}

pub(crate) fn provider_log_prefix(file_path: &str) -> String {
    let basename = node_basename(file_path);
    let extension = node_extname(basename);
    let stem = basename.strip_suffix(extension).unwrap_or(basename);
    format!("{stem}.")
}

pub(crate) fn provider_log_path(directory: &str, prefix: &str, thread_segment: &str) -> String {
    let file_name = format!("{prefix}{thread_segment}.log");
    let joined = if directory.is_empty() {
        file_name
    } else if ends_with_path_separator(directory) {
        format!("{directory}{file_name}")
    } else {
        format!("{directory}{}{file_name}", std::path::MAIN_SEPARATOR)
    };
    normalize_node_path(&joined)
}

/// `providerThreadLogPath`: the log file one thread writes in `provider_event_log_path`'s folder.
pub(crate) fn provider_thread_log_path(provider_event_log_path: &str, thread_id: &str) -> String {
    let directory = crate::worktrees_directory::dirname(provider_event_log_path);
    let directory = if directory == "." {
        String::new()
    } else {
        directory
    };
    provider_log_path(
        &directory,
        &provider_log_prefix(provider_event_log_path),
        &resolve_thread_segment(Some(thread_id)),
    )
}

pub fn should_persist_provider_event(stream: EventNdjsonStream, event: &Value) -> bool {
    if stream == EventNdjsonStream::Orchestration || !is_object_like(event) {
        return true;
    }

    if let Some(event_type) = get_string(event, "type")
        && TRANSIENT_CANONICAL_EVENT_TYPES.contains(&event_type)
    {
        return false;
    }
    if stream != EventNdjsonStream::Native {
        return true;
    }

    let envelope = match get(event, "event") {
        Some(nested) if is_object_like(nested) => nested,
        _ => event,
    };
    if get_string(envelope, "stage") == Some("raw") {
        return false;
    }
    let native_event = match (get_string(envelope, "stage"), get(envelope, "payload")) {
        (Some("decoded"), Some(decoded_payload)) if is_object_like(decoded_payload) => {
            decoded_payload
        }
        _ => envelope,
    };
    let method = get_string(native_event, "method");
    if let Some(method) = method
        && (TRANSIENT_NATIVE_METHODS.contains(&method)
            || method.starts_with("claude/stream_event/content_block_delta/"))
    {
        return false;
    }

    let native_type = get_string(native_event, "type");
    if native_type == Some("system")
        && get_string(native_event, "subtype") == Some("thinking_tokens")
    {
        return false;
    }
    if native_type == Some("message.part.delta") {
        return false;
    }
    if native_type == Some("stream_event")
        && let Some(stream_event) = get(native_event, "event")
        && is_object_like(stream_event)
        && get_string(stream_event, "type") == Some("content_block_delta")
    {
        return false;
    }

    if native_type == Some("interaction.update") {
        let Some(mut update) = get(native_event, "update") else {
            return true;
        };
        if !is_object_like(update) {
            return true;
        }
        if get_string(update, "type") == Some("tool-call-delta") {
            let Some(task_update) = get(update, "taskUpdate") else {
                return true;
            };
            if !is_object_like(task_update) {
                return true;
            }
            update = task_update;
        }
        return match get_string(update, "type") {
            Some(update_type) => !TRANSIENT_CURSOR_UPDATES.contains(&update_type),
            None => true,
        };
    }

    let Some(payload) = get(native_event, "payload") else {
        return true;
    };
    if !is_object_like(payload) {
        return true;
    }

    if method == Some("session/update") {
        let Some(update) = get(payload, "update") else {
            return true;
        };
        if !is_object_like(update) {
            return true;
        }
        return match get_string(update, "sessionUpdate") {
            Some(update_type) => !TRANSIENT_ACP_UPDATES.contains(&update_type),
            None => true,
        };
    }

    if native_type == Some("message.part.updated") {
        let Some(properties) = get(payload, "properties") else {
            return true;
        };
        if !is_object_like(properties) {
            return true;
        }
        let Some(part) = get(properties, "part") else {
            return true;
        };
        if !is_object_like(part) {
            return true;
        }
        match get_string(part, "type") {
            Some("text" | "reasoning") => return false,
            Some("tool") => {
                if let Some(state) = get(part, "state")
                    && is_object_like(state)
                {
                    return get_string(state, "status") != Some("running");
                }
            }
            _ => {}
        }
        return true;
    }

    true
}

fn is_object_like(value: &Value) -> bool {
    matches!(value, Value::Object(_) | Value::Array(_))
}

fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

fn get_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    get(value, key).and_then(Value::as_str)
}

#[cfg(windows)]
fn is_path_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

#[cfg(not(windows))]
fn is_path_separator(byte: u8) -> bool {
    byte == b'/'
}

fn ends_with_path_separator(value: &str) -> bool {
    value
        .as_bytes()
        .last()
        .copied()
        .is_some_and(is_path_separator)
}

#[cfg(windows)]
fn node_path_start(bytes: &[u8]) -> usize {
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        2
    } else {
        0
    }
}

#[cfg(not(windows))]
fn node_path_start(_bytes: &[u8]) -> usize {
    0
}

fn node_basename(path: &str) -> &str {
    if path.is_empty() {
        return "";
    }
    let bytes = path.as_bytes();
    let start_limit = node_path_start(bytes);
    let mut end = bytes.len();
    while end > start_limit && is_path_separator(bytes[end - 1]) {
        end -= 1;
    }
    if end <= start_limit {
        return "";
    }
    let mut start = start_limit;
    let mut index = end;
    while index > start_limit {
        if is_path_separator(bytes[index - 1]) {
            start = index;
            break;
        }
        index -= 1;
    }
    &path[start..end]
}

fn node_extname(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut start_dot = None;
    let mut start_part = 0;
    let mut end = None;
    let mut matched_slash = true;
    let mut pre_dot_state = 0i8;

    for index in (0..bytes.len()).rev() {
        let byte = bytes[index];
        if is_path_separator(byte) {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
        if byte == b'.' {
            if start_dot.is_none() {
                start_dot = Some(index);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }

    let (Some(start_dot), Some(end)) = (start_dot, end) else {
        return "";
    };
    if pre_dot_state == 0
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
    {
        return "";
    }
    &path[start_dot..end]
}

#[cfg(windows)]
fn normalize_node_path(path: &str) -> String {
    ortres_paths::normalize_win32_path(path)
}

#[cfg(not(windows))]
fn normalize_node_path(path: &str) -> String {
    ortres_paths::normalize_posix_path(path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn constants_match_source_contract() {
        assert_eq!(DEFAULT_MAX_BYTES, 10 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_FILES, 10);
        assert_eq!(DEFAULT_BATCH_WINDOW_MS, 1_000);
        assert_eq!(DEFAULT_MAX_TOTAL_BYTES, 512 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_AGE_MS, 14 * 24 * 60 * 60 * 1_000);
        assert_eq!(DEFAULT_RETENTION_CHECK_INTERVAL_MS, 5 * 60 * 1_000);
        assert_eq!(DEFAULT_MAX_BUFFERED_BYTES, 1024 * 1024);
        assert_eq!(DEFAULT_MAX_BUFFERED_RECORDS, 512);
        assert_eq!(MAX_RECORD_CHARACTERS, 64 * 1024);
        assert_eq!(MAX_RECORD_FIELDS, 1_024);
        assert_eq!(MAX_RECORD_DEPTH, 16);
        assert_eq!(GLOBAL_THREAD_SEGMENT, "_global");
        assert_eq!(LOG_SCOPE, "provider-observability");
    }

    #[test]
    fn resolves_stream_labels() {
        assert_eq!(resolve_stream_label(EventNdjsonStream::Native), "NTIVE");
        assert_eq!(resolve_stream_label(EventNdjsonStream::Canonical), "CANON");
        assert_eq!(
            resolve_stream_label(EventNdjsonStream::Orchestration),
            "ORCH"
        );
        assert_eq!(EventNdjsonStream::Native.to_string(), "native");
        assert_eq!(EventNdjsonStream::Canonical.to_string(), "canonical");
        assert_eq!(
            EventNdjsonStream::Orchestration.to_string(),
            "orchestration"
        );
    }

    #[test]
    fn resolves_thread_segments() {
        assert_eq!(resolve_thread_segment(None), "_global");
        assert_eq!(resolve_thread_segment(Some("  ")), "_global");
        assert_eq!(resolve_thread_segment(Some("Thread/ABC")), "thread-abc");

        let at_limit = "a".repeat(80);
        assert_eq!(resolve_thread_segment(Some(&at_limit)), at_limit);

        let over_limit = "a".repeat(81);
        let expected_hash = hex::encode(Sha256::digest(over_limit.as_bytes()));
        assert_eq!(
            resolve_thread_segment(Some(&over_limit)),
            format!("{}-{}", "a".repeat(80), &expected_hash[..16])
        );
    }

    #[test]
    fn resolves_thread_segment_by_utf16_length() {
        let surrogate_pair = "\u{1F600}";
        let at_limit = format!("{}{}", "a".repeat(78), surrogate_pair);
        assert_eq!(resolve_thread_segment(Some(&at_limit)), "a".repeat(78));

        let over_limit = format!("{}{}", "a".repeat(79), surrogate_pair);
        let expected_hash = hex::encode(Sha256::digest(over_limit.as_bytes()));
        assert_eq!(
            resolve_thread_segment(Some(&over_limit)),
            format!("{}-{}", "a".repeat(79), &expected_hash[..16])
        );
    }

    #[test]
    fn encodes_unknown_json_strings() {
        assert_eq!(
            encode_unknown_json_string(&json!({ "message": "hello\nworld" }))
                .as_deref()
                .ok(),
            Some("{\"message\":\"hello\\nworld\"}")
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolves_provider_log_prefixes_on_windows() {
        assert_eq!(provider_log_prefix(r"C:\logs\provider.ndjson"), "provider.");
        assert_eq!(
            provider_log_prefix(r"C:\logs\index.coffee.md"),
            "index.coffee."
        );
        assert_eq!(provider_log_prefix(r"C:\logs\.index.md"), ".index.");
        assert_eq!(provider_log_prefix(r"C:\logs\index."), "index.");
        assert_eq!(provider_log_prefix(r"C:\logs\foo..bar"), "foo..");
        assert_eq!(provider_log_prefix(r"C:\logs\dir\\"), "dir.");
        assert_eq!(provider_log_prefix("C:foo"), "foo.");
        assert_eq!(provider_log_prefix(r"\\?\C:\dir\file.txt"), "file.");
        assert_eq!(provider_log_prefix(r"\\server\share"), "share.");
    }

    #[cfg(not(windows))]
    #[test]
    fn resolves_provider_log_prefixes_on_posix() {
        assert_eq!(provider_log_prefix("/var/log/provider.ndjson"), "provider.");
        assert_eq!(
            provider_log_prefix("/var/log/index.coffee.md"),
            "index.coffee."
        );
        assert_eq!(provider_log_prefix("/var/log/.index.md"), ".index.");
        assert_eq!(provider_log_prefix("/var/log/index."), "index.");
        assert_eq!(provider_log_prefix("/var/log/foo..bar"), "foo..");
        assert_eq!(provider_log_prefix("/var/log/dir//"), "dir.");
        assert_eq!(provider_log_prefix("C:foo"), "C:foo.");
        assert_eq!(provider_log_prefix("file:///"), "file:.");
    }

    #[cfg(windows)]
    #[test]
    fn resolves_provider_log_paths_on_windows() {
        assert_eq!(
            provider_log_path(r"C:\logs", "provider.", "thread"),
            r"C:\logs\provider.thread.log"
        );
        assert_eq!(
            provider_log_path(r"C:\logs\", "provider.", "thread"),
            r"C:\logs\provider.thread.log"
        );
        assert_eq!(
            provider_log_path(r"C:\logs\a\..\b", "provider.", "thread"),
            r"C:\logs\b\provider.thread.log"
        );
        assert_eq!(
            provider_log_path("", "provider.", "thread"),
            r"provider.thread.log"
        );
        assert_eq!(
            provider_log_path("C:", "provider.", "thread"),
            r"C:\provider.thread.log"
        );
        assert_eq!(
            provider_log_path(r"\", "provider.", "thread"),
            r"\provider.thread.log"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn resolves_provider_log_paths_on_posix() {
        assert_eq!(
            provider_log_path("/tmp/logs", "provider.", "thread"),
            "/tmp/logs/provider.thread.log"
        );
        assert_eq!(
            provider_log_path("/tmp/logs/", "provider.", "thread"),
            "/tmp/logs/provider.thread.log"
        );
        assert_eq!(
            provider_log_path("/tmp/logs/a/../b", "provider.", "thread"),
            "/tmp/logs/b/provider.thread.log"
        );
        assert_eq!(
            provider_log_path("", "provider.", "thread"),
            "provider.thread.log"
        );
        assert_eq!(
            provider_log_path("/", "provider.", "thread"),
            "/provider.thread.log"
        );
        assert_eq!(
            provider_log_path("C:", "provider.", "thread"),
            "C:/provider.thread.log"
        );
    }

    #[test]
    fn keeps_orchestration_and_non_object_events() {
        assert!(should_persist_provider_event(
            EventNdjsonStream::Orchestration,
            &json!({ "type": "content.delta" })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Canonical,
            &json!("raw")
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &Value::Null
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!([1, 2])
        ));
    }

    #[test]
    fn filters_transient_canonical_events() {
        for event_type in TRANSIENT_CANONICAL_EVENT_TYPES {
            assert!(!should_persist_provider_event(
                EventNdjsonStream::Canonical,
                &json!({ "type": event_type })
            ));
        }
        assert!(should_persist_provider_event(
            EventNdjsonStream::Canonical,
            &json!({ "type": "content.complete" })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Canonical,
            &json!({ "event": { "stage": "raw" } })
        ));
    }

    #[test]
    fn filters_raw_and_decoded_native_envelopes() {
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "event": { "stage": "raw", "type": "message" } })
        ));
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "event": {
                    "stage": "decoded",
                    "payload": { "method": "item/agentMessage/delta" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "event": {
                    "stage": "decoded",
                    "payload": { "type": "message.complete" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "event": {
                    "stage": "decoded",
                    "payload": "not-an-object",
                    "type": "message.complete"
                }
            })
        ));
    }

    #[test]
    fn filters_transient_native_methods() {
        for method in TRANSIENT_NATIVE_METHODS {
            assert!(!should_persist_provider_event(
                EventNdjsonStream::Native,
                &json!({ "method": method })
            ));
        }
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "method": "claude/stream_event/content_block_delta/text" })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "method": "session/update" })
        ));
    }

    #[test]
    fn filters_transient_native_types() {
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "type": "system", "subtype": "thinking_tokens" })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "type": "system", "subtype": "init" })
        ));
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "type": "message.part.delta" })
        ));
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "stage": "decoded",
                "payload": {
                    "type": "stream_event",
                    "event": { "type": "content_block_delta" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "stage": "decoded",
                "payload": {
                    "type": "stream_event",
                    "event": { "type": "content_block_stop" }
                }
            })
        ));
    }

    #[test]
    fn filters_interaction_updates() {
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({ "type": "interaction.update", "update": "nope" })
        ));
        for update_type in TRANSIENT_CURSOR_UPDATES {
            assert!(!should_persist_provider_event(
                EventNdjsonStream::Native,
                &json!({
                    "type": "interaction.update",
                    "update": { "type": update_type }
                })
            ));
        }
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "interaction.update",
                "update": { "type": "message" }
            })
        ));
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "interaction.update",
                "update": {
                    "type": "tool-call-delta",
                    "taskUpdate": { "type": "text-delta" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "interaction.update",
                "update": {
                    "type": "tool-call-delta",
                    "taskUpdate": { "type": "message" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "interaction.update",
                "update": {
                    "type": "tool-call-delta",
                    "taskUpdate": "nope"
                }
            })
        ));
    }

    #[test]
    fn filters_acp_session_updates() {
        for update_type in TRANSIENT_ACP_UPDATES {
            assert!(!should_persist_provider_event(
                EventNdjsonStream::Native,
                &json!({
                    "method": "session/update",
                    "payload": {
                        "update": { "sessionUpdate": update_type }
                    }
                })
            ));
        }
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "method": "session/update",
                "payload": {
                    "update": { "sessionUpdate": "tool_call" }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "method": "session/update",
                "payload": { "update": "nope" }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "method": "session/update",
                "payload": { "update": { "sessionUpdate": 1 } }
            })
        ));
    }

    #[test]
    fn filters_message_part_updates() {
        for part_type in ["text", "reasoning"] {
            assert!(!should_persist_provider_event(
                EventNdjsonStream::Native,
                &json!({
                    "type": "message.part.updated",
                    "payload": {
                        "properties": { "part": { "type": part_type } }
                    }
                })
            ));
        }
        assert!(!should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "message.part.updated",
                "payload": {
                    "properties": {
                        "part": { "type": "tool", "state": { "status": "running" } }
                    }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "message.part.updated",
                "payload": {
                    "properties": {
                        "part": { "type": "tool", "state": { "status": "completed" } }
                    }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "message.part.updated",
                "payload": {
                    "properties": { "part": { "type": "tool" } }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "message.part.updated",
                "payload": {
                    "properties": { "part": { "type": "other" } }
                }
            })
        ));
        assert!(should_persist_provider_event(
            EventNdjsonStream::Native,
            &json!({
                "type": "message.part.updated",
                "payload": { "properties": "nope" }
            })
        ));
    }

    #[test]
    fn exposes_summary_fields_in_source_order() {
        assert_eq!(SUMMARY_FIELDS.len(), 33);
        assert_eq!(SUMMARY_FIELDS[0], "provider");
        assert_eq!(SUMMARY_FIELDS[6], "type");
        assert_eq!(SUMMARY_FIELDS[32], "content");
    }

    #[test]
    fn exposes_directory_error_message() {
        let error = EventNdjsonLogDirectoryError {
            directory: "/tmp/logs".to_string(),
            cause: json!("denied"),
        };
        assert_eq!(
            error.message(),
            "Failed to create provider event log directory '/tmp/logs'"
        );
        assert_eq!(error.to_string(), error.message());
    }
}

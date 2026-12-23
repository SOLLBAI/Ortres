#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/v2/OpenCode2Client.ts` (378 lines).
//!
//! Declarations: `OPENCODE_USERNAME`, `OpenCode2UnreadableTerminal`,
//! `OpenCode2UnreadableStart`, `EXECUTION_ENDS`, `isExecutionEnd`,
//! `OpenCode2SilentStreamError`, `OpenCode2StreamEvent`, `ShellJobs`,
//! `OpenCode2ImageError`, `IMAGE_MIME`, `imagePreviewMime`, `NativeImageJob`,
//! `decodeJobs`, `decodeImageJob`, `OpenCode2Api`, `OpenCode2Client`,
//! `SILENT_STREAM_TIMEOUT`, `SUBSCRIPTION_TIMEOUT`, `decodeEvent`,
//! `decodeEnvelope`, `undecodable`, `readEvents`, `basicAuthorization`,
//! `MESSAGE_LIST_URL`, `MessagePage`, `fillCompactionRecent(s)`, `make`,
//! `layer`, `paginate`. Depends on the `usageLimits` port (#2106); the
//! `@opencode/client` and `@opencode/protocol` packages are external, so the
//! client/events surface is modelled over an injected HTTP function with the
//! same request shapes, headers, timeouts, and decoders.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// OpenCode 2 accepts only HTTP Basic auth, always with this user name.
pub const OPENCODE_USERNAME: &str = "opencode";

/// `OpenCode2UnreadableTerminal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCode2UnreadableTerminal {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(rename = "executionType")]
    pub execution_type: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

/// `OpenCode2UnreadableStart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCode2UnreadableStart {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

pub const EXECUTION_ENDS: [&str; 3] = [
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
];

pub fn is_execution_end(event_type: &str) -> bool {
    EXECUTION_ENDS.contains(&event_type)
}

/// `OpenCode2SilentStreamError` (no fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2SilentStreamError;

impl std::fmt::Display for OpenCode2SilentStreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The OpenCode server stopped sending events.")
    }
}

impl std::error::Error for OpenCode2SilentStreamError {}

/// `OpenCode2StreamEvent`: a decoded protocol event or an unreadable marker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OpenCode2StreamEvent {
    Protocol(Value),
    Terminal(OpenCode2UnreadableTerminal),
    Start(OpenCode2UnreadableStart),
}

/// `ShellJobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellJobs {
    pub data: Vec<ShellJob>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellJob {
    pub kind: String,
    #[serde(rename = "shellID")]
    pub shell_id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub command: String,
    pub status: String,
}

/// `OpenCode2ImageError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2ImageError {
    pub cause: String,
}

impl OpenCode2ImageError {
    pub fn new(cause: impl Into<String>) -> Self {
        Self {
            cause: cause.into(),
        }
    }
}

impl std::fmt::Display for OpenCode2ImageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.cause)
    }
}

impl std::error::Error for OpenCode2ImageError {}

pub const IMAGE_MIME: [(&str, &str); 5] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".webp", "image/webp"),
    (".gif", "image/gif"),
];

pub fn image_preview_mime(extension: &str) -> Option<&'static str> {
    let lowered = extension.to_lowercase();
    IMAGE_MIME
        .iter()
        .find(|(suffix, _)| *suffix == lowered)
        .map(|(_, mime)| *mime)
}

/// `NativeImageJob`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeImageJob {
    pub kind: String,
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub status: String,
    pub path: String,
    pub model: String,
}

/// `decodeJobs` (`Schema.Struct({ data: Array(Unknown) })`).
pub fn decode_jobs(json: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "expected data array".to_string())?;
    Ok(data.clone())
}

/// `decodeImageJob` (`Schema.decodeUnknownOption(NativeImageJob)`).
pub fn decode_image_job(value: &Value) -> Option<NativeImageJob> {
    serde_json::from_value(value.clone()).ok()
}

// Heartbeats arrive every 10-15 seconds; longer silence means stuck, not idle.
const READ_IMAGE_TIMEOUT: Duration = Duration::from_secs(10);
pub const SILENT_STREAM_TIMEOUT: Duration = Duration::from_secs(45);
pub const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(10);

pub const MESSAGE_LIST_URL: &str = r"/\/api\/session\/[^/?#]+\/message(?:[?#]|$)/";

/// `decodeEvent` outcome: protocol event, unreadable marker, or skipped frame.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedStreamEvent {
    Protocol(Value),
    Unreadable(OpenCode2StreamEvent),
    Skipped,
}

/// `decodeEnvelope` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: Option<EnvelopeData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeData {
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// `decodeEnvelope` (`Schema.decodeUnknownOption(fromJsonString(...))`).
pub fn decode_envelope(data: &str) -> Option<EventEnvelope> {
    let value: Value = serde_json::from_str(data).ok()?;
    let object = value.as_object()?;
    let event_type = object.get("type")?.as_str()?.to_string();
    let data = match object.get("data") {
        Some(Value::Object(fields)) => {
            let session_id = fields
                .get("sessionID")
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(EnvelopeData { session_id })
        }
        _ => None,
    };
    if object
        .get("data")
        .is_some_and(|d| !d.is_object() && !d.is_null())
    {
        // `Schema.Struct({ data: optional(Struct(...)) })` rejects non-object data.
        return None;
    }
    Some(EventEnvelope { event_type, data })
}

/// `undecodable`: maps an unrecognized frame to an unreadable marker or skips it.
pub fn undecodable(data: &str) -> (DecodedStreamEvent, Option<String>) {
    let envelope = decode_envelope(data);
    let event_type = envelope
        .as_ref()
        .map(|envelope| envelope.event_type.chars().take(80).collect::<String>())
        .unwrap_or_else(|| "<unreadable>".to_string());
    let session_id = envelope
        .as_ref()
        .and_then(|envelope| envelope.data.as_ref())
        .and_then(|data| data.session_id.clone());
    if is_execution_end(&event_type)
        && let Some(session_id) = session_id
    {
        return (
            DecodedStreamEvent::Unreadable(OpenCode2StreamEvent::Terminal(
                OpenCode2UnreadableTerminal {
                    event_type: "unreadable.execution.ended".to_string(),
                    execution_type: event_type.clone(),
                    session_id,
                },
            )),
            Some(event_type),
        );
    }
    if event_type == "session.execution.started"
        && let Some(session_id) = session_id
    {
        return (
            DecodedStreamEvent::Unreadable(OpenCode2StreamEvent::Start(OpenCode2UnreadableStart {
                event_type: "unreadable.execution.started".to_string(),
                session_id,
            })),
            Some(event_type),
        );
    }
    (DecodedStreamEvent::Skipped, Some(event_type))
}

/// `decodeEvent` + `undecodable` pipeline for one SSE frame.
pub fn decode_stream_frame(
    data: &str,
    is_protocol_event: impl Fn(&Value) -> bool,
) -> DecodedStreamEvent {
    if let Ok(value) = serde_json::from_str::<Value>(data)
        && is_protocol_event(&value)
    {
        return DecodedStreamEvent::Protocol(value);
    }
    undecodable(data).0
}

/// OpenCode requires UTF-8 Basic credentials; HttpClientRequest.basicAuth uses Latin-1.
pub fn basic_authorization(password: &str) -> String {
    format!(
        "Basic {}",
        base64_encode(format!("{OPENCODE_USERNAME}:{password}").as_bytes())
    )
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(first >> 2) as usize] as char);
        out.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(third & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// `MessagePage` shape: a page whose messages stay opaque.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessagePage {
    pub data: Vec<Value>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// `decodePage` (`Schema.decodeUnknownOption(MessagePage)`).
pub fn decode_page(text: &str) -> Option<MessagePage> {
    serde_json::from_str(text).ok()
}

/// `encodePage` (`Schema.encodeSync(MessagePage)`).
pub fn encode_page(page: &MessagePage) -> Result<String, String> {
    serde_json::to_string(page).map_err(|e| e.to_string())
}

fn is_compaction_with_recent(message: &Value) -> bool {
    message.get("type").and_then(Value::as_str) == Some("compaction")
        && matches!(
            message.get("status").and_then(Value::as_str),
            Some("running") | Some("completed")
        )
}

fn legacy_metadata_recent(message: &Value) -> Option<String> {
    message
        .get("metadata")
        .and_then(|metadata| metadata.get("recent"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `fillCompactionRecent`: fills a migrated compaction's missing `recent` field.
pub fn fill_compaction_recent(message: &Value) -> Value {
    if is_compaction_with_recent(message)
        && !message
            .as_object()
            .is_some_and(|o| o.contains_key("recent"))
    {
        let recent = legacy_metadata_recent(message).unwrap_or_default();
        match message {
            Value::Object(object) => {
                let mut filled = object.clone();
                filled.insert("recent".to_string(), Value::String(recent));
                Value::Object(filled)
            }
            other => other.clone(),
        }
    } else {
        message.clone()
    }
}

/**
 * OpenCode 2.1 dropped a compaction's `recent`, which the bundled 2.0.28 schema requires.
 * Migrated pre-2.1 compactions keep it under `metadata.recent`; native 2.1 ones have none.
 * T3 never reads it, so fill the gap; every other field still validates downstream.
 */
pub fn fill_compaction_recents(page: &MessagePage) -> MessagePage {
    MessagePage {
        data: page.data.iter().map(fill_compaction_recent).collect(),
        rest: page.rest.clone(),
    }
}

pub fn is_message_list_url(url: &str) -> bool {
    // MESSAGE_LIST_URL = /\/api\/session\/[^/?#]+\/message(?:[?#]|$)/
    let Some(at) = url.find("/api/session/") else {
        return false;
    };
    let rest = &url[at + "/api/session/".len()..];
    let Some(session_end) = rest.find('/') else {
        return false;
    };
    let session = &rest[..session_end];
    if session.is_empty() || session.contains(['?', '#']) {
        return false;
    }
    let after = &rest[session_end..];
    after.starts_with("/message")
        && (after.len() == "/message".len() || after["/message".len()..].starts_with(['?', '#']))
}

/// `HttpClient.execute` equivalent injected into the client.
pub type HttpGetFn = Arc<
    dyn Fn(
            String,
            Vec<(String, String)>,
            HashMap<String, String>,
        ) -> Pin<Box<dyn Future<Output = Result<(u16, Vec<u8>), String>> + Send>>
        + Send
        + Sync,
>;

/// `OpenCode2Api` (events resolves on subscription acceptance; subscribe before work because the stream is volatile).
pub struct OpenCode2Api {
    pub base_url: String,
    pub password: String,
    http: HttpGetFn,
}

impl OpenCode2Api {
    /// `shellJobs(sessionID)`: experimental shell jobs for a session.
    pub async fn shell_jobs(&self, session_id: &str) -> Result<ShellJobs, String> {
        let params = vec![
            ("sessionID".to_string(), session_id.to_string()),
            ("kind".to_string(), "shell".to_string()),
            ("descendants".to_string(), "true".to_string()),
        ];
        let (status, bytes) = self.get("/api/experimental/job", params).await?;
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    /// `imageJobs(sessionID)`: native image jobs scoped to the session.
    pub async fn image_jobs(
        &self,
        session_id: &str,
    ) -> Result<Vec<NativeImageJob>, OpenCode2ImageError> {
        let params = vec![
            ("sessionID".to_string(), session_id.to_string()),
            ("kind".to_string(), "image".to_string()),
        ];
        let (status, bytes) = self
            .get("/api/experimental/job", params)
            .await
            .map_err(OpenCode2ImageError::new)?;
        if status != 200 {
            return Err(OpenCode2ImageError::new(format!("HTTP {status}")));
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let items = decode_jobs(&text).map_err(OpenCode2ImageError::new)?;
        Ok(items
            .iter()
            .filter_map(|item| {
                let job = decode_image_job(item)?;
                (job.session_id == session_id).then_some(job)
            })
            .collect())
    }

    /// `readImage(path, directory)`: reads a scoped preview image as a data URI.
    pub async fn read_image(
        &self,
        path: &str,
        directory: &str,
    ) -> Result<ReadImageResult, OpenCode2ImageError> {
        self.read_image_within(path, directory, READ_IMAGE_TIMEOUT)
            .await
    }

    async fn read_image_within(
        &self,
        path: &str,
        directory: &str,
        timeout: Duration,
    ) -> Result<ReadImageResult, OpenCode2ImageError> {
        tokio::time::timeout(timeout, self.read_scoped_image(path, directory))
            .await
            .map_err(|_| OpenCode2ImageError::new("Timed out reading the image"))?
    }

    async fn read_scoped_image(
        &self,
        path: &str,
        directory: &str,
    ) -> Result<ReadImageResult, OpenCode2ImageError> {
        let extension = path_extension(path);
        let Some(mime) = image_preview_mime(&extension) else {
            return Err(OpenCode2ImageError::new("Unsupported image format"));
        };
        let (location, file) = scoped_read_location(path, directory);
        let encoded = encode_uri_component(&file);
        let params = vec![("location[directory]".to_string(), location)];
        let (status, bytes) = self
            .get(&format!("/api/fs/read/{encoded}"), params)
            .await
            .map_err(OpenCode2ImageError::new)?;
        if status != 200 {
            return Err(OpenCode2ImageError::new(format!("HTTP {status}")));
        }
        if bytes.len() > PROVIDER_SEND_TURN_MAX_IMAGE_BYTES {
            return Err(OpenCode2ImageError::new("Image exceeds preview limit"));
        }
        Ok(ReadImageResult {
            uri: format!("data:{mime};base64,{}", base64_encode(&bytes)),
            mime: mime.to_string(),
        })
    }

    /// `usageLimits(directory)` is provided by the `usageLimits` port (#2106) at connect time.
    pub fn events_url(&self) -> String {
        format!("{}/api/event", self.base_url.trim_end_matches('/'))
    }

    async fn get(
        &self,
        path: &str,
        params: Vec<(String, String)>,
    ) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            basic_authorization(&self.password),
        );
        (self.http)(url, params, headers).await
    }
}

/// `readImage` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadImageResult {
    pub uri: String,
    pub mime: String,
}

/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES` from `@ortres/contracts`.
pub const PROVIDER_SEND_TURN_MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

fn path_extension(path: &str) -> String {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match file_name.rfind('.') {
        Some(at) if at > 0 => file_name[at..].to_string(),
        _ => String::new(),
    }
}

fn scoped_read_location(path: &str, directory: &str) -> (String, String) {
    // OpenCode confines reads to the requested location, including its own temp images.
    let relative = relative_path(directory, path);
    let outside = relative == ".."
        || relative.starts_with("../")
        || relative.starts_with("..\\")
        || relative.starts_with('/');
    if outside {
        (dirname_of(path), basename_of(path))
    } else {
        (directory.to_string(), relative)
    }
}

fn relative_path(base: &str, target: &str) -> String {
    // Minimal POSIX-style relative computation (both paths treated as absolute-ish).
    let base_parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    let target_parts: Vec<&str> = target.split('/').filter(|p| !p.is_empty()).collect();
    let mut common = 0;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..base_parts.len() {
        parts.push("..".to_string());
    }
    for part in &target_parts[common..] {
        parts.push((*part).to_string());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn dirname_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(at) => path[..at].to_string(),
        None => ".".to_string(),
    }
}

fn basename_of(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `OpenCode2Client` (`Context.Service`): connect.
pub struct OpenCode2Client {
    pub http: HttpGetFn,
}

impl OpenCode2Client {
    /// `make` / `layer` equivalents: build from the injected HTTP client.
    pub fn make(http: HttpGetFn) -> Self {
        Self { http }
    }

    pub fn layer(http: HttpGetFn) -> Self {
        Self::make(http)
    }

    /// `connect({ baseUrl, password })`.
    pub fn connect(&self, base_url: &str, password: &str) -> OpenCode2Api {
        OpenCode2Api {
            base_url: base_url.to_string(),
            password: password.to_string(),
            http: Arc::clone(&self.http),
        }
    }
}

/// `paginate`: cursor pages omit `order` after the first request.
pub fn paginate<Input: Clone, Item>(
    mut input: Input,
    mut list: impl FnMut(&Input) -> (Vec<Item>, Option<Input>),
) -> Vec<Item> {
    let mut out = Vec::new();
    loop {
        let (data, next) = list(&input);
        let empty = data.is_empty();
        out.extend(data);
        match next {
            None => break,
            Some(next_input) => {
                if empty {
                    break;
                }
                input = next_input;
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gives_up_on_an_image_that_never_arrives() {
        let client = OpenCode2Client::make(Arc::new(|_, _, _| Box::pin(std::future::pending())));
        let api = client.connect("http://127.0.0.1:1", "secret");
        let error = api
            .read_image_within("/p/a.png", "/p", Duration::from_millis(1))
            .await
            .expect_err("times out");
        assert_eq!(error.cause, "Timed out reading the image");
    }

    // TS: "encodes non-ASCII passwords as UTF-8"
    #[test]
    fn basic_authorization_encodes_utf8() {
        assert_eq!(basic_authorization("secret"), "Basic b3BlbmNvZGU6c2VjcmV0");
        assert_eq!(
            basic_authorization("pässwörd"),
            "Basic b3BlbmNvZGU6cMOkc3N3w7ZyZA=="
        );
        assert_eq!(OPENCODE_USERNAME, "opencode");
    }

    #[test]
    fn execution_ends_and_unreadable_frames() {
        for kind in EXECUTION_ENDS {
            assert!(is_execution_end(kind), "{kind}");
        }
        assert!(!is_execution_end("session.execution.started"));
        assert!(!is_execution_end(""));

        let (event, logged) =
            undecodable(r#"{"type":"session.execution.succeeded","data":{"sessionID":"ses_1"}}"#);
        assert_eq!(
            event,
            DecodedStreamEvent::Unreadable(OpenCode2StreamEvent::Terminal(
                OpenCode2UnreadableTerminal {
                    event_type: "unreadable.execution.ended".to_string(),
                    execution_type: "session.execution.succeeded".to_string(),
                    session_id: "ses_1".to_string(),
                },
            ))
        );
        assert_eq!(logged.as_deref(), Some("session.execution.succeeded"));

        let (started, _) =
            undecodable(r#"{"type":"session.execution.started","data":{"sessionID":"ses_2"}}"#);
        assert!(matches!(
            started,
            DecodedStreamEvent::Unreadable(OpenCode2StreamEvent::Start(_))
        ));

        let (skipped, logged) = undecodable(r#"{"type":"message.updated","data":{}}"#);
        assert_eq!(skipped, DecodedStreamEvent::Skipped);
        assert_eq!(logged.as_deref(), Some("message.updated"));

        let (garbage, logged) = undecodable("not json");
        assert_eq!(garbage, DecodedStreamEvent::Skipped);
        assert_eq!(logged.as_deref(), Some("<unreadable>"));

        // Types are truncated at 80 chars for logging.
        let long = format!(r#"{{"type":"{}","data":{{}}}}"#, "x".repeat(100));
        let (_, logged) = undecodable(&long);
        assert_eq!(logged.expect("logged").chars().count(), 80);
    }

    #[test]
    fn stream_frame_prefers_protocol_events() {
        let frame = r#"{"type":"message.updated","data":{"sessionID":"ses_1"}}"#;
        let decoded = decode_stream_frame(frame, |value| {
            value.get("type").and_then(Value::as_str) == Some("message.updated")
        });
        assert!(matches!(decoded, DecodedStreamEvent::Protocol(_)));
        let skipped = decode_stream_frame(frame, |_| false);
        assert_eq!(skipped, DecodedStreamEvent::Skipped);
    }

    #[test]
    fn image_mime_and_job_decoding() {
        assert_eq!(image_preview_mime(".png"), Some("image/png"));
        assert_eq!(image_preview_mime(".JPG"), Some("image/jpeg"));
        assert_eq!(image_preview_mime(".bmp"), None);
        let items = decode_jobs(r#"{"data":[{"kind":"image","id":"j1","sessionID":"s1","status":"completed","path":"/tmp/a.png","model":"gpt-5"}]}"#)
            .expect("jobs");
        assert_eq!(items.len(), 1);
        let job = decode_image_job(&items[0]).expect("job");
        assert_eq!(job.session_id, "s1");
        assert_eq!(
            decode_image_job(&serde_json::json!({"kind": "shell"})),
            None
        );
        assert!(decode_jobs(r#"{"other":[]}"#).is_err());
    }

    #[test]
    fn timeous_and_message_list_url() {
        assert_eq!(SILENT_STREAM_TIMEOUT, Duration::from_secs(45));
        assert_eq!(SUBSCRIPTION_TIMEOUT, Duration::from_secs(10));
        assert!(is_message_list_url(
            "https://host/api/session/ses_1/message"
        ));
        assert!(is_message_list_url(
            "https://host/api/session/ses_1/message?limit=10"
        ));
        assert!(!is_message_list_url(
            "https://host/api/session/ses_1/messages"
        ));
        assert!(!is_message_list_url("https://host/api/other/message"));
    }

    #[test]
    fn compaction_recents_are_filled_from_metadata() {
        let page = decode_page(
            r#"{"data":[{"type":"compaction","status":"completed","metadata":{"recent":"summary"}},{"type":"compaction","status":"running","metadata":{}},{"type":"text","status":"x"}],"cursor":"c1"}"#,
        )
        .expect("page");
        let filled = fill_compaction_recents(&page);
        assert_eq!(filled.data[0]["recent"], serde_json::json!("summary"));
        assert_eq!(filled.data[1]["recent"], serde_json::json!(""));
        assert!(filled.data[2].get("recent").is_none());
        assert_eq!(filled.rest["cursor"], serde_json::json!("c1"));
        let encoded = encode_page(&filled).expect("encode");
        assert!(encoded.contains("summary"));
    }

    #[test]
    fn paginate_stops_on_empty_or_missing_cursor() {
        let mut calls = 0;
        let items = paginate(0, |cursor| {
            calls += 1;
            match cursor {
                0 => (vec![1, 2], Some(2)),
                2 => (vec![3], None),
                _ => (Vec::new(), Some(99)),
            }
        });
        assert_eq!(items, [1, 2, 3]);
        assert_eq!(calls, 2);

        let items = paginate(0, |_| (Vec::<i64>::new(), Some(1)));
        assert!(items.is_empty());
    }
}

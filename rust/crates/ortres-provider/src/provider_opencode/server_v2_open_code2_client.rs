#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/v2/OpenCode2Client.ts`.
//!
//! The HTTP transport is passed in. Of the generated `@opencode/client` 2.0.28
//! only the calls that a port makes are here; the others belong to the adapter
//! and catalog ports that will make them.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::provider_core::server_usage_limits::ServerProviderUsageLimits;
use crate::provider_opencode::server_v2_open_code2_schema::{
    COMMAND_LIST_RESPONSE, DECLARED_ERRORS, MODEL_LIST_RESPONSE, OPEN_CODE_EVENT,
    PERMISSION_REPLY_PAYLOAD, PROVIDER_LIST_RESPONSE, SERVER_INFO, SESSION_CREATE_PAYLOAD,
    SESSION_CREATE_RESPONSE, SESSION_INTERRUPT_RESPONSE, SESSION_MESSAGES_RESPONSE,
    SESSION_PROMPT_PAYLOAD, SESSION_PROMPT_RESPONSE, SKILL_LIST_RESPONSE, Schema, SchemaError,
    array, literal, parse_json, required, text,
};
use crate::provider_opencode::server_v2_usage_limits::read_server_usage_limits;

#[path = "server_v2_open_code2_client/session_calls.rs"]
mod session_calls;
#[path = "server_v2_open_code2_client/session_control_calls.rs"]
mod session_control_calls;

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

const JOB_STATUS: [&str; 4] = ["running", "completed", "error", "cancelled"];

fn shell_jobs_schema() -> Schema {
    let job = Schema::Struct(vec![
        literal("kind", "shell"),
        text("shellID"),
        text("sessionID"),
        text("command"),
        required("status", Schema::Literals(&JOB_STATUS)),
    ]);
    Schema::Struct(vec![required("data", array(job))])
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
    let job: NativeImageJob = serde_json::from_value(value.clone()).ok()?;
    (job.kind == "image" && JOB_STATUS.contains(&job.status.as_str())).then_some(job)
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
    let value = parse_json(data).ok()?;
    let object = value.as_object()?;
    let event_type = object.get("type")?.as_str()?.to_string();
    let data = match object.get("data") {
        None => None,
        Some(data) => Some(EnvelopeData {
            session_id: match data.as_object()?.get("sessionID") {
                None => None,
                Some(session_id) => Some(session_id.as_str()?.to_string()),
            },
        }),
    };
    Some(EventEnvelope { event_type, data })
}

/// `type.slice(0, 80)`.
fn logged_type(event_type: &str) -> String {
    let mut units = 0;
    event_type
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= 80
        })
        .collect()
}

/// `undecodable`: maps an unrecognized frame to an unreadable marker or skips it.
pub fn undecodable(data: &str) -> (DecodedStreamEvent, Option<String>) {
    let envelope = decode_envelope(data);
    let event_type = envelope
        .as_ref()
        .map(|envelope| logged_type(&envelope.event_type))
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
pub fn decode_stream_frame(data: &str) -> DecodedStreamEvent {
    match parse_json(data).map(|value| OPEN_CODE_EVENT.decode(value)) {
        Ok(Ok(event)) => DecodedStreamEvent::Protocol(event),
        _ => undecodable(data).0,
    }
}

/// OpenCode requires UTF-8 Basic credentials; HttpClientRequest.basicAuth uses Latin-1.
pub fn basic_authorization(password: &str) -> String {
    format!(
        "Basic {}",
        base64_encode(format!("{OPENCODE_USERNAME}:{password}").as_bytes())
    )
}

pub(super) fn base64_encode(input: &[u8]) -> String {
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
    serde_json::from_value(parse_json(text).ok()?).ok()
}

impl MessagePage {
    fn into_value(self) -> Value {
        let mut page = Map::from_iter([("data".to_string(), Value::Array(self.data))]);
        page.extend(self.rest);
        Value::Object(page)
    }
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
pub fn fill_compaction_recent(message: &mut Value) {
    if !is_compaction_with_recent(message) || message.get("recent").is_some() {
        return;
    }
    let recent = legacy_metadata_recent(message).unwrap_or_default();
    message["recent"] = Value::String(recent);
}

/// OpenCode 2.1 dropped a compaction's `recent`, which the bundled 2.0.28 schema requires.
/// Migrated pre-2.1 compactions keep it under `metadata.recent`; native 2.1 ones have none.
/// T3 never reads it, so fill the gap; every other field still validates downstream.
pub fn fill_compaction_recents(mut page: MessagePage) -> MessagePage {
    page.data.iter_mut().for_each(fill_compaction_recent);
    page
}

pub fn is_message_list_url(url: &str) -> bool {
    // MESSAGE_LIST_URL = /\/api\/session\/[^/?#]+\/message(?:[?#]|$)/
    const SESSIONS: &str = "/api/session/";
    url.match_indices(SESSIONS).any(|(at, _)| {
        let rest = &url[at + SESSIONS.len()..];
        rest.find(['/', '?', '#'])
            .filter(|end| *end > 0)
            .and_then(|end| rest[end..].strip_prefix("/message"))
            .is_some_and(|after| after.is_empty() || after.starts_with(['?', '#']))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Patch,
    Post,
    Put,
    Delete,
}

/// `params` become the query. No `Debug`: the headers carry the password.
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub params: Vec<(String, String)>,
    pub headers: HashMap<String, String>,
    /// Sent as JSON.
    pub body: Option<Value>,
}

/// `HttpClientResponse`. Dropping `body` cancels the request.
pub struct HttpResponse {
    pub status: u16,
    /// Names are lower case.
    pub headers: HashMap<String, String>,
    pub body: BoxStream<'static, Result<Vec<u8>, String>>,
}

impl HttpResponse {
    pub async fn bytes(mut self) -> Result<Vec<u8>, HttpClientError> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.body.next().await {
            let chunk = chunk.map_err(|description| HttpClientError::Decode {
                status: self.status,
                description,
            })?;
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// `HttpClientResponse.filterStatusOk`.
    pub fn filter_status_ok(self) -> Result<Self, HttpClientError> {
        if (200..300).contains(&self.status) {
            Ok(self)
        } else {
            Err(HttpClientError::Status(self.status))
        }
    }
}

/// `HttpClient.HttpClient`: resolves once the response headers arrive.
pub type HttpSendFn =
    Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> + Send + Sync>;

/// The production transport.
pub fn reqwest_http(client: reqwest::Client) -> HttpSendFn {
    Arc::new(move |request| {
        let client = client.clone();
        Box::pin(async move {
            let mut url =
                reqwest::Url::parse(&request.url).map_err(|_| "Invalid URL".to_string())?;
            // The password header is the only credential; userinfo would replace it.
            let _ = url.set_username("");
            let _ = url.set_password(None);
            let method = match request.method {
                HttpMethod::Get => reqwest::Method::GET,
                HttpMethod::Patch => reqwest::Method::PATCH,
                HttpMethod::Post => reqwest::Method::POST,
                HttpMethod::Put => reqwest::Method::PUT,
                HttpMethod::Delete => reqwest::Method::DELETE,
            };
            let mut call = client.request(method, url).query(&request.params);
            for (name, value) in &request.headers {
                call = call.header(name, value);
            }
            if let Some(body) = &request.body {
                call = call
                    .header("content-type", "application/json")
                    .body(body.to_string());
            }
            let response = call
                .send()
                .await
                .map_err(|error| error.without_url().to_string())?;
            Ok(HttpResponse {
                status: response.status().as_u16(),
                headers: response
                    .headers()
                    .iter()
                    .map(|(name, value)| {
                        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                        (name.to_string(), value)
                    })
                    .collect(),
                body: response
                    .bytes_stream()
                    .map(|chunk| {
                        chunk
                            .map(|bytes| bytes.to_vec())
                            .map_err(|error| error.without_url().to_string())
                    })
                    .boxed(),
            })
        })
    })
}

/// `HttpClientError`, by its `reason`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpClientError {
    Transport {
        timed_out: bool,
        description: String,
    },
    Status(u16),
    Decode {
        status: u16,
        description: String,
    },
}

impl HttpClientError {
    /// `error.response?.status`.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Transport { .. } => None,
            Self::Status(status) | Self::Decode { status, .. } => Some(*status),
        }
    }
}

impl std::fmt::Display for HttpClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport { description, .. } => {
                write!(formatter, "Transport error: {description}")
            }
            Self::Status(status) => {
                write!(formatter, "StatusCode: non 2xx status code ({status})")
            }
            Self::Decode {
                status,
                description,
            } => write!(formatter, "Decode error ({status}): {description}"),
        }
    }
}

impl std::error::Error for HttpClientError {}

/// What the generated client wraps as a `ClientError`'s cause.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientErrorCause {
    Http(HttpClientError),
    Schema(Box<SchemaError>),
}

impl std::fmt::Display for ClientErrorCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(error) => error.fmt(formatter),
            Self::Schema(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ClientErrorCause {}

impl From<HttpClientError> for ClientErrorCause {
    fn from(error: HttpClientError) -> Self {
        Self::Http(error)
    }
}

impl From<Box<SchemaError>> for ClientErrorCause {
    fn from(error: Box<SchemaError>) -> Self {
        Self::Schema(error)
    }
}

/// A failed generated call.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenCodeClientError {
    /// `ClientError`.
    Client(ClientErrorCause),
    /// An error the endpoint declares, such as `UnauthorizedError`.
    Declared { tag: &'static str, error: Value },
}

impl std::fmt::Display for OpenCodeClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Client(cause) => cause.fmt(formatter),
            Self::Declared { error, .. } => {
                formatter.write_str(error["message"].as_str().unwrap_or_default())
            }
        }
    }
}

impl std::error::Error for OpenCodeClientError {}

impl<Cause: Into<ClientErrorCause>> From<Cause> for OpenCodeClientError {
    fn from(cause: Cause) -> Self {
        Self::Client(cause.into())
    }
}

/// The HTTP client with the server's address and password applied.
#[derive(Clone)]
pub struct AuthenticatedHttp {
    base_url: String,
    authorization: String,
    http: HttpSendFn,
}

/// Puts the path before a query the configured URL carries.
fn api_url(base_url: &str, path: &str) -> String {
    let end = base_url.find(['?', '#']).unwrap_or(base_url.len());
    let (base, suffix) = base_url.split_at(end);
    format!("{}{path}{suffix}", base.trim_end_matches('/'))
}

impl AuthenticatedHttp {
    pub async fn get(
        &self,
        path: &str,
        params: Vec<(String, String)>,
    ) -> Result<HttpResponse, HttpClientError> {
        self.send(HttpMethod::Get, path, params, None, None).await
    }

    async fn send(
        &self,
        method: HttpMethod,
        path: &str,
        params: Vec<(String, String)>,
        accept: Option<&str>,
        body: Option<Value>,
    ) -> Result<HttpResponse, HttpClientError> {
        let mut headers =
            HashMap::from([("Authorization".to_string(), self.authorization.clone())]);
        if let Some(accept) = accept {
            headers.insert("accept".to_string(), accept.to_string());
        }
        (self.http)(HttpRequest {
            method,
            url: api_url(&self.base_url, path),
            params,
            headers,
            body,
        })
        .await
        .map_err(|description| HttpClientError::Transport {
            timed_out: false,
            description,
        })
    }
}

/// `HttpClientResponse.schemaBodyJson`.
pub fn schema_body_json(schema: &Schema, bytes: &[u8]) -> Result<Value, Box<SchemaError>> {
    let text = String::from_utf8_lossy(bytes);
    let value = parse_json(&text).map_err(|error| not_json(&error))?;
    schema.decode(value)
}

fn not_json(error: &serde_json::Error) -> Box<SchemaError> {
    Box::new(SchemaError {
        expected: format!("JSON ({error})"),
        actual: Some(Value::String("another body".to_string())),
        path: Vec::new(),
    })
}

/// `ServerInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    pub version: String,
    /// 0 means the runtime has no OS process identity.
    pub pid: u64,
    pub urls: Vec<String>,
    pub paths: ServerPaths,
    pub capabilities: Option<ServerCapabilities>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerPaths {
    pub tmp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerCapabilities {
    #[serde(rename = "persistentPty")]
    pub persistent_pty: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageOrder {
    Asc,
    Desc,
}

/// `message.list` input. A request with a cursor must omit `order`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageListInput {
    pub session_id: String,
    pub limit: Option<u16>,
    pub order: Option<MessageOrder>,
    pub cursor: Option<String>,
    /// `type`: only messages of this type.
    pub message_type: Option<String>,
}

/// `SessionMessagesResponse`; each message has passed `PublicSessionMessage`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MessageList {
    pub data: Vec<Value>,
    pub cursor: MessageCursor,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessageCursor {
    pub previous: Option<String>,
    pub next: Option<String>,
}

fn invalid_input(expected: &str, actual: Value, key: &str) -> OpenCodeClientError {
    Box::new(SchemaError {
        expected: expected.to_string(),
        actual: Some(actual),
        path: vec![format!("[\"{key}\"]")],
    })
    .into()
}

/// An ID in a call's `input`, which its path takes.
fn path_id<'a>(input: &'a Value, key: &str, prefix: &str) -> Result<&'a str, OpenCodeClientError> {
    match input[key].as_str() {
        Some(id) if id.starts_with(prefix) => Ok(id),
        _ => {
            let expected = format!("a string starting with \"{prefix}\"");
            Err(invalid_input(&expected, input[key].clone(), key))
        }
    }
}

fn session_path(input: &Value, rest: &str) -> Result<String, OpenCodeClientError> {
    let id = encode_uri_component(path_id(input, "sessionID", "ses")?);
    Ok(format!("/api/session/{id}{rest}"))
}

/// A request that is not a GET, and the errors its endpoint declares.
struct WriteCall<'a> {
    method: HttpMethod,
    path: String,
    params: Vec<(String, String)>,
    body: Option<Value>,
    errors: &'a [&'a str],
}

/// `OpenCodeClient`, limited to the calls in the module note. Calls that take a `Value` read the
/// generated client's input object and ignore the keys it does not name.
#[derive(Clone)]
pub struct OpenCodeClient {
    http: AuthenticatedHttp,
}

impl OpenCodeClient {
    /// `client.server.info()`.
    pub async fn server_info(&self) -> Result<ServerInfo, OpenCodeClientError> {
        let errors = ["UnauthorizedError", "InvalidRequestError"];
        self.call("/api/info", Vec::new(), &SERVER_INFO, &errors)
            .await
    }

    /// `client.message.list(input)`.
    pub async fn message_list(
        &self,
        input: &MessageListInput,
    ) -> Result<MessageList, OpenCodeClientError> {
        if !input.session_id.starts_with("ses") {
            return Err(invalid_input(
                "a string starting with \"ses\"",
                input.session_id.clone().into(),
                "sessionID",
            ));
        }
        let mut params = Vec::new();
        if let Some(limit) = input.limit {
            if !(1..=200).contains(&limit) {
                let expected = "an integer between 1 and 200";
                return Err(invalid_input(expected, limit.into(), "limit"));
            }
            params.push(("limit".to_string(), limit.to_string()));
        }
        if let Some(order) = input.order {
            let order = match order {
                MessageOrder::Asc => "asc",
                MessageOrder::Desc => "desc",
            };
            params.push(("order".to_string(), order.to_string()));
        }
        if let Some(cursor) = &input.cursor {
            params.push(("cursor".to_string(), cursor.clone()));
        }
        if let Some(message_type) = &input.message_type {
            params.push(("type".to_string(), message_type.clone()));
        }
        let path = format!(
            "/api/session/{}/message",
            encode_uri_component(&input.session_id)
        );
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "InvalidCursorError",
            "SessionNotFoundError",
            "UnknownError",
        ];
        self.call(&path, params, &SESSION_MESSAGES_RESPONSE, &errors)
            .await
    }

    /// `client.model.list(input)`: the listed `Model.Info`s. While a cold server's location plugins
    /// activate it fails with a `ServiceUnavailableError` whose `service` is `plugin`.
    pub async fn model_list(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        self.list("/api/model", directory, &MODEL_LIST_RESPONSE)
            .await
    }

    /// `client.provider.list(input)`: the listed `Provider.Info`s.
    pub async fn provider_list(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        self.list("/api/provider", directory, &PROVIDER_LIST_RESPONSE)
            .await
    }

    /// `client.skill.list(input)`: the listed `Skill.Info`s.
    pub async fn skill_list(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        self.list("/api/skill", directory, &SKILL_LIST_RESPONSE)
            .await
    }

    /// `client.command.list(input)`: the listed `Command.Info`s.
    pub async fn command_list(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        self.list("/api/command", directory, &COMMAND_LIST_RESPONSE)
            .await
    }

    /// The `data` of a list that belongs to a location.
    async fn list(
        &self,
        path: &str,
        directory: Option<&str>,
        response: &Schema,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        let params = directory
            .map(|directory| param("location[directory]", directory))
            .into_iter()
            .collect();
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "LocationNotFoundError",
            "ServiceUnavailableError",
        ];
        let listed: Listed = self.call(path, params, response, &errors).await?;
        Ok(listed.data)
    }

    /// `client.session.create(input)`: the new `Session.Info`.
    pub async fn session_create(&self, input: &Value) -> Result<Value, OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Post,
            path: "/api/session".to_string(),
            params: Vec::new(),
            body: Some(SESSION_CREATE_PAYLOAD.decode(input.clone())?),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
            ],
        };
        self.write(call, &SESSION_CREATE_RESPONSE)
            .await
            .map(|mut answer| answer["data"].take())
    }

    /// `client.session.prompt(input)`: the admitted `Session.Inbox.User`.
    pub async fn session_prompt(&self, input: &Value) -> Result<Value, OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Post,
            path: session_path(input, "/prompt")?,
            params: Vec::new(),
            body: Some(SESSION_PROMPT_PAYLOAD.decode(input.clone())?),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "ConflictError",
                "SessionNotFoundError",
                "LocationNotFoundError",
            ],
        };
        self.write(call, &SESSION_PROMPT_RESPONSE)
            .await
            .map(|mut answer| answer["data"].take())
    }

    /// `client.session.interrupt(input)`: `{ interrupted }`.
    pub async fn session_interrupt(&self, input: &Value) -> Result<Value, OpenCodeClientError> {
        let path = session_path(input, "/interrupt")?;
        let params = match input.get("resume") {
            None => Vec::new(),
            Some(Value::Bool(resume)) => vec![param("resume", &resume.to_string())],
            Some(other) => return Err(invalid_input("boolean", other.clone(), "resume")),
        };
        let call = WriteCall {
            method: HttpMethod::Post,
            path,
            params,
            body: None,
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "LocationNotFoundError",
            ],
        };
        self.write(call, &SESSION_INTERRUPT_RESPONSE).await
    }

    /// `client.session.remove(input)`: also removes the session's children.
    pub async fn session_remove(&self, input: &Value) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: session_path(input, "")?,
            params: Vec::new(),
            body: None,
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
            ],
        };
        self.write_without_content(call).await
    }

    /// `client.permission.reply(input)`.
    pub async fn permission_reply(&self, input: &Value) -> Result<(), OpenCodeClientError> {
        let request_id = encode_uri_component(path_id(input, "requestID", "per")?);
        let call = WriteCall {
            method: HttpMethod::Post,
            path: session_path(input, &format!("/permission/{request_id}/reply"))?,
            params: Vec::new(),
            body: Some(PERMISSION_REPLY_PAYLOAD.decode(input.clone())?),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "PermissionNotFoundError",
                "LocationNotFoundError",
            ],
        };
        self.write_without_content(call).await
    }

    async fn write(
        &self,
        call: WriteCall<'_>,
        success: &Schema,
    ) -> Result<Value, OpenCodeClientError> {
        let bytes = self.answered(call, 200).await?;
        Ok(schema_body_json(success, &bytes)?)
    }

    /// `HttpApiSchema.NoContent`.
    async fn write_without_content(&self, call: WriteCall<'_>) -> Result<(), OpenCodeClientError> {
        self.answered(call, 204).await.map(drop)
    }

    async fn answered(
        &self,
        call: WriteCall<'_>,
        success: u16,
    ) -> Result<Vec<u8>, OpenCodeClientError> {
        let WriteCall {
            method,
            path,
            params,
            body,
            errors,
        } = call;
        let response = self.http.send(method, &path, params, None, body).await?;
        success_body(response, success, errors).await
    }

    async fn call<Output: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        params: Vec<(String, String)>,
        success: &Schema,
        errors: &[&str],
    ) -> Result<Output, OpenCodeClientError> {
        let response = self.http.get(path, params).await?;
        let bytes = success_body(response, 200, errors).await?;
        let text = String::from_utf8_lossy(&bytes);
        let page = is_message_list_url(path)
            .then(|| decode_page(&text))
            .flatten();
        let body = match page {
            Some(page) => fill_compaction_recents(page).into_value(),
            None => parse_json(&text).map_err(|error| not_json(&error))?,
        };
        let decoded = success.decode(body)?;
        Ok(serde_json::from_value(decoded).map_err(|error| not_json(&error))?)
    }
}

/// Each item has passed the schema of its list.
#[derive(Deserialize)]
struct Listed {
    data: Vec<Value>,
}

/// The body of an answer with the endpoint's `success` status.
async fn success_body(
    response: HttpResponse,
    success: u16,
    errors: &[&str],
) -> Result<Vec<u8>, OpenCodeClientError> {
    let status = response.status;
    if status == success {
        return Ok(response.bytes().await?);
    }
    let declared = match response.bytes().await {
        Ok(bytes) => declared_error(status, &bytes, errors),
        Err(_) => None,
    };
    Err(declared.unwrap_or_else(|| HttpClientError::Status(status).into()))
}

fn declared_error(status: u16, bytes: &[u8], errors: &[&str]) -> Option<OpenCodeClientError> {
    let body = parse_json(&String::from_utf8_lossy(bytes)).ok()?;
    DECLARED_ERRORS
        .iter()
        .filter(|(declared, tag, _)| *declared == status && errors.contains(tag))
        .find_map(|(_, tag, schema)| {
            let error = schema.decode(body.clone()).ok()?;
            Some(OpenCodeClientError::Declared { tag, error })
        })
}

/// `Sse.decode()` with its default options.
#[derive(Default)]
struct SseParser {
    started: bool,
    skip_line_feed: bool,
    pending: String,
    pending_units: usize,
    data: String,
    data_units: usize,
    last_event_id: Option<String>,
    events: VecDeque<String>,
    failure: Option<OpenCode2EventError>,
}

/// In UTF-16 code units, like the JavaScript string lengths it bounds.
const MAX_EVENT_SIZE: usize = 10 * 1024 * 1024;

impl SseParser {
    fn feed(&mut self, chunk: &str) {
        let mut rest = chunk;
        if !self.started && !chunk.is_empty() {
            self.started = true;
            rest = chunk.strip_prefix('\u{feff}').unwrap_or(chunk);
        }
        while !rest.is_empty() {
            if std::mem::take(&mut self.skip_line_feed)
                && let Some(after) = rest.strip_prefix('\n')
            {
                rest = after;
                continue;
            }
            let Some(end) = rest.find(['\r', '\n']) else {
                self.pending.push_str(rest);
                self.pending_units += rest.encode_utf16().count();
                break;
            };
            self.skip_line_feed = rest.as_bytes()[end] == b'\r';
            self.pending.push_str(&rest[..end]);
            let line = std::mem::take(&mut self.pending);
            self.pending_units = 0;
            self.line(&line);
            rest = &rest[end + 1..];
        }
        if self.pending_units + self.data_units > MAX_EVENT_SIZE {
            self.failure = Some(OpenCode2EventError::EventTooLarge);
        }
    }

    fn line(&mut self, line: &str) {
        if line.is_empty() {
            self.data_units = 0;
            let mut data = std::mem::take(&mut self.data);
            if data.pop().is_some() {
                self.events.push_back(data);
            }
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
                self.data_units += value.encode_utf16().count() + 1;
            }
            "id" if !value.contains('\0') => self.last_event_id = Some(value.to_string()),
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                self.failure = Some(OpenCode2EventError::Retry {
                    duration_ms: value.parse().unwrap_or(u64::MAX),
                    last_event_id: self.last_event_id.clone(),
                });
            }
            _ => {}
        }
    }
}

/// `TextDecoder` over a chunked body: a character split between chunks waits for its end.
#[derive(Default)]
struct Utf8Chunks {
    partial: Vec<u8>,
}

impl Utf8Chunks {
    fn decode(&mut self, bytes: &[u8]) -> String {
        self.partial.extend_from_slice(bytes);
        let input = std::mem::take(&mut self.partial);
        let mut text = String::with_capacity(input.len());
        let mut chunks = input.utf8_chunks().peekable();
        while let Some(chunk) = chunks.next() {
            text.push_str(chunk.valid());
            let invalid = chunk.invalid();
            let unfinished = chunks.peek().is_none()
                && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none());
            if unfinished {
                self.partial = invalid.to_vec();
            } else if !invalid.is_empty() {
                text.push('\u{fffd}');
            }
        }
        text
    }
}

/// Why an accepted event stream ended early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCode2EventError {
    Http(HttpClientError),
    /// `Sse.Retry`: the server asked for a reconnect.
    Retry {
        duration_ms: u64,
        last_event_id: Option<String>,
    },
    /// `Sse.SseError`.
    EventTooLarge,
    Silent(OpenCode2SilentStreamError),
}

impl std::fmt::Display for OpenCode2EventError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(error) => error.fmt(formatter),
            Self::Retry { duration_ms, .. } => {
                write!(formatter, "The server asked to retry in {duration_ms} ms")
            }
            Self::EventTooLarge => write!(
                formatter,
                "Pending SSE event exceeded the maximum size of {MAX_EVENT_SIZE}"
            ),
            Self::Silent(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OpenCode2EventError {}

/// Dropping it cancels the request, whether or not it was ever read.
pub type OpenCode2Events = BoxStream<'static, Result<OpenCode2StreamEvent, OpenCode2EventError>>;

struct EventReader {
    response: HttpResponse,
    silence: Duration,
    text: Utf8Chunks,
    parser: SseParser,
    ended: bool,
}

impl EventReader {
    async fn next(mut self) -> Option<(Result<OpenCode2StreamEvent, OpenCode2EventError>, Self)> {
        loop {
            if let Some(data) = self.parser.events.pop_front() {
                match decode_stream_frame(&data) {
                    DecodedStreamEvent::Protocol(event) => {
                        return Some((Ok(OpenCode2StreamEvent::Protocol(event)), self));
                    }
                    DecodedStreamEvent::Unreadable(event) => return Some((Ok(event), self)),
                    DecodedStreamEvent::Skipped => continue,
                }
            }
            if self.ended {
                return None;
            }
            if let Some(failure) = self.parser.failure.take() {
                self.ended = true;
                return Some((Err(failure), self));
            }
            match tokio::time::timeout(self.silence, self.response.body.next()).await {
                Ok(Some(Ok(bytes))) => {
                    let text = self.text.decode(&bytes);
                    self.parser.feed(&text);
                }
                Ok(Some(Err(description))) => {
                    let status = self.response.status;
                    self.parser.failure =
                        Some(OpenCode2EventError::Http(HttpClientError::Decode {
                            status,
                            description,
                        }));
                }
                Ok(None) => self.ended = true,
                Err(_) => {
                    self.parser.failure =
                        Some(OpenCode2EventError::Silent(OpenCode2SilentStreamError));
                }
            }
        }
    }
}

/// `OpenCode2Api`.
pub struct OpenCode2Api {
    pub client: OpenCodeClient,
    http: AuthenticatedHttp,
}

fn param(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

impl OpenCode2Api {
    /// `shellJobs(sessionID)`: experimental shell jobs for a session.
    pub async fn shell_jobs(&self, session_id: &str) -> Result<ShellJobs, ClientErrorCause> {
        let params = vec![
            param("sessionID", session_id),
            param("kind", "shell"),
            param("descendants", "true"),
        ];
        let response = self.http.get("/api/experimental/job", params).await?;
        let bytes = response.filter_status_ok()?.bytes().await?;
        let jobs = schema_body_json(&shell_jobs_schema(), &bytes)?;
        Ok(serde_json::from_value(jobs).map_err(|error| not_json(&error))?)
    }

    /// `imageJobs(sessionID)`: native image jobs scoped to the session.
    pub async fn image_jobs(
        &self,
        session_id: &str,
    ) -> Result<Vec<NativeImageJob>, OpenCode2ImageError> {
        let params = vec![param("sessionID", session_id), param("kind", "image")];
        let bytes = self
            .read("/api/experimental/job", params)
            .await
            .map_err(|error| OpenCode2ImageError::new(error.to_string()))?;
        let text = String::from_utf8_lossy(&bytes);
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
        let params = vec![param("location[directory]", &location)];
        let bytes = self
            .read(&format!("/api/fs/read/{encoded}"), params)
            .await
            .map_err(|error| OpenCode2ImageError::new(error.to_string()))?;
        if bytes.len() > PROVIDER_SEND_TURN_MAX_IMAGE_BYTES {
            return Err(OpenCode2ImageError::new("Image exceeds preview limit"));
        }
        Ok(ReadImageResult {
            uri: format!("data:{mime};base64,{}", base64_encode(&bytes)),
            mime: mime.to_string(),
        })
    }

    /// `usageLimits(directory)`. `None` alone permits the legacy credential reader.
    pub async fn usage_limits(&self, directory: &str) -> Option<ServerProviderUsageLimits> {
        read_server_usage_limits(&self.http, directory).await
    }

    /// `events` resolves on subscription acceptance; subscribe before work because the
    /// stream is volatile.
    pub async fn events(&self) -> Result<OpenCode2Events, HttpClientError> {
        self.events_within(SUBSCRIPTION_TIMEOUT, SILENT_STREAM_TIMEOUT)
            .await
    }

    pub async fn events_within(
        &self,
        subscription: Duration,
        silence: Duration,
    ) -> Result<OpenCode2Events, HttpClientError> {
        let accepted = self.http.send(
            HttpMethod::Get,
            "/api/event",
            Vec::new(),
            Some("text/event-stream"),
            None,
        );
        let response = tokio::time::timeout(subscription, accepted)
            .await
            .map_err(|_| HttpClientError::Transport {
                timed_out: true,
                description: "Request timed out".to_string(),
            })??
            .filter_status_ok()?;
        let reader = EventReader {
            response,
            silence,
            text: Utf8Chunks::default(),
            parser: SseParser::default(),
            ended: false,
        };
        Ok(futures::stream::unfold(reader, EventReader::next).boxed())
    }

    async fn read(
        &self,
        path: &str,
        params: Vec<(String, String)>,
    ) -> Result<Vec<u8>, HttpClientError> {
        self.http
            .get(path, params)
            .await?
            .filter_status_ok()?
            .bytes()
            .await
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
#[derive(Clone)]
pub struct OpenCode2Client {
    pub http: HttpSendFn,
}

impl OpenCode2Client {
    /// `make` / `layer` equivalents: build from the injected HTTP client.
    pub fn make(http: HttpSendFn) -> Self {
        Self { http }
    }

    pub fn layer(http: HttpSendFn) -> Self {
        Self::make(http)
    }

    /// `connect({ baseUrl, password })`.
    pub fn connect(&self, base_url: &str, password: &str) -> OpenCode2Api {
        let http = AuthenticatedHttp {
            base_url: base_url.to_string(),
            authorization: basic_authorization(password),
            http: Arc::clone(&self.http),
        };
        OpenCode2Api {
            client: OpenCodeClient { http: http.clone() },
            http,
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

/// A loopback OpenCode 2 server for this module's tests and its callers'.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod test_server {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, watch};

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    pub struct ApiRequest {
        pub method: String,
        /// The path with its query.
        pub target: String,
        pub content_type: Option<String>,
        pub authorization: Option<String>,
        pub body: Value,
    }

    pub struct ApiServer {
        pub base_url: String,
        pub requests: mpsc::UnboundedReceiver<ApiRequest>,
    }

    async fn read_request(stream: &mut TcpStream) -> ApiRequest {
        let mut received = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let text = String::from_utf8_lossy(&received).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let header = |name: &str| {
                    head.lines().skip(1).find_map(|line| {
                        let (key, value) = line.split_once(": ")?;
                        key.eq_ignore_ascii_case(name).then(|| value.to_owned())
                    })
                };
                let length = header("content-length").map_or(0, |length| length.parse().unwrap());
                if body.len() >= length {
                    let mut start = head.split(' ');
                    return ApiRequest {
                        method: start.next().unwrap().to_owned(),
                        target: start.next().unwrap().to_owned(),
                        content_type: header("content-type"),
                        authorization: header("authorization"),
                        body: serde_json::from_str(body).unwrap_or(Value::Null),
                    };
                }
            }
            let read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0, "the request ended early");
            received.extend_from_slice(&buffer[..read]);
        }
    }

    async fn play(mut stream: TcpStream, mut events: watch::Receiver<Vec<Value>>) {
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).await.unwrap();
        let played: String = match events.wait_for(|events| !events.is_empty()).await {
            Ok(events) => events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect(),
            Err(_) => return,
        };
        stream.write_all(played.as_bytes()).await.unwrap();
        let _ = stream.read(&mut [0; 1]).await;
    }

    impl ApiServer {
        /// `answer` gives the status and the JSON body; `Null` sends none. What it puts in the
        /// sender goes out on every `/api/event` stream.
        pub async fn start(
            answer: impl Fn(&ApiRequest, &watch::Sender<Vec<Value>>) -> (u16, Value)
            + Send
            + Sync
            + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let (sender, requests) = mpsc::unbounded_channel();
            let (answer, played) = (Arc::new(answer), watch::Sender::new(Vec::new()));
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let (sender, answer) = (sender.clone(), Arc::clone(&answer));
                    let played = played.clone();
                    tokio::spawn(async move {
                        let request = read_request(&mut stream).await;
                        if request.target == "/api/event" {
                            return play(stream, played.subscribe()).await;
                        }
                        let (status, body) = answer(&request, &played);
                        let _ = sender.send(request);
                        let body = if body.is_null() {
                            String::new()
                        } else {
                            body.to_string()
                        };
                        let length = body.len();
                        let head = format!(
                            "HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\n\
                             content-length: {length}\r\nconnection: close\r\n\r\n"
                        );
                        stream.write_all(head.as_bytes()).await.unwrap();
                        stream.write_all(body.as_bytes()).await.unwrap();
                        let _ = stream.shutdown().await;
                    });
                }
            });
            Self { base_url, requests }
        }

        pub fn connector() -> OpenCode2Client {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            OpenCode2Client::make(reqwest_http(client))
        }

        pub fn client(&self) -> OpenCodeClient {
            Self::connector().connect(&self.base_url, "secret").client
        }
    }

    pub fn session_info(id: &str) -> Value {
        serde_json::json!({
            "id": id,
            "projectID": "global",
            "cost": 0,
            "tokens": {
                "input": 0,
                "output": 0,
                "reasoning": 0,
                "cache": { "read": 0, "write": 0 },
            },
            "time": { "created": 1, "updated": 1 },
            "location": { "directory": "/work" },
        })
    }

    pub fn inbox_user(session_id: &str, text: &str) -> Value {
        serde_json::json!({
            "id": "msg_1",
            "sessionID": session_id,
            "time": { "created": 1 },
            "type": "user",
            "payload": { "text": text },
            "delivery": "steer",
        })
    }

    pub fn provider_info(id: &str, name: &str) -> Value {
        serde_json::json!({
            "id": id,
            "integrationID": id,
            "name": name,
            "activation": "auto",
            "package": "@ai-sdk/openai-compatible",
            "compatibility": { "requireReasoning": true },
            "settings": { "timeout": false, "chunkTimeout": 1500, "baseURL": "http://x.invalid" },
        })
    }

    pub fn model_info(provider_id: &str, id: &str) -> Value {
        serde_json::json!({
            "id": id,
            "modelID": id,
            "providerID": provider_id,
            "name": id,
            "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
            "variants": [{ "id": "high" }],
            "time": { "released": 1 },
            "cost": [],
            "status": "active",
            "enabled": true,
            "limit": { "context": 200_000, "output": 32_000 },
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::test_server::{ApiServer, inbox_user, model_info, provider_info, session_info};
    use super::*;

    #[tokio::test]
    async fn writes_carry_the_input_where_the_endpoint_takes_it() {
        let mut server = ApiServer::start(|request, _| {
            let mut session = session_info("ses_1");
            session["future"] = json!(true);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/api/session") => (200, json!({ "data": session })),
                ("POST", "/api/session/ses_a%2F1/prompt") => {
                    (200, json!({ "data": inbox_user("ses_a/1", "Hi") }))
                }
                ("POST", target) if target.contains("/interrupt") => {
                    (200, json!({ "interrupted": true }))
                }
                _ => (204, Value::Null),
            }
        })
        .await;
        let client = server.client();

        let permissions = json!([{ "action": "*", "resource": "*", "effect": "ask" }]);
        let create = json!({
            "title": "Ortres",
            "location": { "directory": "/work" },
            "model": { "providerID": "opencode", "id": "big-pickle", "variant": "high" },
            "permissions": permissions,
        });
        let mut input = create.clone();
        input["unknown"] = json!(1);
        let created = client.session_create(&input).await.expect("created");
        assert_eq!(created, session_info("ses_1"));
        let request = server.requests.recv().await.expect("request");
        assert_eq!(request.content_type.as_deref(), Some("application/json"));
        assert_eq!(
            request.authorization,
            Some(basic_authorization("secret")),
            "every call signs in"
        );
        assert_eq!(request.body, create);

        let files = json!([{ "uri": "file:///a.png", "name": "a.png" }]);
        let prompt = json!({ "sessionID": "ses_a/1", "text": "Hi", "files": files });
        let admitted = client.session_prompt(&prompt).await.expect("admitted");
        assert_eq!(admitted, inbox_user("ses_a/1", "Hi"));
        let request = server.requests.recv().await.expect("request");
        assert_eq!(request.body, json!({ "text": "Hi", "files": files }));

        for (input, target) in [
            (
                json!({ "sessionID": "ses_1" }),
                "/api/session/ses_1/interrupt",
            ),
            (
                json!({ "sessionID": "ses_1", "resume": true }),
                "/api/session/ses_1/interrupt?resume=true",
            ),
        ] {
            let answer = client.session_interrupt(&input).await;
            assert_eq!(answer, Ok(json!({ "interrupted": true })));
            let request = server.requests.recv().await.expect("request");
            assert_eq!(
                (request.method.as_str(), request.target.as_str()),
                ("POST", target)
            );
            assert_eq!((request.content_type, request.body), (None, Value::Null));
        }

        let remove = json!({ "sessionID": "ses_1" });
        assert_eq!(client.session_remove(&remove).await, Ok(()));
        let request = server.requests.recv().await.expect("request");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("DELETE", "/api/session/ses_1")
        );

        let reply = json!({
            "sessionID": "ses_1",
            "requestID": "per_1",
            "decision": "reject",
            "message": "No tools.",
        });
        assert_eq!(client.permission_reply(&reply).await, Ok(()));
        let request = server.requests.recv().await.expect("request");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("POST", "/api/session/ses_1/permission/per_1/reply")
        );
        assert_eq!(
            request.body,
            json!({ "decision": "reject", "message": "No tools." })
        );
    }

    #[tokio::test]
    async fn an_input_its_schema_refuses_is_never_sent() {
        let mut server = ApiServer::start(|_, _| (204, Value::Null)).await;
        let client = server.client();
        let session = json!({ "sessionID": "1" });
        let refusals = [
            client.session_remove(&session).await.err(),
            client.session_interrupt(&json!({})).await.err(),
            client
                .session_interrupt(&json!({ "sessionID": "ses_1", "resume": "yes" }))
                .await
                .err(),
            client
                .session_prompt(&json!({ "sessionID": "ses_1" }))
                .await
                .err(),
            client.session_create(&json!({ "title": null })).await.err(),
            client
                .permission_reply(&json!({
                    "sessionID": "ses_1",
                    "requestID": "per_1",
                    "decision": "never",
                }))
                .await
                .err(),
        ];
        for refusal in refusals {
            assert!(
                matches!(
                    refusal,
                    Some(OpenCodeClientError::Client(ClientErrorCause::Schema(_)))
                ),
                "{refusal:?}"
            );
        }
        assert!(server.requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn writes_fail_with_the_errors_their_endpoint_declares() {
        for (status, tag, fields) in [
            (409, "ConflictError", json!({ "resource": "msg_1" })),
            (404, "SessionNotFoundError", json!({ "sessionID": "ses_1" })),
            (
                404,
                "LocationNotFoundError",
                json!({ "location": { "directory": "/gone" } }),
            ),
        ] {
            let mut error = fields;
            error["_tag"] = json!(tag);
            error["message"] = json!("refused");
            let body = error.clone();
            let server = ApiServer::start(move |_, _| (status, body.clone())).await;
            let client = server.client();
            let prompt = json!({ "sessionID": "ses_1", "text": "Hi" });
            let refused = client.session_prompt(&prompt).await.expect_err("refused");
            assert_eq!(refused.to_string(), "refused");
            assert_eq!(refused, OpenCodeClientError::Declared { tag, error });
            // `session.remove` declares only one of them.
            let removed = client.session_remove(&prompt).await.expect_err("refused");
            assert_eq!(
                matches!(removed, OpenCodeClientError::Declared { .. }),
                tag == "SessionNotFoundError"
            );
        }
        // A call without content answers 204 and nothing else.
        let server = ApiServer::start(|_, _| (200, json!({}))).await;
        let removed = server
            .client()
            .session_remove(&json!({ "sessionID": "ses_1" }))
            .await;
        assert_eq!(removed, Err(HttpClientError::Status(200).into()));
    }

    #[tokio::test]
    async fn lists_the_models_of_a_directory() {
        let mut server = ApiServer::start(|_, _| {
            let models = [model_info("opencode", "big-pickle")];
            let location = json!({ "directory": "/work dir" });
            (200, json!({ "location": location, "data": models }))
        })
        .await;
        let client = server.client();
        for (directory, target) in [
            (None, "/api/model"),
            (
                Some("/work dir"),
                "/api/model?location%5Bdirectory%5D=%2Fwork+dir",
            ),
        ] {
            let models = client.model_list(directory).await.expect("models");
            assert_eq!(models, [model_info("opencode", "big-pickle")]);
            let request = server.requests.recv().await.expect("request");
            assert_eq!(
                (request.method.as_str(), request.target.as_str()),
                ("GET", target)
            );
        }
    }

    #[tokio::test]
    async fn lists_the_providers_of_a_directory() {
        let mut server = ApiServer::start(|_, _| {
            let mut provider = provider_info("opencode-go", "OpenCode Go");
            provider["future"] = json!(true);
            let location = json!({ "directory": "/work dir" });
            (200, json!({ "location": location, "data": [provider] }))
        })
        .await;
        let client = server.client();
        for (directory, target) in [
            (None, "/api/provider"),
            (
                Some("/work dir"),
                "/api/provider?location%5Bdirectory%5D=%2Fwork+dir",
            ),
        ] {
            let providers = client.provider_list(directory).await.expect("providers");
            assert_eq!(providers, [provider_info("opencode-go", "OpenCode Go")]);
            let request = server.requests.recv().await.expect("request");
            assert_eq!(
                (request.method.as_str(), request.target.as_str()),
                ("GET", target)
            );
        }
    }

    #[tokio::test]
    async fn refuses_a_provider_the_sdk_does_not_describe() {
        for (field, value) in [
            ("activation", json!("sometimes")),
            ("settings", json!({ "timeout": true })),
            ("name", Value::Null),
        ] {
            let server = ApiServer::start(move |_, _| {
                let mut provider = provider_info("opencode", "OpenCode Zen");
                provider[field] = value.clone();
                let location = json!({ "directory": "/work" });
                (200, json!({ "location": location, "data": [provider] }))
            })
            .await;
            let listed = server.client().provider_list(None).await;
            assert!(
                matches!(listed, Err(OpenCodeClientError::Client(_))),
                "{field}: {listed:?}"
            );
        }
    }

    #[tokio::test]
    async fn gives_up_on_an_image_that_never_arrives() {
        let client = OpenCode2Client::make(Arc::new(|_| Box::pin(std::future::pending())));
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
    fn an_envelope_must_match_its_schema() {
        assert!(decode_envelope(r#"{"type":"a"}"#).is_some());
        assert_eq!(decode_envelope(r#"{"type":"a","data":null}"#), None);
        assert_eq!(
            decode_envelope(r#"{"type":"a","data":{"sessionID":1}}"#),
            None
        );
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
        let filled = fill_compaction_recents(page);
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

    fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> HttpResponse {
        let body = body.into();
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| param(name, value))
                .collect(),
            body: futures::stream::iter([Ok(body)]).boxed(),
        }
    }

    fn json_answer(status: u16, body: &Value) -> HttpResponse {
        answer(
            status,
            &[("content-type", "application/json")],
            body.to_string(),
        )
    }

    fn connect_to(
        base_url: &str,
        password: &str,
        reply: impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> OpenCode2Api {
        OpenCode2Client::make(Arc::new(move |request| {
            let response = reply(request);
            Box::pin(async move { Ok(response) })
        }))
        .connect(base_url, password)
    }

    /// A body that yields its chunks, then stays open until dropped.
    fn open_stream(chunks: Vec<Vec<u8>>, dropped: tokio::sync::oneshot::Sender<()>) -> HttpSendFn {
        let held = std::sync::Mutex::new(Some((chunks, dropped)));
        Arc::new(move |_| {
            let (chunks, dropped) = held.lock().unwrap().take().expect("one request");
            let body = futures::stream::iter(chunks.into_iter().map(Ok))
                .chain(futures::stream::once(async move {
                    let _held = dropped;
                    std::future::pending().await
                }))
                .boxed();
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body,
                })
            })
        })
    }

    // TS: "encodes non-ASCII passwords as UTF-8"
    #[tokio::test]
    async fn sends_non_ascii_passwords_as_utf8() {
        for (password, expected) in [
            ("pässwörd", "Basic b3BlbmNvZGU6cMOkc3N3w7ZyZA=="),
            ("pass€word", "Basic b3BlbmNvZGU6cGFzc+KCrHdvcmQ="),
        ] {
            let api = connect_to("http://127.0.0.1:4096", password, move |request| {
                assert_eq!(request.url, "http://127.0.0.1:4096/api/info");
                assert_eq!(request.headers["Authorization"], expected);
                let body = r#"{"version":"2.0.18","pid":4242,"urls":[],"paths":{"tmp":"/tmp"}}"#;
                answer(200, &[("content-type", "application/json")], body)
            });
            let info = api.client.server_info().await.expect("info");
            assert_eq!((info.version.as_str(), info.pid), ("2.0.18", 4242));
        }
    }

    // TS: "times out and cancels a subscription with no response headers"
    #[tokio::test]
    async fn times_out_and_cancels_a_subscription_with_no_response_headers() {
        let (dropped, cancelled) = tokio::sync::oneshot::channel::<()>();
        let held = std::sync::Mutex::new(Some(dropped));
        let api = OpenCode2Client::make(Arc::new(move |request| {
            assert_eq!(request.url, "http://127.0.0.1:4096/api/event");
            assert_eq!(request.headers["accept"], "text/event-stream");
            let dropped = held.lock().unwrap().take();
            Box::pin(async move {
                let _held = dropped;
                std::future::pending().await
            })
        }))
        .connect("http://127.0.0.1:4096", "test-password");
        let error = api
            .events_within(Duration::from_millis(1), SILENT_STREAM_TIMEOUT)
            .await
            .err()
            .expect("times out");
        assert!(matches!(
            error,
            HttpClientError::Transport {
                timed_out: true,
                ..
            }
        ));
        assert!(cancelled.await.is_err());
    }

    fn compaction(fields: &Value) -> Value {
        let mut message = serde_json::json!({
            "type": "compaction",
            "id": "msg_repro089",
            "time": { "created": 1089 },
            "reason": "manual",
            "summary": "Fixture compaction",
        });
        for (key, value) in fields.as_object().expect("fields") {
            message[key] = value.clone();
        }
        message
    }

    async fn list_history(messages: Value) -> Result<MessageList, OpenCodeClientError> {
        let api = connect_to("http://127.0.0.1:4096", "test-password", move |request| {
            assert_eq!(
                request.url,
                "http://127.0.0.1:4096/api/session/ses_repro/message"
            );
            assert_eq!(request.params, [param("order", "asc")]);
            json_answer(
                200,
                &serde_json::json!({ "data": messages.clone(), "cursor": {} }),
            )
        });
        api.client
            .message_list(&MessageListInput {
                session_id: "ses_repro".to_string(),
                order: Some(MessageOrder::Asc),
                ..MessageListInput::default()
            })
            .await
    }

    // TS: "decodes a $status compaction in the $shape format", six rows
    #[tokio::test]
    async fn decodes_compactions_in_every_format() {
        let previous = serde_json::json!({
            "id": "msg_repro088",
            "type": "synthetic",
            "text": "Fixture message 88",
            "time": { "created": 1088 },
        });
        let keep = serde_json::json!({ "metadata": { "keepID": "msg_repro088" } });
        let legacy = serde_json::json!({ "metadata": { "recent": "msg_repro088" } });
        let top_level = serde_json::json!({ "recent": "msg_repro088" });
        let bare = serde_json::json!({});
        for (status, fields, recent) in [
            ("running", &keep, ""),
            ("completed", &keep, ""),
            ("running", &bare, ""),
            ("completed", &bare, ""),
            ("completed", &legacy, "msg_repro088"),
            ("running", &top_level, "msg_repro088"),
        ] {
            let mut message = compaction(fields);
            message["status"] = status.into();
            let history = list_history(serde_json::json!([previous, message]))
                .await
                .expect("decodes");
            assert_eq!(history.data[0], previous);
            let decoded = &history.data[1];
            assert_eq!(decoded["id"], "msg_repro089");
            assert_eq!(decoded["type"], "compaction");
            assert_eq!(decoded["status"], status);
            assert_eq!(decoded["summary"], "Fixture compaction");
            assert_eq!(decoded["recent"], recent, "{status} {fields}");
        }
    }

    // TS: "keeps a compaction with an invalid $field an error", two rows
    #[tokio::test]
    async fn keeps_a_compaction_with_an_invalid_field_an_error() {
        for (field, fields) in [
            (
                "recent",
                serde_json::json!({ "status": "completed", "recent": 42 }),
            ),
            (
                "reason",
                serde_json::json!({
                    "status": "completed",
                    "reason": "scheduled",
                    "recent": "msg_repro088",
                }),
            ),
        ] {
            let error = list_history(serde_json::json!([compaction(&fields)]))
                .await
                .expect_err("invalid");
            let OpenCodeClientError::Client(ClientErrorCause::Schema(cause)) = error else {
                panic!("not a schema error: {error:?}");
            };
            assert!(
                cause
                    .to_string()
                    .ends_with(&format!("[\"data\"][0][\"{field}\"]")),
                "{cause}"
            );
        }
    }

    #[tokio::test]
    async fn reports_declared_errors_and_undeclared_statuses() {
        let list = |status: u16, body: Value| async move {
            let api = connect_to("http://127.0.0.1:4096", "secret", move |_| {
                json_answer(status, &body)
            });
            let input = MessageListInput {
                session_id: "ses_1".to_string(),
                ..MessageListInput::default()
            };
            api.client.message_list(&input).await.expect_err("fails")
        };
        let missing = serde_json::json!({
            "_tag": "SessionNotFoundError",
            "sessionID": "ses_1",
            "message": "gone",
        });
        assert_eq!(
            list(404, missing.clone()).await,
            OpenCodeClientError::Declared {
                tag: "SessionNotFoundError",
                error: missing,
            }
        );
        let undeclared = serde_json::json!({ "message": "gone" });
        for status in [404, 502] {
            assert_eq!(
                list(status, undeclared.clone()).await,
                HttpClientError::Status(status).into()
            );
        }
    }

    // TS: "closes an event subscription that recovery has not started reading"
    #[tokio::test]
    async fn closes_an_event_subscription_that_was_never_read() {
        let (dropped, mut aborted) = tokio::sync::oneshot::channel();
        let transport = open_stream(vec![b": connected\n\n".to_vec()], dropped);
        let api = OpenCode2Client::make(transport).connect("http://127.0.0.1:4096", "test");
        let events = api.events().await.expect("accepted");
        assert_eq!(
            aborted.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        drop(events);
        assert!(aborted.await.is_err());
    }

    #[tokio::test]
    async fn reads_events_split_anywhere_and_then_reports_silence() {
        let connected = r#"{"id":"evt_1","type":"server.connected","data":{}}"#;
        let delta = serde_json::json!({
            "id": "evt_2",
            "created": 1,
            "type": "session.text.delta",
            "data": {
                "sessionID": "ses_1",
                "assistantMessageID": "msg_1",
                "ordinal": 0,
                "delta": "é😀",
            },
        });
        let ended = r#"{"type":"session.execution.succeeded","data":{"sessionID":"ses_1"}}"#;
        let stream = format!(
            "\u{feff}: hi\r\n\r\ndata: {connected}\r\n\r\nevent: message\ndata:{delta}\n\n\
             data: {{\"type\":\"unheard.of\"}}\n\ndata: {ended}\n\n"
        );
        let bytes = stream.into_bytes().into_iter().map(|byte| vec![byte]);
        let (dropped, _aborted) = tokio::sync::oneshot::channel();
        let transport = open_stream(bytes.collect(), dropped);
        let events = OpenCode2Client::make(transport)
            .connect("http://127.0.0.1:4096", "test")
            .events_within(SUBSCRIPTION_TIMEOUT, Duration::from_millis(50))
            .await
            .expect("accepted")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            events,
            [
                Ok(OpenCode2StreamEvent::Protocol(
                    serde_json::from_str(connected).expect("json")
                )),
                Ok(OpenCode2StreamEvent::Protocol(delta)),
                Ok(OpenCode2StreamEvent::Terminal(
                    OpenCode2UnreadableTerminal {
                        event_type: "unreadable.execution.ended".to_string(),
                        execution_type: "session.execution.succeeded".to_string(),
                        session_id: "ses_1".to_string(),
                    }
                )),
                Err(OpenCode2EventError::Silent(OpenCode2SilentStreamError)),
            ]
        );
    }

    #[tokio::test]
    async fn an_event_stream_ends_with_the_body_a_retry_or_a_refusal() {
        let read = |status: u16, body: &'static str| async move {
            let api = connect_to("http://127.0.0.1:4096", "test", move |_| {
                answer(status, &[], body)
            });
            match api.events().await {
                Ok(events) => Ok(events.collect::<Vec<_>>().await),
                Err(error) => Err(error),
            }
        };
        assert_eq!(read(200, "data: {}").await, Ok(vec![]));
        assert_eq!(
            read(200, "id: 7\nretry: 1500\n\n").await,
            Ok(vec![Err(OpenCode2EventError::Retry {
                duration_ms: 1500,
                last_event_id: Some("7".to_string()),
            })])
        );
        assert_eq!(read(401, "").await, Err(HttpClientError::Status(401)));
    }

    #[test]
    fn bounds_a_pending_event_and_replaces_broken_utf8() {
        let mut parser = SseParser::default();
        parser.feed(&"x".repeat(MAX_EVENT_SIZE));
        assert_eq!(parser.failure, None);
        parser.feed("x");
        assert_eq!(parser.failure, Some(OpenCode2EventError::EventTooLarge));

        let mut chunks = Utf8Chunks::default();
        assert_eq!(chunks.decode(b"a\xffb\xf0\x9f"), "a\u{fffd}b");
        assert_eq!(chunks.decode(b"\x98\x80"), "\u{1f600}");
    }

    // TS: "reads remote image $path through its native filesystem location", two rows
    #[tokio::test]
    async fn reads_remote_images_through_their_native_filesystem_location() {
        for (path, location) in [
            ("/work/image.png", "/work"),
            ("/tmp/images/session/image.png", "/tmp/images/session"),
        ] {
            let api = connect_to("http://remote.test", "secret", move |request| {
                assert_eq!(request.url, "http://remote.test/api/fs/read/image.png");
                assert_eq!(request.params, [param("location[directory]", location)]);
                answer(200, &[], b"\x89PNG\r\n\x1a\n".to_vec())
            });
            assert_eq!(
                api.read_image(path, "/work").await,
                Ok(ReadImageResult {
                    uri: "data:image/png;base64,iVBORw0KGgo=".to_string(),
                    mime: "image/png".to_string(),
                })
            );
        }
    }

    // TS: "rejects remote previews above the shared image limit"
    #[tokio::test]
    async fn rejects_remote_previews_above_the_shared_image_limit() {
        let api = connect_to("http://remote.test", "secret", |_| {
            answer(200, &[], vec![0; 11 * 1024 * 1024])
        });
        let error = api
            .read_image("/work/image.png", "/work")
            .await
            .expect_err("too large");
        assert_eq!(error.cause, "Image exceeds preview limit");
    }

    // TS: "reads scoped image jobs without accepting other sessions or job kinds"
    #[tokio::test]
    async fn reads_scoped_image_jobs_only() {
        let job = |key: &str, value: &str| {
            let mut job = serde_json::json!({
                "kind": "image",
                "id": "image_test",
                "sessionID": "ses_owner",
                "status": "running",
                "path": "/work/image",
                "model": "test/image",
            });
            job[key] = value.into();
            job
        };
        let page = serde_json::json!({
            "data": [
                job("kind", "image"),
                job("sessionID", "ses_other"),
                job("kind", "shell"),
                job("status", "future"),
            ],
        });
        let api = connect_to("http://remote.test", "secret", move |request| {
            assert_eq!(
                request.headers["Authorization"],
                "Basic b3BlbmNvZGU6c2VjcmV0"
            );
            json_answer(200, &page)
        });
        let jobs = api.image_jobs("ses_owner").await.expect("jobs");
        assert_eq!(
            serde_json::to_value(jobs).expect("json"),
            serde_json::json!([job("kind", "image")])
        );
    }

    #[tokio::test]
    async fn shell_jobs_reject_an_unknown_status() {
        for (status, readable) in [("running", true), ("future", false)] {
            let page = serde_json::json!({ "data": [{
                "kind": "shell",
                "shellID": "sh_1",
                "sessionID": "ses_1",
                "command": "ls",
                "status": status,
            }] });
            let api = connect_to("http://remote.test", "secret", move |_| {
                json_answer(200, &page)
            });
            assert_eq!(api.shell_jobs("ses_1").await.is_ok(), readable);
        }
    }

    #[test]
    fn joins_paths_before_a_configured_query() {
        assert_eq!(api_url("http://h/p/", "/api/info"), "http://h/p/api/info");
        assert_eq!(
            api_url("http://h/?token=a", "/api/info"),
            "http://h/api/info?token=a"
        );
    }
}

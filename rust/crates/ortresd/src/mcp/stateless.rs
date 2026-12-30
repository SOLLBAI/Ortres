//! The stateless revision of MCP for a server without Node: what Node's library answers on it,
//! and the `events/*` methods (SEP-3415) of `MilestoneEvents.ts`.

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Response, StatusCode};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::js_json::stringify;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::event_webhooks::{
    Clock, FORBIDDEN, NOT_FOUND, Opened, Refusal, Request, Sleep, Subscribe, Webhooks,
};
use super::http_server::{
    BODY_TIMEOUT, McpEndpoint, SERVER_VERSION, Said, accept_refuses, link_expires_at, linked, set,
    write,
};
use super::mcp_invocation_context::McpInvocationScope;
use super::mcp_server_instructions::{server_instructions_for, with_server_instructions};
use super::mcp_webhook_transport::{ALLOWED_HOSTS_ENV, McpWebhookTransport, allowed_hosts};
use super::messages::{
    Asked, INVALID_PARAMS, MAX_BODY_BYTES, METHOD_NOT_FOUND, Message, PROTOCOL_VERSION,
    STATELESS_VERSION, VERSION_CLAIM, VERSION_HEADER, header, read,
};
use super::without_node;
use crate::auth::owner::Answering;
use crate::milestones::milestone_events::{
    DEFAULT_EVENTS, MAX_EVENTS, filter_of, find, listed, occurrence,
};
use crate::milestones::milestone_hub::{MilestoneFollowItem, MilestoneHub, MilestoneReadOptions};
use crate::proxy::status;

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const HEADER_MISMATCH: i32 = -32020;
const UNSUPPORTED_VERSION: i32 = -32022;

const SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

const NEXT_POLL_MS: u64 = 30_000;
const MIN_HEARTBEAT_MS: u64 = 1_000;
const MAX_HEARTBEAT_MS: u64 = 5 * 60_000;
const DEFAULT_HEARTBEAT_MS: u64 = 30_000;
const KEEPALIVE: Duration = Duration::from_secs(15);

/// What the `events/*` methods read and keep.
pub struct McpEvents {
    hub: MilestoneHub,
    clock: Clock,
    sleep: Sleep,
    /// `None` once it could not be made.
    webhooks: OnceLock<Option<Webhooks>>,
}

impl Default for McpEvents {
    fn default() -> Self {
        Self {
            hub: crate::milestones::HUB.clone(),
            clock: Arc::new(crate::owned_tables::now_millis),
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
            webhooks: OnceLock::new(),
        }
    }
}

impl McpEvents {
    /// With a test's clock and webhooks that may reach `hosts`.
    #[cfg(test)]
    pub fn for_test(hub: MilestoneHub, clock: Clock, sleep: Sleep, hosts: &[String]) -> Self {
        let transport = McpWebhookTransport::new(hosts);
        let webhooks = Webhooks::new(transport, Arc::clone(&clock), Arc::clone(&sleep)).ok();
        Self {
            hub,
            clock,
            sleep,
            webhooks: OnceLock::from(webhooks),
        }
    }

    fn webhooks(&self) -> Result<&Webhooks, Refusal> {
        let webhooks = self.webhooks.get_or_init(|| {
            let value = std::env::var(ALLOWED_HOSTS_ENV).ok();
            let hosts = allowed_hosts(value.as_deref());
            let transport = McpWebhookTransport::new(&hosts);
            Webhooks::new(transport, Arc::clone(&self.clock), Arc::clone(&self.sleep))
                .inspect_err(|error| tracing::warn!(%error, "no MCP webhooks"))
                .ok()
        });
        webhooks
            .as_ref()
            .ok_or_else(|| Refusal::new(-32603, "Internal error"))
    }
}

/// Whether a request is one of this revision that is answered here. A thread's token keeps to the
/// session protocol for everything else: its deferred tools are announced in a session.
pub fn takes(headers: &HeaderMap, scope: &McpInvocationScope) -> bool {
    header(headers, VERSION_HEADER) == Some(STATELESS_VERSION)
        && (scope.thread.is_none()
            || header(headers, "mcp-method").is_some_and(|method| method.starts_with("events/")))
}

/// An `initialize` that claims no version of its own starts a session, whatever its header says.
fn opens_a_session(body: &[u8]) -> bool {
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let id = &message["id"];
    message["method"] == "initialize"
        && (id.is_string() || id.is_number())
        && message["params"]["_meta"].get(VERSION_CLAIM).is_none()
}

/// `decodeRoutingHeader`: plain, or `=?base64?…?=` for what a header cannot carry.
fn decoded_header(value: &str) -> Option<String> {
    let value = value.trim_matches([' ', '\t']);
    let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    else {
        return Some(value.to_owned());
    };
    let encoded = encoded
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    let bytes = crate::payload_signer::base64url_decode(&encoded)?;
    String::from_utf8(bytes).ok()
}

/// The message's refusal by its headers and request metadata, as `admitHttp` words it.
fn admit(headers: &HeaderMap, method: &str, params: &Value) -> Option<(StatusCode, Refusal)> {
    let bad =
        |code: i32, message: &str| Some((StatusCode::BAD_REQUEST, Refusal::new(code, message)));
    let version = header(headers, VERSION_HEADER).unwrap_or_default();
    let meta = &params["_meta"];
    let Some(claim) = meta[VERSION_CLAIM].as_str() else {
        return bad(INVALID_PARAMS, "Required request metadata is missing");
    };
    if claim != version {
        return bad(
            HEADER_MISMATCH,
            "MCP-Protocol-Version header does not match request metadata",
        );
    }
    if !meta[CLIENT_CAPABILITIES].is_object() {
        return bad(
            INVALID_PARAMS,
            "io.modelcontextprotocol/clientCapabilities request metadata is required",
        );
    }
    if version != STATELESS_VERSION {
        let message = format!("Unsupported protocol version '{version}'");
        let data = json!({
            "supported": [PROTOCOL_VERSION, STATELESS_VERSION],
            "requested": version,
        });
        let refusal = Refusal::new(UNSUPPORTED_VERSION, message).with(data);
        return Some((StatusCode::BAD_REQUEST, refusal));
    }
    if header(headers, "mcp-method") != Some(method) {
        return bad(
            HEADER_MISMATCH,
            "Mcp-Method header does not match request method",
        );
    }
    let named = match method {
        "tools/call" | "prompts/get" | "events/poll" | "events/stream" | "events/subscribe"
        | "events/unsubscribe" => "name",
        "resources/read" => "uri",
        _ => return None,
    };
    let sent = headers.contains_key("mcp-name");
    if !sent && matches!(method, "events/subscribe" | "events/unsubscribe") {
        return None;
    }
    let sent = header(headers, "mcp-name").and_then(decoded_header);
    if sent.is_none() || sent.as_deref() != params[named].as_str() {
        return bad(
            HEADER_MISMATCH,
            "Mcp-Name header does not match request parameters",
        );
    }
    None
}

fn error_message(id: &Value, error: &Value) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#)
}

fn server_info() -> Value {
    json!({ "name": "Ortres", "version": *SERVER_VERSION })
}

/// A result with what this revision says of every one.
fn completed(more: Value) -> Value {
    let mut result = Map::new();
    result.insert("_meta".to_owned(), json!({ SERVER_INFO: server_info() }));
    result.insert("resultType".to_owned(), Value::from("complete"));
    if let Value::Object(more) = more {
        result.extend(more);
    }
    Value::Object(result)
}

fn cached(mut more: Value) -> Value {
    if let Some(more) = more.as_object_mut() {
        more.insert("ttlMs".to_owned(), Value::from(0));
        more.insert("cacheScope".to_owned(), Value::from("private"));
    }
    completed(more)
}

fn result_message(id: &Value, result: &Value) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#)
}

fn not_found(name: &str) -> Refusal {
    Refusal::new(NOT_FOUND, format!("Event '{name}' not found")).with(json!({ "kind": "event" }))
}

fn bad_parameters() -> Refusal {
    Refusal::invalid("Invalid method parameters")
}

/// An optional member, which must pass `read` when it is there.
fn optional<'a, T>(
    params: &'a Map<String, Value>,
    key: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, Refusal> {
    params
        .get(key)
        .map(|value| read(value).ok_or_else(bad_parameters))
        .transpose()
}

fn natural(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let number = value.as_f64()?;
        (number >= 0.0 && number.fract() == 0.0).then_some(number as u64)
    })
}

/// The parameters of an `events/*` method that names a type.
struct EventRequest<'a> {
    name: &'static str,
    arguments: Map<String, Value>,
    params: &'a Map<String, Value>,
}

impl<'a> EventRequest<'a> {
    /// A type this caller may not see is as absent as one that does not exist.
    fn read(params: &'a Value, scope: &McpInvocationScope) -> Result<Self, Refusal> {
        let params = params.as_object().ok_or_else(bad_parameters)?;
        let name = params.get("name").and_then(Value::as_str);
        let name = name.ok_or_else(bad_parameters)?;
        let arguments = optional(params, "arguments", Value::as_object)?;
        let name = find(name, scope).ok_or_else(|| not_found(name))?;
        Ok(Self {
            name,
            arguments: arguments.cloned().unwrap_or_default(),
            params,
        })
    }

    fn cursor(&self) -> Result<Option<String>, Refusal> {
        let cursor = optional(self.params, "cursor", |value| match value {
            Value::Null => Some(None),
            value => value.as_str().map(|text| Some(text.to_owned())),
        })?;
        Ok(cursor.flatten())
    }

    fn read_options(&self) -> Result<MilestoneReadOptions, Refusal> {
        let cursor = self.cursor()?;
        let max_age_ms = optional(self.params, "maxAgeMs", natural)?;
        let filter = filter_of(self.name, &self.arguments).map_err(Refusal::invalid)?;
        Ok(MilestoneReadOptions {
            cursor,
            max_age_ms: max_age_ms.map(|age| i64::try_from(age).unwrap_or(i64::MAX)),
            filter: Some(filter),
        })
    }
}

fn poll(events: &McpEvents, params: &Value, scope: &McpInvocationScope) -> Result<Value, Refusal> {
    let request = EventRequest::read(params, scope)?;
    let limit = optional(request.params, "maxEvents", |value| {
        natural(value).filter(|limit| *limit > 0)
    })?;
    let options = request.read_options()?;
    let limit = limit.unwrap_or(DEFAULT_EVENTS).min(MAX_EVENTS);
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let (milestones, cursor, truncated, has_more) = events.hub.read(&options, limit);
    let milestones: Vec<Value> = milestones
        .into_iter()
        .map(|milestone| {
            let mut event = occurrence(milestone.event);
            let data = event.remove("data");
            let timestamp = event.remove("timestamp");
            event.insert("name".to_owned(), Value::from(request.name));
            event.insert("timestamp".to_owned(), timestamp.unwrap_or_default());
            event.insert("data".to_owned(), data.unwrap_or_default());
            Value::Object(event)
        })
        .collect();
    Ok(completed(json!({
        "events": milestones,
        "cursor": cursor,
        "truncated": truncated,
        "hasMore": has_more,
        "nextPollMs": NEXT_POLL_MS,
    })))
}

struct Push {
    id: Value,
    name: &'static str,
    cursor: String,
    truncated: bool,
    heartbeat_ms: u64,
    items: BoxStream<'static, MilestoneFollowItem>,
    ends: BoxFuture<'static, ()>,
}

fn open_stream(
    events: &McpEvents,
    id: &Value,
    params: &Value,
    scope: &McpInvocationScope,
    ends: BoxFuture<'static, ()>,
) -> Result<Push, Refusal> {
    let request = EventRequest::read(params, scope)?;
    let suggested = optional(request.params, "heartbeatMs", natural)?;
    let heartbeat_ms = suggested.unwrap_or(DEFAULT_HEARTBEAT_MS);
    let options = request.read_options()?;
    let (cursor, truncated, items) = events.hub.follow(&options);
    Ok(Push {
        id: id.clone(),
        name: request.name,
        cursor,
        truncated,
        heartbeat_ms: heartbeat_ms.clamp(MIN_HEARTBEAT_MS, MAX_HEARTBEAT_MS),
        items,
        ends,
    })
}

type Frames = mpsc::Sender<Result<Bytes, Infallible>>;

fn frame(message: &str) -> Bytes {
    Bytes::from(format!("data: {message}\n\n"))
}

async fn say(frames: &Frames, frame: Bytes) -> bool {
    frames.send(Ok(frame)).await.is_ok()
}

impl Push {
    /// One notification of this subscription.
    fn notification(&self, method: &str, more: Value) -> Bytes {
        let mut params = Map::new();
        params.insert("_meta".to_owned(), json!({ SUBSCRIPTION_ID: self.id }));
        if let Value::Object(more) = more {
            params.extend(more);
        }
        let method = format!("notifications/events/{method}");
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        frame(&message.to_string())
    }

    fn active(&self, truncated: bool) -> Bytes {
        let more = json!({
            "cursor": self.cursor,
            "truncated": truncated,
            "heartbeatMs": self.heartbeat_ms,
        });
        self.notification("active", more)
    }

    fn response(&self) -> Bytes {
        let result = json!({
            "_meta": { SUBSCRIPTION_ID: self.id, SERVER_INFO: server_info() },
            "resultType": "complete",
        });
        frame(&result_message(&self.id, &result))
    }

    /// Writes the subscription until the client goes, its session ends or the items do.
    async fn deliver(mut self, frames: Frames, clock: Clock, sleep: Sleep) {
        if !say(&frames, self.active(self.truncated)).await {
            return;
        }
        let mut said_at = clock();
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        loop {
            let heartbeat = i64::try_from(self.heartbeat_ms).unwrap_or(i64::MAX);
            let left = said_at.saturating_add(heartbeat) - clock();
            let left = Duration::from_millis(u64::try_from(left).unwrap_or(0));
            let next = tokio::select! {
                biased;
                () = frames.closed() => return,
                () = &mut self.ends => {
                    let error = Refusal::new(FORBIDDEN, "Access revoked")
                        .with(json!({ "reason": "Access revoked" }));
                    let error = json!({ "error": error.wire() });
                    if say(&frames, self.notification("terminated", error)).await {
                        say(&frames, self.response()).await;
                    }
                    return;
                }
                item = self.items.next() => match item {
                    Some(MilestoneFollowItem::Milestone { event, cursor }) => {
                        let mut event = occurrence(event);
                        event.insert("cursor".to_owned(), Value::from(cursor.clone()));
                        event.insert("name".to_owned(), Value::from(self.name));
                        self.cursor = cursor;
                        self.notification("event", Value::Object(event))
                    }
                    Some(MilestoneFollowItem::Position { cursor }) => {
                        self.cursor = cursor;
                        continue;
                    }
                    Some(MilestoneFollowItem::Gap { cursor }) => {
                        self.cursor = cursor;
                        self.active(true)
                    }
                    None => {
                        say(&frames, self.response()).await;
                        return;
                    }
                },
                () = sleep(left) => {
                    self.notification("heartbeat", json!({ "cursor": self.cursor }))
                }
                _ = keepalive.tick() => {
                    if !say(&frames, Bytes::from_static(b": keepalive\n\n")).await {
                        return;
                    }
                    continue;
                }
            };
            if !say(&frames, next).await {
                return;
            }
            said_at = clock();
        }
    }
}

fn streamed_response(body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    set(response.headers_mut(), "content-type", "text/event-stream");
    response
}

/// Ends once the client's session is no longer valid, or that cannot be told.
fn session_end(sign_in: &Answering, scope: &McpInvocationScope) -> BoxFuture<'static, ()> {
    let id = scope
        .client
        .as_ref()
        .map(|client| client.session_id.clone());
    let Some(id) = id else {
        return Box::pin(std::future::pending());
    };
    let Answering::Ortresd(routes) = sign_in else {
        return Box::pin(std::future::ready(()));
    };
    let auth = routes.auth().clone();
    Box::pin(async move {
        if let Err(error) = auth.sessions().await_invalidation(&id, None).await {
            tracing::error!(error = error.tag(), "could not check a stream's session");
        }
    })
}

fn principal(scope: &McpInvocationScope) -> Result<&str, Refusal> {
    let client = scope.client.as_ref();
    client
        .map(|client| client.session_id.as_str())
        .ok_or_else(|| {
            Refusal::new(
                FORBIDDEN,
                "Webhook delivery needs an outside client's sign-in",
            )
        })
}

async fn subscribe(
    events: &McpEvents,
    params: &Value,
    scope: &McpInvocationScope,
    ends: BoxFuture<'static, ()>,
) -> Result<Value, Refusal> {
    let request = EventRequest::read(params, scope)?;
    let delivery = request.params.get("delivery").and_then(Value::as_object);
    let delivery = delivery.ok_or_else(bad_parameters)?;
    let cursor = request.cursor()?;
    let max_age_ms = optional(request.params, "maxAgeMs", natural)?
        .map(|age| i64::try_from(age).unwrap_or(i64::MAX));
    let ttl_ms = optional(request.params, "ttlMs", |value| {
        (value.is_null() || natural(value).is_some()).then_some(value)
    })?;
    let principal = principal(scope)?;
    let name = request.name;
    let arguments = &request.arguments;
    let decode = move || filter_of(name, arguments).map_err(Refusal::invalid);
    let hub = events.hub.clone();
    let from = cursor.clone();
    let open = move |filter: Value| -> Opened {
        hub.follow(&MilestoneReadOptions {
            cursor: from.clone(),
            max_age_ms,
            filter: Some(filter),
        })
    };
    let subscribed = events.webhooks()?.subscribe(
        principal,
        Subscribe {
            request: Request {
                name,
                arguments,
                delivery,
            },
            cursor: cursor.as_deref(),
            ttl_ms,
            decode: &decode,
            open: &open,
            ends,
        },
    );
    Ok(completed(subscribed.await?))
}

fn unsubscribe(
    events: &McpEvents,
    params: &Value,
    scope: &McpInvocationScope,
) -> Result<Value, Refusal> {
    let request = EventRequest::read(params, scope)?;
    let delivery = request.params.get("delivery").and_then(Value::as_object);
    let delivery = delivery.ok_or_else(bad_parameters)?;
    let request = Request {
        name: request.name,
        arguments: &request.arguments,
        delivery,
    };
    let principal = principal(scope)?;
    events.webhooks()?.unsubscribe(principal, &request)?;
    Ok(completed(json!({})))
}

/// What a request of this revision is answered with.
enum Reply {
    Message(StatusCode, String),
    Stream(Body),
    Accepted,
}

impl McpEndpoint {
    pub(super) async fn stateless(
        &self,
        sign_in: &Answering,
        scope: McpInvocationScope,
        parts: Parts,
        body: Body,
    ) -> Result<Response<Body>, Box<(Parts, Body)>> {
        let kind = header(&parts.headers, "content-type").unwrap_or_default();
        let kind = kind.split(';').next().unwrap_or_default().trim();
        if !kind.eq_ignore_ascii_case("application/json") {
            return Ok(status(StatusCode::UNSUPPORTED_MEDIA_TYPE));
        }
        let accept = header(&parts.headers, "accept");
        if accept.is_none_or(accept_refuses) {
            return Ok(status(StatusCode::NOT_ACCEPTABLE));
        }
        let body = match timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY_BYTES)).await {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return Ok(status(StatusCode::BAD_REQUEST)),
            Err(_) => return Ok(status(StatusCode::REQUEST_TIMEOUT)),
        };
        if opens_a_session(&body) {
            return Err(Box::new((parts, Body::from(body))));
        }
        let scope = Arc::new(scope);
        let encoding = header(&parts.headers, "accept-encoding");
        let reply = self.reply(sign_in, &scope, &parts.headers, &body).await;
        let response = match reply {
            Reply::Message(code, text) => {
                write(code, (text + "\n").into_bytes(), false, encoding).await
            }
            Reply::Stream(body) => streamed_response(body),
            Reply::Accepted => write(StatusCode::ACCEPTED, Vec::new(), false, None).await,
        };
        Ok(linked(response, link_expires_at(&scope)))
    }

    async fn reply(
        &self,
        sign_in: &Answering,
        scope: &Arc<McpInvocationScope>,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Reply {
        let refused = |code: StatusCode, id: &Value, error: Value| {
            Reply::Message(code, error_message(id, &error))
        };
        let Ok(message) = serde_json::from_slice::<Value>(body) else {
            let error =
                json!({ "code": PARSE_ERROR, "message": "Parse error", "_tag": "ParseError" });
            return refused(StatusCode::OK, &Value::Null, error);
        };
        let id = message.get("id");
        let named = id.filter(|id| id.is_string() || id.is_number());
        let method = message["method"].as_str();
        let is_json_rpc = message["jsonrpc"] == "2.0" && (id.is_none() || named.is_some());
        let Some(method) = method.filter(|_| is_json_rpc) else {
            let error = json!({
                "code": INVALID_REQUEST,
                "message": "Invalid Request",
                "_tag": "InvalidRequest",
            });
            return refused(StatusCode::OK, named.unwrap_or(&Value::Null), error);
        };
        let Some(id) = named else {
            return Reply::Accepted;
        };
        let params = &message["params"];
        if let Some((code, refusal)) = admit(headers, method, params) {
            return refused(code, id, refusal.wire());
        }
        let answered = match method {
            "server/discover" => return Reply::Message(StatusCode::OK, discover(id, scope)),
            "events/list" => match params.get("cursor") {
                None => Ok(completed(json!({ "events": listed(scope) }))),
                Some(_) => Err(Refusal::invalid("Unknown cursor")),
            },
            "events/poll" => poll(&self.events, params, scope),
            "events/stream" => {
                let ends = session_end(sign_in, scope);
                let text = match open_stream(&self.events, id, params, scope, ends) {
                    Ok(push) => {
                        let (frames, mut received) = mpsc::channel(1);
                        let clock = Arc::clone(&self.events.clock);
                        let sleep = Arc::clone(&self.events.sleep);
                        tokio::spawn(push.deliver(frames, clock, sleep));
                        let received =
                            futures::stream::poll_fn(move |context| received.poll_recv(context));
                        return Reply::Stream(Body::from_stream(received));
                    }
                    Err(refusal) => error_message(id, &refusal.wire()),
                };
                return Reply::Stream(Body::from(frame(&text)));
            }
            "events/subscribe" => {
                let ends = session_end(sign_in, scope);
                subscribe(&self.events, params, scope, ends).await
            }
            "events/unsubscribe" => unsubscribe(&self.events, params, scope),
            "tools/list"
            | "tools/call"
            | "prompts/list"
            | "prompts/get"
            | "resources/list"
            | "resources/templates/list"
            | "resources/read"
            | "completion/complete"
            | "resources/directory/read"
            | "skills/list"
            | "skills/get" => {
                return self.shared(scope, headers, id, message.clone()).await;
            }
            _ => return method_not_found(id, method),
        };
        match answered {
            Ok(result) => Reply::Message(StatusCode::OK, result_message(id, &result)),
            Err(refusal) => refused(StatusCode::OK, id, refusal.wire()),
        }
    }

    /// What a session is asked too, answered as there.
    async fn shared(
        &self,
        scope: &Arc<McpInvocationScope>,
        headers: &HeaderMap,
        id: &Value,
        mut message: Value,
    ) -> Reply {
        // The request metadata is this revision's; what is left is what a session sends.
        if let Some(params) = message["params"].as_object_mut() {
            params.remove("_meta");
        }
        let text = message.to_string();
        let asked = match read(message) {
            Message::Request { asked, .. } => asked,
            _ => None,
        };
        let said = match asked {
            Some(Asked::Tools) => self.list(scope, headers).await.map(|list| {
                let list = serde_json::from_str(&list).unwrap_or_default();
                Said::Result(cached(list).to_string())
            }),
            Some(Asked::Call { tool, arguments }) => {
                let unknown = format!("Tool '{tool}' not found");
                let said = self.call(scope, &tool, arguments).await;
                said.map(|said| completed_said(told_in_result(said, &unknown)))
            }
            Some(Asked::Empty(entries)) => {
                Some(Said::Result(cached(json!({ entries: [] })).to_string()))
            }
            Some(Asked::UnknownCursor) => Some(Said::Error {
                code: INVALID_PARAMS,
                message: "Unknown cursor".to_owned(),
            }),
            _ => None,
        };
        let said = said.unwrap_or_else(|| match without_node::request_answer(text.as_bytes()) {
            Ok(result) => completed_said(Said::Result(result.to_owned())),
            Err((code, message)) => Said::Error { code, message },
        });
        let text = match said {
            Said::Result(result) => format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#),
            Said::Error { code, message } => {
                error_message(id, &json!({ "code": code, "message": message }))
            }
        };
        Reply::Message(StatusCode::OK, text)
    }
}

/// This revision tells a refused call of a tool that exists in its result.
fn told_in_result(said: Said, unknown: &str) -> Said {
    match said {
        Said::Error { message, .. } if message != unknown => {
            let content = json!([{ "type": "text", "text": message }]);
            Said::Result(json!({ "content": content, "isError": true }).to_string())
        }
        said => said,
    }
}

fn completed_said(said: Said) -> Said {
    match said {
        Said::Result(result) => {
            let result = serde_json::from_str(&result).unwrap_or_default();
            let result = completed(result);
            Said::Result(stringify(&result).unwrap_or_else(|_| result.to_string()))
        }
        error @ Said::Error { .. } => error,
    }
}

fn method_not_found(id: &Value, method: &str) -> Reply {
    let error = json!({
        "code": METHOD_NOT_FOUND,
        "message": format!("Method not found: {method}"),
        "_tag": "MethodNotFound",
    });
    Reply::Message(StatusCode::NOT_FOUND, error_message(id, &error))
}

fn discover(id: &Value, scope: &McpInvocationScope) -> String {
    // No `subscriptions/listen` here, so no list is said to change.
    let result = cached(json!({
        "capabilities": {
            "logging": {},
            "completions": {},
            "tools": { "listChanged": false },
            "extensions": { "io.modelcontextprotocol/events": {} },
            "events": {},
        },
        "supportedVersions": [PROTOCOL_VERSION, STATELESS_VERSION],
    }));
    let text = result_message(id, &result);
    server_instructions_for(scope)
        .and_then(|instructions| with_server_instructions(text.as_bytes(), instructions))
        .and_then(|text| String::from_utf8(text).ok())
        .map_or(text, |text| text.trim_end().to_owned())
}

//! `/mcp` while this process runs the threads. Who opened a session owns it (`sessions`): one that
//! was opened here is refused, cancelled and ended here, and what this process cannot answer goes
//! on in a session of its own in Node. A session it does not know is Node's, or nobody's. Node
//! checks the credential of every request and words that refusal, except of a client's while
//! ortresd owns sign-in (`caller`). Without Node, `without_node` words what it would have answered.

use std::borrow::Cow;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::thread_management_service::ThreadManagement;
use ortres_provider::provider_acp::server_adapter::compact_tool_output::compact_t3_mcp_tool_output;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::server_mcp_session::MCP_TOOL_EXPOSURE_HEADER;
use ortres_shared::js_json::stringify;
use ortres_store::tool_output_attachments::HTML_RENDER_TOOL_NAME;
use serde_json::{Map, Value, json};
use tokio::time::timeout;

use super::caller::{Caller, identify};
use super::mcp_invocation_context::{LINK_EXPIRES_AT_HEADER, McpInvocationScope};
use super::mcp_server_instructions::{server_instructions_for, with_server_instructions};
use super::messages::{
    Admission, Asked, INVALID_PARAMS, Judged, MAX_BODY_BYTES, METHOD_NOT_FOUND, Message,
    PROTOCOL_VERSION, VERSION_HEADER, admit, header, judge, read,
};
use super::sessions::{Session, Sessions, Stopped};
use super::stateless::{self, McpEvents};
use super::tool_handler::{McpHost, ToolCall, ToolHandler, ToolOutcome};
use super::tool_listing::{self, AdvertisedTool};
use super::toolkits::preview::input as preview_input;
use super::{linked_call, tool_table, without_node};
use crate::assets::asset_route::encoded_body;
use crate::auth::owner::Answering;
use crate::mcp_tools::TOOL_SEARCH;
use crate::peer::remote_delegation;
use crate::proxy::status;

pub const PATH: &str = "/mcp";

/// Where an agent on this machine reaches [`PATH`] of this process, once it listens.
pub static LOCAL_ENDPOINT: OnceLock<String> = OnceLock::new();

/// Has Node answer a request.
pub type Forward = dyn Fn(Parts, Body) -> BoxFuture<'static, Response<Body>> + Send + Sync;

const SESSION_HEADER: &str = "mcp-session-id";
/// The client's name for the session of a request that Node gets, whose own the client never sees.
const CLIENT_SESSION_HEADER: &str = "x-ortresd-mcp-session";
/// Node's `requestTimeout`.
pub(super) const BODY_TIMEOUT: Duration = Duration::from_secs(300);
/// The request that opens a session is kept with it. Node opens one that says more.
const MAX_INITIALIZE_BYTES: usize = 16 * 1024;
const LIST_CHANGED: &str =
    r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}"#;
/// Node reports a refused argument of these in a result of their own.
const IMAGE_TOOLS: [&str; 3] = ["device_screenshot", "html_preview", "preview_snapshot"];
const MAX_NAMED_ARGUMENTS: usize = 5;
const MAX_ARGUMENT_NAME_UNITS: usize = 64;

/// The version Node states, which is that of its package.
pub(super) static SERVER_VERSION: LazyLock<String> = LazyLock::new(|| {
    let package = include_str!("../../../../../apps/server/package.json");
    let package: Value = serde_json::from_str(package).unwrap_or_default();
    let version = package.get("version").and_then(Value::as_str);
    version.unwrap_or_default().to_owned()
});

/// What a client is told of a failure the tool does not declare.
static DEFECT_RESULT: LazyLock<Value> = LazyLock::new(|| {
    let text = "Tool execution failed due to an internal server error.";
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
});

pub struct McpEndpoint {
    host: Arc<McpHost>,
    sessions: Sessions,
    pub(super) events: McpEvents,
}

pub(super) enum Said {
    /// As JSON.
    Result(String),
    Error {
        code: i32,
        message: String,
    },
}

struct Answer {
    /// As JSON.
    id: String,
    said: Result<Said, Stopped>,
    list_changes: u64,
}

/// The `CallToolResult`; `None` for a call that Node answers.
pub fn call_result(outcome: ToolOutcome) -> Option<Value> {
    let text = |value: &Value| Some(json!([{ "type": "text", "text": stringify(value).ok()? }]));
    let result = match outcome {
        ToolOutcome::ToNode => return None,
        ToolOutcome::Success(value) => text(&value).map(
            |content| json!({ "content": content, "structuredContent": value, "isError": false }),
        ),
        ToolOutcome::Content {
            content,
            structured,
        } => Some(json!({ "content": content, "structuredContent": structured, "isError": false })),
        ToolOutcome::ContentError {
            content,
            structured,
        } => Some(json!({ "content": content, "structuredContent": structured, "isError": true })),
        ToolOutcome::Failure(failure) => {
            text(&failure).map(|content| json!({ "content": content, "isError": true }))
        }
        ToolOutcome::ErrorText(message) => {
            Some(json!({ "content": [{ "type": "text", "text": message }], "isError": true }))
        }
        ToolOutcome::Defect => None,
    };
    Some(result.unwrap_or_else(|| DEFECT_RESULT.clone()))
}

/// Records what a thread's tool did, for an adapter whose agent reports the call without it.
struct Capture<'a> {
    results: McpProviderSessions,
    thread_id: &'a str,
    provider_session_id: &'a str,
    epoch: u64,
}

impl<'a> Capture<'a> {
    fn begin(results: Option<McpProviderSessions>, scope: &'a McpInvocationScope) -> Option<Self> {
        let (results, thread) = (results?, scope.thread.as_ref()?);
        Some(Self {
            epoch: results.tool_result_epoch(&thread.thread_id),
            thread_id: &thread.thread_id,
            provider_session_id: &thread.provider_session_id,
            results,
        })
    }

    fn record(&self, tool: &str, input: &Value, result: &Value) {
        if let Some(output) = compact_t3_mcp_tool_output(Some(tool), Some(result)) {
            self.keep(tool, input, &Value::Object(output));
        }
    }

    fn keep(&self, tool: &str, input: &Value, output: &Value) {
        self.results.record_tool_result(
            self.thread_id,
            tool,
            input,
            output,
            Some(self.provider_session_id),
            Some(self.epoch),
        );
    }
}

/// As `cutText` in McpHttpServer.ts.
fn cut_name(name: &str) -> Cow<'_, str> {
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() <= MAX_ARGUMENT_NAME_UNITS {
        return Cow::Borrowed(name);
    }
    let mut kept: Vec<u16> = units.into_iter().take(MAX_ARGUMENT_NAME_UNITS).collect();
    // Not half a character.
    if kept
        .last()
        .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
    {
        kept.pop();
    }
    Cow::Owned(String::from_utf16_lossy(&kept) + "\u{2026}")
}

/// Why a tool refuses arguments that no handler took: one it does not list, else a wrong value.
pub fn argument_refusal(
    tool: &AdvertisedTool,
    names: &[String],
    schema: Option<&Value>,
    arguments: &Map<String, Value>,
    of_preview: Option<&preview_input::Refusal>,
) -> Option<String> {
    let name = tool.listed.name.as_str();
    unknown_arguments(tool, names).or_else(|| {
        let wrong = without_node::invalid_argument(schema?, arguments);
        let wrong = wrong.or_else(|| match of_preview {
            Some(preview_input::Refusal::Arguments(wrong)) => Some(wrong.clone()),
            _ => None,
        })?;
        Some(format!("Invalid parameters for tool '{name}': {wrong}"))
    })
}

/// `advertisedArgumentsOnly`: the refusal of arguments that the tool does not list. Node checks
/// this before any value. `None` when there is none, or when only Node can word it.
fn unknown_arguments(tool: &AdvertisedTool, arguments: &[String]) -> Option<String> {
    let entry: Value = serde_json::from_str(&tool.entry).ok()?;
    let properties = entry.get("inputSchema")?.get("properties");
    let accepted: Vec<&str> = properties
        .and_then(Value::as_object)
        .map(|properties| properties.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let mut unknown: Vec<&str> = arguments
        .iter()
        .map(String::as_str)
        .filter(|name| !accepted.contains(name))
        .collect();
    // JavaScript drops it from a record.
    if unknown.is_empty() || unknown.contains(&"__proto__") {
        return None;
    }
    // JavaScript lists the keys that are array indexes first.
    unknown.sort_by_key(|name| {
        let index = name.parse::<u32>().ok();
        index
            .filter(|index| *index != u32::MAX && index.to_string() == *name)
            .map_or((1, 0), |index| (0, index))
    });
    let named: Option<Vec<String>> = unknown
        .iter()
        .take(MAX_NAMED_ARGUMENTS)
        .map(|name| stringify(&Value::from(cut_name(name))).ok())
        .collect();
    let more = match unknown.len().saturating_sub(MAX_NAMED_ARGUMENTS) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let accepted = match accepted.join(", ") {
        accepted if accepted.is_empty() => "none".to_owned(),
        accepted => accepted,
    };
    Some(format!(
        "Invalid parameters for tool '{}': Unknown argument{} {}{more}. Accepted arguments: {accepted}.",
        tool.listed.name,
        if unknown.len() == 1 { "" } else { "s" },
        named?.join(", "),
    ))
}

pub(super) fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// Every answer to a linked client says when its link ends.
pub(super) fn linked(mut response: Response<Body>, expires_at: Option<i64>) -> Response<Body> {
    if let Some(expires) = expires_at.and_then(|at| crate::iso::format(at as f64)) {
        set(response.headers_mut(), LINK_EXPIRES_AT_HEADER, &expires);
    }
    response
}

pub(super) fn link_expires_at(scope: &McpInvocationScope) -> Option<i64> {
    scope.client.as_ref()?.link_expires_at
}

fn refuse(code: StatusCode, scope: &McpInvocationScope) -> Response<Body> {
    linked(status(code), link_expires_at(scope))
}

/// Opens a session in Node as the client did here, with the credential of the request at hand.
/// Fails with Node's answer, which also refuses that request.
async fn open_in_node(
    session: &Session,
    parts: &Parts,
    forward: &Forward,
) -> Result<String, Box<Response<Body>>> {
    let (mut opening, ()) = Request::new(()).into_parts();
    opening.method = Method::POST;
    opening.uri = Uri::from_static(PATH);
    opening.headers = parts.headers.clone();
    for name in [
        SESSION_HEADER,
        VERSION_HEADER,
        "accept-encoding",
        "content-encoding",
        "expect",
        "mcp-method",
        "mcp-name",
        "transfer-encoding",
    ] {
        opening.headers.remove(name);
    }
    let length = session.initialize.len().to_string();
    for (name, value) in [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("content-length", length.as_str()),
    ] {
        set(&mut opening.headers, name, value);
    }
    let response = forward(opening, Body::from(session.initialize.clone())).await;
    match header(response.headers(), SESSION_HEADER).map(str::to_owned) {
        Some(opened) => {
            // Read to its end, so that the connection can serve again.
            let _ = to_bytes(response.into_body(), MAX_BODY_BYTES).await;
            Ok(opened)
        }
        None => Err(Box::new(response)),
    }
}

/// Marks a request to a server without Node, which has no session there.
#[derive(Clone)]
struct Alone;

/// In place of [`Forward`] without Node.
async fn refuse_alone(parts: Parts, body: Body) -> Response<Body> {
    if parts.method != Method::POST {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if header(&parts.headers, "accept").is_some_and(accept_refuses) {
        return status(StatusCode::NOT_ACCEPTABLE);
    }
    let Ok(body) = to_bytes(body, MAX_BODY_BYTES).await else {
        return status(StatusCode::BAD_REQUEST);
    };
    let version = header(&parts.headers, VERSION_HEADER).map(str::to_owned);
    let refusal = without_node::body_refusal(version.as_deref(), &body);
    let code = refusal.status;
    let protocol_version = refusal.protocol_version;
    let encoding = header(&parts.headers, "accept-encoding");
    let mut response = write(code, refusal.body.into_bytes(), false, encoding).await;
    if protocol_version {
        set(response.headers_mut(), VERSION_HEADER, PROTOCOL_VERSION);
    }
    response
}

pub(super) fn accept_refuses(accept: &str) -> bool {
    let mut json = false;
    let mut events = false;
    for range in accept.split(',') {
        let mut parts = range.split(';');
        let kind = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        let mut quality = 1.0_f32;
        for parameter in parts {
            if let Some((name, value)) = parameter.split_once('=')
                && name.trim().eq_ignore_ascii_case("q")
            {
                quality = value.trim().parse::<f32>().unwrap_or(0.0);
            }
        }
        if quality <= 0.0 {
            continue;
        }
        json |= kind == "application/json";
        events |= kind == "text/event-stream";
    }
    !(json && events)
}

/// Has Node answer a request, in the session it keeps for this one.
async fn to_node(
    session: Option<&Session>,
    mut parts: Parts,
    body: Body,
    forward: &Forward,
) -> Response<Body> {
    if let Some(session) = session
        && parts.extensions.get::<Alone>().is_none()
    {
        let opening = || open_in_node(session, &parts, forward);
        let opened = session.in_node.get_or_try_init(opening).await;
        match opened {
            Ok(in_node) => name_session(&mut parts.headers, session, in_node),
            Err(refusal) => return *refusal,
        }
    }
    forward(parts, body).await
}

fn name_session(headers: &mut HeaderMap, session: &Session, in_node: &str) {
    set(headers, SESSION_HEADER, in_node);
    set(headers, CLIENT_SESSION_HEADER, &session.id);
}

impl McpEndpoint {
    pub fn new(host: McpHost) -> Self {
        Self {
            host: Arc::new(host),
            sessions: Sessions::default(),
            events: McpEvents::default(),
        }
    }

    /// Answers a request to [`PATH`].
    pub async fn serve(
        &self,
        sign_in: &Answering,
        peer: IpAddr,
        mut parts: Parts,
        body: Body,
        forward: &Forward,
    ) -> Response<Body> {
        let is_alone = self.host.node.answers_here();
        let refuse_alone = |parts: Parts, body: Body| refuse_alone(parts, body).boxed();
        let forward: &Forward = if is_alone { &refuse_alone } else { forward };
        if is_alone {
            parts.extensions.insert(Alone);
        }
        let known = [
            Method::GET,
            Method::PUT,
            Method::PATCH,
            Method::OPTIONS,
            Method::POST,
            Method::DELETE,
        ];
        if !known.contains(&parts.method) {
            return forward(parts, body).await;
        }
        // Before the credential, as Node does.
        if parts.headers.contains_key("origin") {
            return status(StatusCode::FORBIDDEN);
        }
        let caller = match identify(sign_in, peer, &parts).await {
            Ok(caller) => caller.without_node(&self.host.node, &parts).await,
            Err(refusal) => Err(refusal),
        };
        let caller = match caller {
            Ok(caller) => caller,
            Err(refusal) => return *refusal,
        };
        let caller = &caller;
        if parts.method != Method::POST && parts.method != Method::DELETE {
            let Some(scope) = self.scope(caller, &parts).await else {
                return forward(parts, body).await;
            };
            let mut response = refuse(StatusCode::METHOD_NOT_ALLOWED, &scope);
            set(response.headers_mut(), "allow", "POST, DELETE");
            return response;
        }
        // Before the session, whose header this revision ignores.
        let mut body = body;
        if is_alone
            && parts.method == Method::POST
            && let Some(scope) = self.scope(caller, &parts).await
            && stateless::takes(&parts.headers, &scope)
        {
            match self.stateless(sign_in, scope, parts, body).await {
                Ok(response) => return response,
                Err(of_a_session) => (parts, body) = *of_a_session,
            }
        }
        let session = header(&parts.headers, SESSION_HEADER).and_then(|id| self.sessions.find(id));
        if session.is_none() && parts.headers.contains_key(SESSION_HEADER) {
            if !is_alone {
                return forward(parts, body).await;
            }
            if parts.method == Method::POST
                && let Ok(body) = to_bytes(body, MAX_BODY_BYTES).await
                && let Ok(Value::Array(batch)) = serde_json::from_slice::<Value>(&body)
                && !batch.is_empty()
            {
                return status(StatusCode::BAD_REQUEST);
            }
            return status(StatusCode::NOT_FOUND);
        }
        if parts.method == Method::DELETE {
            return self.end(caller, session, parts, body, forward).await;
        }
        match judge(&parts.headers) {
            Judged::Unusual => to_node(session.as_deref(), parts, body, forward).await,
            Judged::Refused(code) => match self.scope(caller, &parts).await {
                Some(scope) => refuse(code, &scope),
                None => to_node(session.as_deref(), parts, body, forward).await,
            },
            Judged::Plain => {
                let body = match timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY_BYTES)).await {
                    Ok(Ok(body)) => body,
                    Ok(Err(_)) => return status(StatusCode::BAD_REQUEST),
                    Err(_) => return status(StatusCode::REQUEST_TIMEOUT),
                };
                self.message(caller, session, parts, body, forward).await
            }
        }
    }

    async fn scope(&self, caller: &Caller, parts: &Parts) -> Option<McpInvocationScope> {
        caller.scope(&self.host.node, parts).await
    }

    async fn end(
        &self,
        caller: &Caller,
        session: Option<Arc<Session>>,
        mut parts: Parts,
        body: Body,
        forward: &Forward,
    ) -> Response<Body> {
        let Some(scope) = self.scope(caller, &parts).await else {
            return forward(parts, body).await;
        };
        let agreed = !parts.headers.contains_key(VERSION_HEADER)
            || header(&parts.headers, VERSION_HEADER) == Some(PROTOCOL_VERSION);
        let Some(session) = session.filter(|_| agreed) else {
            return refuse(StatusCode::BAD_REQUEST, &scope);
        };
        if !self.sessions.end(&session.id) {
            return refuse(StatusCode::NOT_FOUND, &scope);
        }
        if let Some(in_node) = session.in_node.get() {
            name_session(&mut parts.headers, &session, in_node);
            forward(parts, body).await;
        }
        refuse(StatusCode::NO_CONTENT, &scope)
    }

    async fn message(
        &self,
        caller: &Caller,
        session: Option<Arc<Session>>,
        parts: Parts,
        body: Bytes,
        forward: &Forward,
    ) -> Response<Body> {
        let own = session.as_deref();
        // Also one that only this parser does not take.
        let Ok(message) = serde_json::from_slice::<Value>(&body) else {
            return to_node(own, parts, Body::from(body), forward).await;
        };
        let version = header(&parts.headers, VERSION_HEADER);
        match admit(version, own.is_some(), &message) {
            Admission::Accepted => {}
            Admission::Node => return to_node(own, parts, Body::from(body), forward).await,
            Admission::Refused(refusal) => {
                let Some(scope) = self.scope(caller, &parts).await else {
                    return to_node(own, parts, Body::from(body), forward).await;
                };
                let Some(text) = refusal.body else {
                    return refuse(refusal.status, &scope);
                };
                let encoding = header(&parts.headers, "accept-encoding");
                let response = write(refusal.status, text.into_bytes(), false, encoding).await;
                return linked(response, link_expires_at(&scope));
            }
        }
        match (read(message), own) {
            (
                Message::Request {
                    id,
                    asked: Some(Asked::Open),
                },
                None,
            ) if body.len() <= MAX_INITIALIZE_BYTES => {
                self.open(caller, &id, parts, body, forward).await
            }
            (Message::Request { id, asked }, Some(own)) => {
                self.request(caller, own, (id, asked), parts, body, forward)
                    .await
            }
            (
                message @ (Message::Cancelled(_) | Message::Notification | Message::Response),
                Some(own),
            ) => {
                self.notified(caller, own, message, parts, body, forward)
                    .await
            }
            _ => to_node(own, parts, Body::from(body), forward).await,
        }
    }

    async fn open(
        &self,
        caller: &Caller,
        id: &str,
        parts: Parts,
        body: Bytes,
        forward: &Forward,
    ) -> Response<Body> {
        let Some(scope) = self.scope(caller, &parts).await else {
            return forward(parts, Body::from(body)).await;
        };
        let result = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "logging": {}, "tools": { "listChanged": true }, "completions": {} },
            "serverInfo": { "name": "Ortres", "version": *SERVER_VERSION },
        });
        let text = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#) + "\n";
        let text = server_instructions_for(&scope)
            .and_then(|instructions| with_server_instructions(text.as_bytes(), instructions))
            .unwrap_or_else(|| text.into_bytes());
        let encoding = header(&parts.headers, "accept-encoding");
        let mut response = write(StatusCode::OK, text, false, encoding).await;
        let session = self.sessions.open(body);
        set(response.headers_mut(), SESSION_HEADER, &session.id);
        set(response.headers_mut(), VERSION_HEADER, PROTOCOL_VERSION);
        linked(response, link_expires_at(&scope))
    }

    /// Takes a message that asks for no answer.
    async fn notified(
        &self,
        caller: &Caller,
        session: &Session,
        message: Message,
        parts: Parts,
        body: Bytes,
        forward: &Forward,
    ) -> Response<Body> {
        let Some(scope) = self.scope(caller, &parts).await else {
            return to_node(Some(session), parts, Body::from(body), forward).await;
        };
        // One that is not running here can be a long one, which Node got unread.
        if let Message::Cancelled(request) = &message
            && !self.sessions.cancel(&session.id, request)
            && session.in_node.initialized()
        {
            return to_node(Some(session), parts, Body::from(body), forward).await;
        }
        let mut response = write(StatusCode::ACCEPTED, Vec::new(), false, None).await;
        if message != Message::Response {
            set(response.headers_mut(), VERSION_HEADER, PROTOCOL_VERSION);
        }
        linked(response, link_expires_at(&scope))
    }

    async fn request(
        &self,
        caller: &Caller,
        session: &Session,
        (id, asked): (String, Option<Asked>),
        parts: Parts,
        body: Bytes,
        forward: &Forward,
    ) -> Response<Body> {
        let Some(mut running) = self.sessions.start(&session.id, &id) else {
            // It ended meanwhile, so Node knows it as little.
            return if self.host.node.answers_here() {
                status(StatusCode::NOT_FOUND)
            } else {
                forward(parts, Body::from(body)).await
            };
        };
        let encoding = header(&parts.headers, "accept-encoding").map(str::to_owned);
        let changes = self.host.list_changes();
        let expires_at = OnceLock::new();
        let work = async {
            let said = match asked {
                Some(asked) => self.answer(caller, &parts, asked, &expires_at).await,
                None => None,
            };
            match said {
                Some(said) => Ok(said),
                None if self.host.node.answers_here() => {
                    Ok(match without_node::request_answer(&body) {
                        Ok(result) => Said::Result(result.to_owned()),
                        Err((code, message)) => Said::Error { code, message },
                    })
                }
                None => {
                    let response = to_node(Some(session), parts, Body::from(body), forward);
                    Err(Box::new(response.await))
                }
            }
        };
        // Node also stops what it runs for a request that is dropped.
        let said = tokio::select! {
            biased;
            stopped = running.stopped() => Err(stopped),
            worked = work => match worked {
                Ok(said) => Ok(said),
                Err(response) => return *response,
            },
        };
        let answer = Answer {
            id,
            said,
            list_changes: self.host.list_changes().saturating_sub(changes),
        };
        let response = respond(answer, encoding.as_deref()).await;
        linked(response, expires_at.get().copied())
    }

    /// `None` leaves the request to Node.
    async fn answer(
        &self,
        caller: &Caller,
        parts: &Parts,
        asked: Asked,
        expires_at: &OnceLock<i64>,
    ) -> Option<Said> {
        let scope = Arc::new(self.scope(caller, parts).await?);
        if let Some(at) = link_expires_at(&scope) {
            let _ = expires_at.set(at);
        }
        Some(match asked {
            // Only without a session.
            Asked::Open => return None,
            Asked::Ping => Said::Result("{}".to_owned()),
            Asked::Empty(entries) => Said::Result(format!(r#"{{"{entries}":[]}}"#)),
            Asked::UnknownCursor => Said::Error {
                code: INVALID_PARAMS,
                message: "Unknown cursor".to_owned(),
            },
            Asked::UnknownMethod(method) => Said::Error {
                code: METHOD_NOT_FOUND,
                message: format!("Method not found: {method}"),
            },
            Asked::Tools => Said::Result(self.list(&scope, &parts.headers).await?),
            Asked::Call { tool, arguments } => self.call(&scope, &tool, arguments).await?,
        })
    }

    pub(super) async fn list(
        &self,
        scope: &McpInvocationScope,
        headers: &HeaderMap,
    ) -> Option<String> {
        let deferring = scope
            .thread
            .as_ref()
            .filter(|_| header(headers, MCP_TOOL_EXPOSURE_HEADER) == Some("deferred"));
        let entries: Vec<&str> = tool_listing::advertised()
            .await?
            .iter()
            .filter(|tool| {
                tool.is_visible(scope)
                    && match deferring {
                        Some(thread) => self
                            .host
                            .is_listed(&thread.provider_session_id, &tool.listed.name),
                        None => tool.listed.name != TOOL_SEARCH,
                    }
            })
            .map(|tool| tool.entry.as_str())
            .collect();
        Some(format!(r#"{{"tools":[{}]}}"#, entries.join(",")))
    }

    pub(super) async fn call(
        &self,
        scope: &Arc<McpInvocationScope>,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Option<Said> {
        let tools = tool_listing::advertised().await?;
        let tool = tools.iter().find(|tool| tool.listed.name == name);
        let Some(tool) = tool.filter(|tool| tool.is_visible(scope)) else {
            return Some(Said::Error {
                code: INVALID_PARAMS,
                message: format!("Tool '{name}' not found"),
            });
        };
        // `html_render` keeps its own record.
        let threads = self
            .host
            .threads()
            .filter(|_| name != HTML_RENDER_TOOL_NAME);
        let results = threads.as_ref().map(|it| it.mcp_sessions.clone());
        let capture = Capture::begin(results, scope);
        let input = capture.is_some().then(|| Value::Object(arguments.clone()));
        let captured = capture.zip(input);
        let names: Vec<String> = arguments.keys().cloned().collect();
        let handler = tool_table::handler(name);
        // Kept only where nobody else answers what the tool leaves to Node.
        let is_alone = self.host.node.answers_here();
        if is_alone
            && let Some(threads) = &threads
            && let Some(target) = linked_call::target(name, scope, &arguments)
        {
            let threads = threads.runtime.threads.management();
            let linked = Self::call_linked(scope, tool, &threads, target, arguments).await;
            return Some(match linked {
                Err(message) => {
                    if let Some((capture, input)) = captured {
                        capture.keep(name, &input, &json!({ "isError": true }));
                    }
                    let code = INVALID_PARAMS;
                    Said::Error { code, message }
                }
                Ok(result) => {
                    if let Some((capture, input)) = captured {
                        capture.record(name, &input, &result);
                    }
                    let result = stringify(&result).unwrap_or_else(|_| DEFECT_RESULT.to_string());
                    Said::Result(result)
                }
            });
        }
        let mut unanswered = is_alone.then(|| arguments.clone());
        let mut result = match handler {
            Some(handler) => self.run(scope, name, handler, arguments).await,
            None => None,
        };
        let schema = (is_alone && result.is_none()).then(|| without_node::input_schema(tool));
        let schema = schema.flatten();
        if let (Some(handler), Some(schema), Some(arguments)) = (handler, &schema, &mut unanswered)
            && let Some(decoded) = without_node::as_decoded(schema, arguments)
        {
            *arguments = decoded.clone();
            result = self.run(scope, name, handler, decoded).await;
        }
        if let Some(result) = result {
            if let Some((capture, input)) = captured {
                capture.record(name, &input, &result);
            }
            // The tool ran, so Node must not run it again.
            let result = stringify(&result).unwrap_or_else(|_| DEFECT_RESULT.to_string());
            return Some(Said::Result(result));
        }
        let of_preview = unanswered.as_ref();
        let of_preview = of_preview.and_then(|arguments| preview_input::refusal(name, arguments));
        let refusal = match &unanswered {
            None => Some(unknown_arguments(tool, &names).filter(|_| !IMAGE_TOOLS.contains(&name))?),
            Some(arguments) => argument_refusal(
                tool,
                &names,
                schema.as_ref(),
                arguments,
                of_preview.as_ref(),
            ),
        };
        if let Some((capture, input)) = captured {
            capture.keep(name, &input, &json!({ "isError": true }));
        }
        let outcome = match (refusal, unanswered) {
            (Some(message), _) => match without_node::image_refusal(name, &message) {
                Some(outcome) => outcome,
                None => {
                    return Some(Said::Error {
                        code: INVALID_PARAMS,
                        message,
                    });
                }
            },
            (None, unanswered) => match of_preview {
                Some(preview_input::Refusal::Action(wrong)) => ToolOutcome::ErrorText(wrong),
                _ => {
                    tracing::warn!(tool = name, "nothing here can answer an MCP tool call");
                    without_node::not_here(scope, name, &unanswered?)
                }
            },
        };
        let result = call_result(outcome)?;
        let result = stringify(&result).unwrap_or_else(|_| DEFECT_RESULT.to_string());
        Some(Said::Result(result))
    }

    /// A call for the linked environment `target`. The error is the refusal of its arguments,
    /// which are read here before the call goes.
    async fn call_linked(
        scope: &McpInvocationScope,
        tool: &AdvertisedTool,
        threads: &ThreadManagement,
        target: String,
        arguments: Map<String, Value>,
    ) -> Result<Value, String> {
        let name = tool.listed.name.as_str();
        let names: Vec<String> = arguments.keys().cloned().collect();
        if let Some(unknown) = unknown_arguments(tool, &names) {
            return Err(unknown);
        }
        let schema = without_node::input_schema(tool).unwrap_or_default();
        let arguments = without_node::as_decoded(&schema, &arguments).unwrap_or(arguments);
        if let Some(wrong) = without_node::invalid_argument(&schema, &arguments) {
            return Err(format!("Invalid parameters for tool '{name}': {wrong}"));
        }
        let remote = remote_delegation::running();
        let remote = remote.as_deref();
        let call = linked_call::call(name, scope, threads, remote, target, arguments);
        let outcome = AssertUnwindSafe(call).catch_unwind().await;
        let outcome = outcome.unwrap_or_else(|_| {
            tracing::error!(tool = name, "an MCP tool panicked");
            ToolOutcome::Defect
        });
        Ok(call_result(outcome).unwrap_or_else(|| DEFECT_RESULT.clone()))
    }

    async fn run(
        &self,
        scope: &Arc<McpInvocationScope>,
        name: &str,
        handler: ToolHandler,
        arguments: Map<String, Value>,
    ) -> Option<Value> {
        let call = ToolCall {
            scope: Arc::clone(scope),
            arguments,
            host: Arc::clone(&self.host),
        };
        let outcome = AssertUnwindSafe(async move { handler(call).await })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                // Not what it panicked with: that can quote the arguments.
                tracing::error!(tool = name, "an MCP tool panicked");
                ToolOutcome::Defect
            });
        call_result(outcome)
    }
}

/// One JSON message, or an event stream where notifications come first.
async fn respond(answer: Answer, accept_encoding: Option<&str>) -> Response<Body> {
    let message = |said: &str| format!(r#"{{"jsonrpc":"2.0","id":{},{said}}}"#, answer.id);
    let message = match answer.said {
        Ok(Said::Result(result)) => Some(message(&format!(r#""result":{result}"#))),
        Ok(Said::Error {
            code,
            message: text,
        }) => {
            let error = json!({ "code": code, "message": text });
            Some(message(&format!(r#""error":{error}"#)))
        }
        Err(Stopped::Ended) if answer.list_changes == 0 => return status(StatusCode::NOT_FOUND),
        Err(_) => None,
    };
    let streamed = message.is_none() || answer.list_changes > 0;
    let text = match message {
        Some(message) if !streamed => message + "\n",
        message => {
            let changes = (0..answer.list_changes).map(|_| LIST_CHANGED);
            let messages = changes.chain(message.as_deref());
            messages
                .map(|message| format!("data: {message}\n\n"))
                .collect()
        }
    };
    let text = text.into_bytes();
    let mut response = write(StatusCode::OK, text, streamed, accept_encoding).await;
    set(response.headers_mut(), VERSION_HEADER, PROTOCOL_VERSION);
    response
}

/// `streamed`: an event stream, else JSON.
pub(super) async fn write(
    code: StatusCode,
    text: Vec<u8>,
    streamed: bool,
    accept_encoding: Option<&str>,
) -> Response<Body> {
    let text = Bytes::from(text);
    let encoded = {
        let (text, accept_encoding) = (text.clone(), accept_encoding.map(str::to_owned));
        let encode = move || encoded_body(&text, streamed, accept_encoding.as_deref());
        tokio::task::spawn_blocking(encode).await.ok().flatten()
    };
    let content_type = if streamed {
        "text/event-stream"
    } else {
        "application/json"
    };
    let (text, encoding) = match encoded {
        None => (text, None),
        Some((bytes, encoding)) => (Bytes::from(bytes), Some(encoding)),
    };
    let mut response = Response::new(Body::from(text));
    *response.status_mut() = code;
    let headers = response.headers_mut();
    set(headers, "content-type", content_type);
    set(headers, "vary", "Accept-Encoding");
    if let Some(encoding) = encoding {
        set(headers, "content-encoding", encoding);
    }
    response
}

#[cfg(test)]
#[path = "http_server_tests.rs"]
mod tests;

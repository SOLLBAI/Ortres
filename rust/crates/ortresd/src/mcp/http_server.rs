//! `/mcp` while this process runs the threads. Node opens and ends every session, checks every
//! credential and words every refusal. What is answered here is `tools/list`, and `tools/call` of a
//! tool in `tool_table`, in a session Node opened and only for a request written the way the
//! protocol asks. Any other request goes on to Node, byte for byte.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use futures::FutureExt as _;
use ortres_provider::provider_acp::server_adapter::compact_tool_output::compact_t3_mcp_tool_output;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::server_mcp_session::MCP_TOOL_EXPOSURE_HEADER;
use ortres_shared::js_json::stringify;
use ortres_store::tool_output_attachments::HTML_RENDER_TOOL_NAME;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::caller;
use super::mcp_invocation_context::{LINK_EXPIRES_AT_HEADER, McpInvocationScope};
use super::tool_handler::{McpHost, ToolCall, ToolHandler, ToolOutcome};
use super::tool_listing;
use super::tool_table;
use crate::assets::asset_route::encoded_body;
use crate::mcp_tools::TOOL_SEARCH;
use crate::proxy::status;

pub const PATH: &str = "/mcp";

/// Where an agent on this machine reaches [`PATH`] of this process, once it listens.
pub static LOCAL_ENDPOINT: OnceLock<String> = OnceLock::new();

const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";
/// The only version whose sessions are answered here. Newer clients agree to it on `initialize`.
const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Node's `requestTimeout`.
const BODY_TIMEOUT: Duration = Duration::from_secs(300);
/// A client need not end its session. One forgotten here still works: Node answers all of it.
const MAX_SESSIONS: usize = 1_000;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const LIST_CHANGED: &str =
    r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}"#;

/// What a client is told of a failure the tool does not declare.
static DEFECT_RESULT: LazyLock<Value> = LazyLock::new(|| {
    let text = "Tool execution failed due to an internal server error.";
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// By `notifications/cancelled`.
    Cancelled,
    /// With its session.
    Ended,
}

struct Running {
    ticket: u64,
    /// As JSON, so that `1` and `"1"` differ.
    request: String,
    stop: oneshot::Sender<Stopped>,
}

#[derive(Default)]
struct Sessions {
    /// Oldest first.
    order: VecDeque<String>,
    running: HashMap<String, Vec<Running>>,
    tickets: u64,
}

impl Sessions {
    fn remove(&mut self, session: &str) -> Vec<Running> {
        self.order.retain(|open| open != session);
        self.running.remove(session).unwrap_or_default()
    }
}

pub struct McpEndpoint {
    host: Arc<McpHost>,
    sessions: Mutex<Sessions>,
}

/// A request that is answered here, until it is dropped.
struct RunningRequest<'a> {
    endpoint: &'a McpEndpoint,
    session: &'a str,
    ticket: u64,
    stop: oneshot::Receiver<Stopped>,
}

impl RunningRequest<'_> {
    /// Until the client cancels the request or ends its session.
    async fn stopped(&mut self) -> Stopped {
        match (&mut self.stop).await {
            Ok(stopped) => stopped,
            Err(_) => std::future::pending().await,
        }
    }
}

impl Drop for RunningRequest<'_> {
    fn drop(&mut self) {
        if let Some(running) = self.endpoint.sessions().running.get_mut(self.session) {
            running.retain(|request| request.ticket != self.ticket);
        }
    }
}

/// Forgets a session unless Node said that it did not end it: a client that goes while it ends one
/// leaves that open.
struct Ending<'a> {
    endpoint: &'a McpEndpoint,
    session: Option<&'a str>,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session {
            self.endpoint.sessions().remove(session);
        }
    }
}

enum Asked {
    List,
    Call {
        tool: String,
        handler: ToolHandler,
        arguments: Map<String, Value>,
    },
}

struct Request {
    /// As JSON.
    id: String,
    asked: Asked,
}

struct Answer {
    id: String,
    result: Result<String, Stopped>,
    list_changes: u64,
    link_expires_at: Option<i64>,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// Whether the headers are the plain ones of a message in this protocol version. Node judges any
/// other, also those it takes.
fn plain(headers: &HeaderMap) -> bool {
    let json = |kind: &str| {
        let kind = kind.to_ascii_lowercase().replace(' ', "");
        matches!(
            kind.as_str(),
            "application/json" | "application/json;charset=utf-8"
        )
    };
    let accepts = |accept: &str, kind: &str| accept.split(',').any(|member| member.trim() == kind);
    header(headers, "content-type").is_some_and(json)
        && header(headers, "accept").is_some_and(|accept| {
            accepts(accept, "application/json") && accepts(accept, "text/event-stream")
        })
        && (!headers.contains_key(VERSION_HEADER)
            || header(headers, VERSION_HEADER) == Some(PROTOCOL_VERSION))
        && ["origin", "content-encoding", "mcp-method", "mcp-name"]
            .iter()
            .all(|name| !headers.contains_key(*name))
        && header(headers, "content-length")
            .and_then(|length| length.parse::<usize>().ok())
            .is_some_and(|length| length <= MAX_BODY_BYTES)
}

/// A request id as JSON.
fn request_id(id: &Value) -> Option<String> {
    let known = id.is_string()
        || id
            .as_i64()
            .is_some_and(|number| number.unsigned_abs() <= MAX_SAFE_INTEGER);
    known.then(|| stringify(id).ok()).flatten()
}

fn plain_meta(meta: &Value) -> bool {
    meta.as_object().is_some_and(|meta| {
        meta.iter().all(|(key, value)| match key.as_str() {
            "progressToken" => request_id(value).is_some(),
            key => !key.starts_with("io.modelcontextprotocol/"),
        })
    })
}

/// `None` for a message that Node answers.
fn read_request(body: &[u8]) -> Option<Request> {
    let mut message: Map<String, Value> = serde_json::from_slice(body).ok()?;
    let known = |key: &String| matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params");
    if message.get("jsonrpc")? != "2.0" || !message.keys().all(known) {
        return None;
    }
    let id = request_id(message.get("id")?)?;
    let mut params = match message.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        Some(_) => return None,
    };
    if !params.remove("_meta").as_ref().is_none_or(plain_meta) {
        return None;
    }
    let asked = match message.get("method")?.as_str()? {
        "tools/list" => Asked::List,
        "tools/call" => {
            let Value::String(tool) = params.remove("name")? else {
                return None;
            };
            let arguments = match params.remove("arguments") {
                None => Map::new(),
                Some(Value::Object(arguments)) => arguments,
                Some(_) => return None,
            };
            Asked::Call {
                handler: tool_table::handler(&tool)?,
                tool,
                arguments,
            }
        }
        _ => return None,
    };
    // Such as the `cursor` of a list, which has one page.
    params.is_empty().then_some(Request { id, asked })
}

/// The request that a `notifications/cancelled` names.
fn read_cancelled(body: &[u8]) -> Option<String> {
    let message: Value = serde_json::from_slice(body).ok()?;
    if message.get("method")? != "notifications/cancelled" {
        return None;
    }
    request_id(message.get("params")?.get("requestId")?)
}

/// The `CallToolResult`; `None` for a call that Node answers.
fn call_result(outcome: ToolOutcome) -> Option<Value> {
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
            self.results.record_tool_result(
                self.thread_id,
                tool,
                input,
                &Value::Object(output),
                Some(self.provider_session_id),
                Some(self.epoch),
            );
        }
    }
}

impl McpEndpoint {
    pub fn new(host: McpHost) -> Self {
        Self {
            host: Arc::new(host),
            sessions: Mutex::default(),
        }
    }

    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn adopt(&self, session: &str) {
        let mut sessions = self.sessions();
        if sessions
            .running
            .insert(session.to_owned(), Vec::new())
            .is_none()
        {
            sessions.order.push_back(session.to_owned());
        }
        while sessions.order.len() > MAX_SESSIONS {
            let Some(oldest) = sessions.order.pop_front() else {
                break;
            };
            sessions.running.remove(&oldest);
        }
    }

    fn knows(&self, session: &str) -> bool {
        self.sessions().running.contains_key(session)
    }

    fn start<'a>(&'a self, session: &'a str, request: &str) -> Option<RunningRequest<'a>> {
        let mut sessions = self.sessions();
        sessions.tickets += 1;
        let ticket = sessions.tickets;
        let (stop, stopped) = oneshot::channel();
        sessions.running.get_mut(session)?.push(Running {
            ticket,
            request: request.to_owned(),
            stop,
        });
        Some(RunningRequest {
            endpoint: self,
            session,
            ticket,
            stop: stopped,
        })
    }

    fn cancel(&self, session: &str, request: &str) {
        let mut sessions = self.sessions();
        let Some(running) = sessions.running.get_mut(session) else {
            return;
        };
        for cancelled in running.extract_if(.., |running| running.request == request) {
            let _ = cancelled.stop.send(Stopped::Cancelled);
        }
    }

    fn end(&self, session: &str) {
        let ended = self.sessions().remove(session);
        for request in ended {
            let _ = request.stop.send(Stopped::Ended);
        }
    }

    /// Answers a request to [`PATH`]; `forward` has Node answer it.
    pub async fn serve(
        &self,
        peer: IpAddr,
        parts: Parts,
        body: Body,
        forward: impl AsyncFnOnce(Parts, Body) -> Response<Body>,
    ) -> Response<Body> {
        let session = header(&parts.headers, SESSION_HEADER).map(str::to_owned);
        if parts.uri.query().is_some() {
            return forward(parts, body).await;
        }
        match session {
            None if parts.method == Method::POST => {
                let response = forward(parts, body).await;
                let opened = header(response.headers(), SESSION_HEADER);
                let version = header(response.headers(), VERSION_HEADER);
                if let Some(opened) = opened
                    && response.status() == StatusCode::OK
                    && version == Some(PROTOCOL_VERSION)
                {
                    self.adopt(opened);
                }
                response
            }
            Some(session) if parts.method == Method::DELETE => {
                let mut ending = Ending {
                    endpoint: self,
                    session: Some(&session),
                };
                let response = forward(parts, body).await;
                ending.session = None;
                if response.status() == StatusCode::NO_CONTENT {
                    self.end(&session);
                }
                response
            }
            Some(session)
                if parts.method == Method::POST
                    && self.knows(&session)
                    && plain(&parts.headers) =>
            {
                let body = match timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY_BYTES)).await {
                    Ok(Ok(body)) => body,
                    Ok(Err(_)) => return status(StatusCode::BAD_REQUEST),
                    Err(_) => return status(StatusCode::REQUEST_TIMEOUT),
                };
                self.message(peer, &session, parts, body, forward).await
            }
            _ => forward(parts, body).await,
        }
    }

    async fn message(
        &self,
        peer: IpAddr,
        session: &str,
        parts: Parts,
        body: Bytes,
        forward: impl AsyncFnOnce(Parts, Body) -> Response<Body>,
    ) -> Response<Body> {
        if let Some(request) = read_request(&body)
            && let Some(answer) = self.answer(peer, session, &parts, request).await
        {
            return respond(answer, header(&parts.headers, "accept-encoding")).await;
        }
        let cancelled = read_cancelled(&body);
        let response = forward(parts, Body::from(body)).await;
        // Node also checked whose request that is.
        if let Some(cancelled) = cancelled
            && response.status() == StatusCode::ACCEPTED
        {
            self.cancel(session, &cancelled);
        }
        response
    }

    async fn answer(
        &self,
        peer: IpAddr,
        session: &str,
        parts: &Parts,
        request: Request,
    ) -> Option<Answer> {
        let mut running = self.start(session, &request.id)?;
        let changes = self.host.list_changes();
        let scope = caller::ask(&self.host.node, &parts.method, &parts.headers, peer).await;
        let Some(scope) = scope.map(Arc::new) else {
            // Node has already handled the cancel, so it would run a request that is stopped.
            return running.stop.try_recv().ok().map(|stopped| Answer {
                id: request.id,
                result: Err(stopped),
                list_changes: 0,
                link_expires_at: None,
            });
        };
        let result = match request.asked {
            Asked::List => Ok(self.list(&scope, &parts.headers).await?),
            Asked::Call {
                tool,
                handler,
                arguments,
            } => {
                let call = self.call(&scope, &tool, handler, arguments);
                tokio::select! {
                    biased;
                    stopped = running.stopped() => Err(stopped),
                    result = call => Ok(result?),
                }
            }
        };
        Some(Answer {
            id: request.id,
            result,
            list_changes: self.host.list_changes().saturating_sub(changes),
            link_expires_at: scope
                .client
                .as_ref()
                .and_then(|client| client.link_expires_at),
        })
    }

    async fn list(&self, scope: &McpInvocationScope, headers: &HeaderMap) -> Option<String> {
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

    async fn call(
        &self,
        scope: &Arc<McpInvocationScope>,
        name: &str,
        handler: ToolHandler,
        arguments: Map<String, Value>,
    ) -> Option<String> {
        let tools = tool_listing::advertised().await?;
        let tool = tools.iter().find(|tool| tool.listed.name == name)?;
        if !tool.is_visible(scope) {
            return None;
        }
        // `html_render` keeps its own record.
        let threads = self
            .host
            .threads()
            .filter(|_| name != HTML_RENDER_TOOL_NAME);
        let results = threads.map(|threads| threads.mcp_sessions.clone());
        let capture = Capture::begin(results, scope);
        let input = capture.is_some().then(|| Value::Object(arguments.clone()));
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
        let result = call_result(outcome)?;
        if let (Some(capture), Some(input)) = (capture, input) {
            capture.record(name, &input, &result);
        }
        // The tool ran, so Node must not run it again.
        Some(stringify(&result).unwrap_or_else(|_| DEFECT_RESULT.to_string()))
    }
}

/// One JSON message, or an event stream where notifications come first.
async fn respond(answer: Answer, accept_encoding: Option<&str>) -> Response<Body> {
    let message = match answer.result {
        Ok(result) => Some(format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{result}}}"#,
            answer.id
        )),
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
    let mut response = Response::builder()
        .header("content-type", content_type)
        .header(VERSION_HEADER, PROTOCOL_VERSION)
        .header("vary", "Accept-Encoding");
    let expires = answer.link_expires_at;
    if let Some(expires) = expires.and_then(|at| crate::iso::format(at as f64)) {
        response = response.header(LINK_EXPIRES_AT_HEADER, expires);
    }
    let body = match encoded {
        None => Body::from(text),
        Some((bytes, encoding)) => {
            response = response.header("content-encoding", encoding);
            Body::from(bytes)
        }
    };
    response
        .body(body)
        .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
}

#[cfg(test)]
#[path = "http_server_tests.rs"]
mod tests;

//! `runAcpMcpCliFastPath` of `apps/server/src/mcp/AcpMcpStdioBridge.ts`: `acp-mcp-bridge` is the
//! stdio MCP server that an ACP agent starts for each session, and `acp-mcp-call` calls one tool
//! from the agent's terminal. Both reach the MCP endpoint of the server that started the agent.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{Map, Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite,
    AsyncWriteExt as _, BufReader,
};
use tokio::sync::watch;
use tokio::task::JoinSet;

pub const BRIDGE: &str = "acp-mcp-bridge";
pub const CALL: &str = "acp-mcp-call";

const PROTOCOL_VERSION: &str = "2025-06-18";
const SESSION_ID: &str = "mcp-session-id";
const SESSION_VERSION: &str = "mcp-protocol-version";

#[derive(Default)]
struct Session {
    id: Option<String>,
    protocol_version: Option<String>,
}

struct Endpoint {
    http: reqwest::Client,
    url: String,
    authorization: String,
    session: Mutex<Session>,
}

fn failed(error: reqwest::Error) -> String {
    let error = error.without_url();
    match std::error::Error::source(&error) {
        Some(cause) => format!("{error}: {cause}"),
        None => error.to_string(),
    }
}

fn refused(status: reqwest::StatusCode) -> String {
    format!(
        "Ortres MCP endpoint responded with HTTP {}.",
        status.as_u16()
    )
}

impl Endpoint {
    fn new(http: reqwest::Client, url: String, authorization: String) -> Self {
        Self {
            http,
            url,
            authorization,
            session: Mutex::default(),
        }
    }

    fn session(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with_headers(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let session = self.session();
        let mut request = request
            .header(ACCEPT, "application/json, text/event-stream")
            .header(AUTHORIZATION, &self.authorization);
        if let Some(id) = &session.id {
            request = request.header(SESSION_ID, id);
        }
        if let Some(version) = &session.protocol_version {
            request = request.header(SESSION_VERSION, version);
        }
        request
    }

    async fn post(&self, body: String) -> Result<reqwest::Response, String> {
        let request = self.http.post(&self.url);
        let request = self.with_headers(request.header(CONTENT_TYPE, "application/json"));
        let response = request.body(body).send().await.map_err(failed)?;
        let id = response.headers().get(SESSION_ID);
        if let Some(id) = id.and_then(|id| id.to_str().ok()) {
            self.session().id = Some(id.to_owned());
        }
        Ok(response)
    }

    fn learn_version(&self, message: &Value) {
        let version = message
            .get("result")
            .and_then(|result| result.get("protocolVersion"))
            .and_then(Value::as_str)
            .filter(|version| !version.is_empty());
        if let Some(version) = version {
            self.session().protocol_version = Some(version.to_owned());
        }
    }

    /// Ends the session, if the server opened one.
    async fn terminate(&self) {
        if self.session().id.is_some() {
            let request = self.with_headers(self.http.delete(&self.url));
            let _ = request.send().await;
        }
    }
}

/// The `data` of the server-sent events in a body, one string for each event that has ended.
#[derive(Default)]
struct EventData {
    /// What has arrived of the current line.
    line: Vec<u8>,
    data: Vec<String>,
    after_return: bool,
}

impl EventData {
    fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for byte in chunk {
            let after_return = std::mem::replace(&mut self.after_return, *byte == b'\r');
            match byte {
                b'\n' if after_return => {}
                b'\r' | b'\n' => events.extend(self.end_line()),
                byte => self.line.push(*byte),
            }
        }
        events
    }

    fn end_line(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            let data = std::mem::take(&mut self.data).join("\n");
            return (!data.is_empty()).then_some(data);
        }
        let line = String::from_utf8_lossy(&line);
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push(data.trim_start().to_owned());
        }
        None
    }
}

/// `responsePayloads`: the messages of an answer, as they arrive.
struct Payloads {
    /// `None` once it is read to its end.
    response: Option<reqwest::Response>,
    is_stream: bool,
    events: EventData,
    ready: VecDeque<String>,
}

impl Payloads {
    fn of(response: reqwest::Response) -> Self {
        let is_empty = matches!(response.status().as_u16(), 202 | 204);
        let media_type = response.headers().get(CONTENT_TYPE);
        let is_stream = media_type
            .and_then(|media_type| media_type.to_str().ok())
            .and_then(|media_type| media_type.split(';').next())
            .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/event-stream"));
        Self {
            response: (!is_empty).then_some(response),
            is_stream,
            events: EventData::default(),
            ready: VecDeque::new(),
        }
    }

    async fn next(&mut self) -> Result<Option<Value>, String> {
        loop {
            if let Some(text) = self.ready.pop_front() {
                let message = serde_json::from_str::<Value>(&text);
                return message.map(Some).map_err(|error| error.to_string());
            }
            let Some(mut response) = self.response.take() else {
                return Ok(None);
            };
            if self.is_stream {
                if let Some(chunk) = response.chunk().await.map_err(failed)? {
                    self.ready.extend(self.events.feed(&chunk));
                    self.response = Some(response);
                }
            } else {
                let body = response.bytes().await.map_err(failed)?;
                let text = String::from_utf8_lossy(&body);
                if !js_trim(&text).is_empty() {
                    self.ready.push_back(text.into_owned());
                }
            }
        }
    }
}

struct Bridge<W> {
    endpoint: Endpoint,
    output: tokio::sync::Mutex<W>,
}

impl<W: AsyncWrite + Unpin> Bridge<W> {
    async fn write(&self, message: &Value) {
        let mut output = self.output.lock().await;
        // An agent that has closed its side has nobody left to tell.
        let _ = output.write_all(format!("{message}\n").as_bytes()).await;
        let _ = output.flush().await;
    }

    async fn respond_with_error(&self, id: &Value, code: i64, message: String) {
        let error = json!({ "code": code, "message": message });
        let answer = json!({ "jsonrpc": "2.0", "id": id, "error": error });
        self.write(&answer).await;
    }

    async fn forward(&self, line: String, id: Option<Value>) {
        let sent = self.try_forward(line, id.as_ref()).await;
        if let (Err(reason), Some(id)) = (sent, id) {
            let message = format!("Ortres MCP bridge request failed: {reason}");
            self.respond_with_error(&id, -32603, message).await;
        }
    }

    async fn try_forward(&self, line: String, id: Option<&Value>) -> Result<(), String> {
        let response = self.endpoint.post(line).await?;
        if !response.status().is_success() {
            if let Some(id) = id {
                let message = refused(response.status());
                self.respond_with_error(id, -32603, message).await;
            }
            return Ok(());
        }
        let mut payloads = Payloads::of(response);
        while let Some(payload) = payloads.next().await? {
            let messages = match payload {
                Value::Array(messages) => messages,
                message => vec![message],
            };
            for message in messages {
                self.endpoint.learn_version(&message);
                self.write(&message).await;
            }
        }
        Ok(())
    }
}

/// Waits until the sender of the gate is gone.
async fn passed(gate: Option<watch::Receiver<()>>) {
    if let Some(mut gate) = gate {
        while gate.changed().await.is_ok() {}
    }
}

/// `runAcpMcpStdioBridge`. Only the opening of the session is in order: an answer of the agent must
/// not wait behind the call that asked for it.
async fn bridge<W>(endpoint: Endpoint, mut input: impl AsyncBufRead + Unpin, output: W)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let bridge = Arc::new(Bridge {
        endpoint,
        output: tokio::sync::Mutex::new(output),
    });
    let mut running = JoinSet::new();
    let mut opening: Option<watch::Receiver<()>> = None;
    let mut read = Vec::new();
    while matches!(input.read_until(b'\n', &mut read).await, Ok(count) if count > 0) {
        let line = String::from_utf8_lossy(&read)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        read.clear();
        while running.try_join_next().is_some() {}
        if js_trim(&line).is_empty() {
            continue;
        }
        let fields = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(fields)) => fields,
            // A batch is passed on; its errors have no single id to go to.
            Ok(Value::Array(_)) => Map::new(),
            Ok(_) => continue,
            Err(_) => {
                let message = "Parse error".to_owned();
                bridge
                    .respond_with_error(&Value::Null, -32700, message)
                    .await;
                continue;
            }
        };
        let id = fields.get("id").cloned();
        let is_answer =
            id.is_some() && (fields.contains_key("result") || fields.contains_key("error"));
        let opens_session = matches!(
            fields.get("method").and_then(Value::as_str),
            Some("initialize" | "notifications/initialized")
        );
        let bridge = Arc::clone(&bridge);
        if is_answer {
            running.spawn(async move { bridge.forward(line, id).await });
        } else if opens_session {
            let (opened, gate) = watch::channel(());
            let before = opening.replace(gate);
            running.spawn(async move {
                let _opened = opened;
                passed(before).await;
                bridge.forward(line, id).await;
            });
        } else {
            let before = opening.clone();
            running.spawn(async move {
                passed(before).await;
                bridge.forward(line, id).await;
            });
        }
    }
    while running.join_next().await.is_some() {}
}

/// `send` of `mcpToolSession`: the messages the server answered with. Its own requests are
/// answered while the answer is still arriving.
fn exchange(endpoint: &Endpoint, message: Value) -> BoxFuture<'_, Result<Vec<Value>, String>> {
    async move {
        let response = endpoint.post(message.to_string()).await?;
        if !response.status().is_success() {
            return Err(refused(response.status()));
        }
        let mut answers = Vec::new();
        let mut payloads = Payloads::of(response);
        while let Some(payload) = payloads.next().await? {
            endpoint.learn_version(&payload);
            let is_request =
                payload.get("id").is_some() && payload.get("method").is_some_and(Value::is_string);
            if !is_request {
                answers.push(payload);
                continue;
            }
            let id = &payload["id"];
            let reply = if payload["method"] == "ping" {
                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
            } else {
                let error = json!({ "code": -32601, "message": "Method not found" });
                json!({ "jsonrpc": "2.0", "id": id, "error": error })
            };
            exchange(endpoint, reply).await?;
        }
        Ok(answers)
    }
    .boxed()
}

/// `AcpMcpBridgeError`.
#[derive(Debug)]
pub struct ToolCallError {
    pub message: String,
    /// The code and the message of the JSON-RPC error, when the server answered with one.
    pub rpc: Option<(i64, String)>,
}

impl From<String> for ToolCallError {
    fn from(message: String) -> Self {
        Self { message, rpc: None }
    }
}

/// `mcpToolSession`: one MCP session, which `t3 thread` also has. Call [`ToolSession::end`] even
/// when it did not open.
pub struct ToolSession {
    endpoint: Endpoint,
    next_id: AtomicU64,
}

impl ToolSession {
    pub fn new(http: reqwest::Client, url: String, authorization: String) -> Self {
        Self::over(Endpoint::new(http, url, authorization))
    }

    fn over(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            next_id: AtomicU64::new(0),
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, ToolCallError> {
        let id = format!("t3-cli-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answers = exchange(&self.endpoint, message).await?;
        let answer = answers
            .into_iter()
            .find(|answer| answer.get("id").and_then(Value::as_str) == Some(id.as_str()));
        let Some(Value::Object(mut answer)) = answer else {
            return Err(format!("Ortres MCP {method} failed.").into());
        };
        let Some(error) = answer.get("error") else {
            return Ok(answer.remove("result").unwrap_or(Value::Null));
        };
        let code = error.get("code").and_then(Value::as_i64);
        let message = error.get("message").and_then(Value::as_str);
        Err(ToolCallError {
            message: format!("Ortres MCP {method} failed: {error}"),
            rpc: code.zip(message.map(str::to_owned)),
        })
    }

    pub async fn open(&self, client_name: &str) -> Result<(), ToolCallError> {
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": client_name, "version": "0.0.0" },
        });
        self.request("initialize", hello).await?;
        let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        exchange(&self.endpoint, ready).await?;
        Ok(())
    }

    /// The `CallToolResult`.
    pub async fn call(&self, tool: &str, arguments: Value) -> Result<Value, ToolCallError> {
        let params = json!({ "name": tool, "arguments": arguments });
        self.request("tools/call", params).await
    }

    pub async fn end(&self) {
        self.endpoint.terminate().await;
    }
}

async fn call(session: &ToolSession, tool: &str, arguments: Value) -> Result<Value, ToolCallError> {
    let called = async {
        session.open("t3-code-acp-cli").await?;
        session.call(tool, arguments).await
    };
    let result = called.await;
    session.end().await;
    result
}

/// A terminal shows both fields, where MCP clients choose one, so the text that only repeats the
/// structured result is left out.
fn without_repeated_text(mut result: Value) -> Value {
    let repeated = result.get("structuredContent").map(Value::to_string);
    if let (Some(repeated), Some(Value::Array(content))) = (repeated, result.get_mut("content")) {
        content.retain(|part| {
            part.get("type").and_then(Value::as_str) != Some("text")
                || part.get("text").and_then(Value::as_str) != Some(repeated.as_str())
        });
    }
    result
}

/// What goes to stdout, or the exit code and what goes to stderr.
async fn run_call(
    session: &ToolSession,
    args: &[String],
    mut input: impl AsyncRead + Unpin,
) -> Result<String, (i32, String)> {
    let usage = |text: &str| (2, text.to_owned());
    let [tool, arguments, ..] = args else {
        return Err(usage(
            "acp-mcp-call requires <tool> and <arguments-json>, or - to read it from stdin.",
        ));
    };
    let mut arguments = arguments.clone();
    // Windows PowerShell 5.1 strips the quotes from JSON passed as an argument; stdin keeps them.
    if arguments == "-" {
        let mut read = Vec::new();
        if let Err(error) = input.read_to_end(&mut read).await {
            return Err((1, error.to_string()));
        }
        arguments = String::from_utf8_lossy(&read).into_owned();
    }
    let arguments = match serde_json::from_str::<Value>(&arguments) {
        Ok(arguments @ Value::Object(_)) => arguments,
        Ok(_) => return Err(usage("acp-mcp-call arguments must be a JSON object.")),
        Err(_) => return Err(usage("acp-mcp-call arguments must be valid JSON.")),
    };
    let result = call(session, tool, arguments).await;
    let result = result.map_err(|error| (1, error.message))?;
    Ok(without_repeated_text(result).to_string())
}

/// Returns the exit code and what goes to stderr.
async fn run_command<W>(
    argv: &[String],
    variable: impl Fn(&str) -> Option<String>,
    input: impl AsyncRead + Unpin,
    mut output: W,
) -> (i32, String)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let Some((command, args)) = argv.split_first() else {
        return (2, String::new());
    };
    let (Some(url), Some(authorization)) = (
        variable("T3_ACP_MCP_ENDPOINT"),
        variable("T3_ACP_MCP_AUTHORIZATION"),
    ) else {
        let needed = "requires T3_ACP_MCP_ENDPOINT and T3_ACP_MCP_AUTHORIZATION.";
        return (2, format!("{command} {needed}"));
    };
    let http = ortres_provider::outbound_client::client_builder_direct_to_this_machine().build();
    let http = match http {
        Ok(http) => http,
        Err(error) => return (1, format!("{command} could not start: {error}")),
    };
    let endpoint = Endpoint::new(http, url, authorization);
    if command == BRIDGE {
        bridge(endpoint, BufReader::new(input), output).await;
        return (0, String::new());
    }
    let session = ToolSession::over(endpoint);
    let result = match run_call(&session, args, input).await {
        Ok(result) => format!("{result}\n"),
        Err(refused) => return refused,
    };
    let written = output.write_all(result.as_bytes()).await;
    match written.and(output.flush().await) {
        Ok(()) => (0, String::new()),
        Err(error) => (1, error.to_string()),
    }
}

/// Whether the first argument of this program selects one of these commands.
pub fn is_command(argument: Option<&String>) -> bool {
    argument.is_some_and(|argument| argument == BRIDGE || argument == CALL)
}

/// `argv` starts with the command. Returns the exit code.
pub fn run(argv: &[String]) -> i32 {
    let runtime = match crate::runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Could not start: {error}");
            return 1;
        }
    };
    let variable = |name: &str| std::env::var(name).ok();
    let running = run_command(argv, variable, tokio::io::stdin(), tokio::io::stdout());
    let (code, reason) = runtime.block_on(running);
    // A read of stdin that is still waiting must not keep this process.
    runtime.shutdown_background();
    if !reason.is_empty() {
        eprintln!("{reason}");
    }
    code
}

#[cfg(test)]
#[path = "acp_commands_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

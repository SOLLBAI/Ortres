//! Port of `OpenCode2AdapterV2.testkit.ts` and the helpers of `OpenCode2AdapterV2.test.ts`: an
//! OpenCode server at 127.0.0.1 that plays a recorded exchange, and a session opened on it.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::watch;

use super::shell::{OpenCode2Adapter, OpenCode2AdapterServices, OpenCode2SessionRuntime, make};
use super::{FileStat, OPENCODE_PROVIDER, OpenCode2Timeouts, file_stat, now_iso};
use crate::acp_terminal::decode_base64_terminal_frame;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_id_allocator::{IdAllocatorV2, derive};
use crate::provider_core::server_inference_gateway::InferenceGatewayAccess;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime as _;
use crate::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest,
};
use crate::provider_opencode::server_adapter::active_open_code_turn::OpenCodeLogWarning;
use crate::provider_opencode::server_adapter::task_session_id::{
    OpenCodeProviderHost, ResolvePathFn,
};
use crate::provider_opencode::server_open_code_server_owner::OpenCodeServerProcess;
use crate::provider_opencode::server_v2_open_code2_client::test_server::ApiServer;
use crate::provider_opencode::server_v2_open_code2_server::{
    OpenCode2Runtime, OpenCode2Server, OpenCode2ServerInput,
};
use crate::server_mcp_provider_sessions::{self, McpProviderSessions};

pub const SESSION: &str = "ses_f148ca2deffeJcwCnRQtb0YFNX";
pub const CHILD: &str = "ses_f1485c529ffea4URrYruwEg0Ja";
pub const CHILD_B: &str = "ses_f1485c529ffeBBBBBBBBBBBBBB";
pub const WORK: &str = "/work/opencode2";
pub const THREAD: &str = "thread:opencode2-adapter";
pub const TITLE: &str = "Prime check";
pub const PROMPT_ID: &str = "msg_0eb735d41001NJee1EvVePJAK5";
pub const STEER_MESSAGE: &str = "message:opencode2-adapter:steer";

/// Long enough for a loaded machine; reached only when a test fails.
const STUCK: Duration = Duration::from_secs(30);

pub fn steer_id() -> String {
    format!("msg_t3_steer_{SESSION}:{STEER_MESSAGE}")
}

/// `ProviderReplayEntry`.
#[derive(Debug, Clone)]
pub enum Entry {
    Out {
        operation: String,
        input: Option<Value>,
    },
    Reply {
        operation: String,
        data: Value,
    },
    Event {
        event: Value,
        label: Option<&'static str>,
    },
    /// `runtime_exit`: the event stream ends.
    Exit,
}

pub fn out(operation: &str, input: Value) -> Entry {
    Entry::Out {
        operation: operation.to_owned(),
        input: Some(input),
    }
}

/// An outbound call whose input the test does not check.
pub fn asked(operation: &str) -> Entry {
    Entry::Out {
        operation: operation.to_owned(),
        input: None,
    }
}

pub fn reply(operation: &str, data: Value) -> Entry {
    Entry::Reply {
        operation: operation.to_owned(),
        data,
    }
}

pub fn reply_data(operation: &str, data: Value) -> Entry {
    reply(operation, json!({ "data": data }))
}

pub fn failure(operation: &str, status: u16, body: Value) -> Entry {
    reply(operation, json!({ "status": status, "body": body }))
}

pub fn event(kind: &str, data: Value) -> Entry {
    let mut event = json!({
        "id": format!("evt_{}0000", kind.replace('.', "")),
        "created": 1,
        "type": kind,
        "data": data,
        "durable": { "aggregateID": SESSION, "seq": 1, "version": 1 },
    });
    if kind.starts_with("rpc.") {
        event["location"] = json!({ "directory": WORK });
    }
    Entry::Event { event, label: None }
}

/// An event that waits until the test releases its label.
pub fn gated(entry: Entry, label: &'static str) -> Entry {
    match entry {
        Entry::Event { event, .. } => Entry::Event {
            event,
            label: Some(label),
        },
        entry => panic!("{entry:?} is not an event"),
    }
}

/// `session.execution.started`, `.succeeded` or `.interrupted`.
pub fn execution(session_id: &str, state: &str) -> Entry {
    let kind = format!("session.execution.{state}");
    event(&kind, json!({ "sessionID": session_id }))
}

pub fn text_ended(session_id: &str, message_id: &str, text: &str) -> Entry {
    event(
        "session.text.ended",
        json!({
            "sessionID": session_id,
            "assistantMessageID": message_id,
            "ordinal": 0,
            "text": text,
        }),
    )
}

fn matches(expected: &Value, actual: &Value) -> bool {
    match expected {
        Value::String(any) if any == "<any>" => true,
        Value::String(any) if any == "<string>" => {
            actual.as_str().is_some_and(|text| !text.is_empty())
        }
        Value::Array(expected) => actual.as_array().is_some_and(|actual| {
            let mut pairs = expected.iter().zip(actual);
            expected.len() == actual.len()
                && pairs.all(|(expected, actual)| matches(expected, actual))
        }),
        Value::Object(expected) => {
            actual.is_object()
                && expected
                    .iter()
                    .all(|(key, value)| matches(value, &actual[key]))
        }
        expected => expected == actual,
    }
}

fn with_message_ids(value: &Value, ids: &HashMap<String, String>) -> Value {
    match value {
        Value::Array(entries) => entries
            .iter()
            .map(|entry| with_message_ids(entry, ids))
            .collect(),
        Value::Object(entries) => entries
            .iter()
            .map(|(key, entry)| {
                let names_id = ["id", "messageID", "parentID", "inboxID", "before"];
                let id = entry.as_str().filter(|_| names_id.contains(&key.as_str()));
                let entry = match id.and_then(|id| ids.get(id)) {
                    Some(id) => json!(id),
                    None => with_message_ids(entry, ids),
                };
                (key.clone(), entry)
            })
            .collect(),
        value => value.clone(),
    }
}

#[derive(Default)]
struct ScriptState {
    cursor: usize,
    exited: bool,
    failure: Option<String>,
    message_ids: HashMap<String, String>,
    reached: HashSet<&'static str>,
    released: HashSet<&'static str>,
    prompts: Vec<Value>,
    /// Paths whose reader hung up while the test held the answer.
    dropped: Vec<String>,
    /// Paths answered, in order, before the test's hold.
    answered: Vec<String>,
    /// Answers the client has not finished reading. An event recorded after an answer waits for
    /// them, since the event stream is another connection and could overtake it.
    in_flight: usize,
}

pub type Hold = Arc<dyn Fn(&str) -> Option<BoxFuture<'static, ()>> + Send + Sync>;

/// `OpenCodeReplayController` and `ProviderReplayGate`.
pub struct Script {
    entries: Vec<Entry>,
    state: watch::Sender<ScriptState>,
    version: String,
    hold: Hold,
}

impl Script {
    /// Runs `step` on every change until it gives something.
    async fn when<T>(&self, mut step: impl FnMut(&mut ScriptState) -> Option<T>) -> T {
        let mut changes = self.state.subscribe();
        loop {
            let mut taken = None;
            self.state.send_if_modified(|state| {
                taken = step(state);
                taken.is_some()
            });
            if let Some(taken) = taken {
                return taken;
            }
            changes.changed().await.unwrap();
        }
    }

    fn next(&self, state: &ScriptState) -> Option<&Entry> {
        self.entries.get(state.cursor)
    }

    async fn inbound_delivered(&self) {
        self.when(|state| {
            let waits = matches!(
                self.next(state),
                Some(Entry::Reply { .. } | Entry::Event { .. })
            );
            (!waits || state.failure.is_some()).then_some(())
        })
        .await;
    }

    /// `expectOutbound`; false when the call is not the one recorded.
    fn expect(&self, operation: &str, input: &Value) -> bool {
        let mut accepted = false;
        self.state.send_modify(|state| {
            let expected = match self.next(state) {
                Some(Entry::Out {
                    operation: expected,
                    input,
                }) if expected == operation => input.clone().unwrap_or_else(|| json!("<any>")),
                _ => Value::Null,
            };
            let recorded = expected["id"].as_str().filter(|id| *id != "<any>");
            if operation == "session.prompt"
                && let (Some(recorded), Some(actual)) = (recorded, input["id"].as_str())
                && !state.message_ids.contains_key(recorded)
                && !state.message_ids.values().any(|id| id == actual)
            {
                let ids = &mut state.message_ids;
                ids.insert(recorded.to_owned(), actual.to_owned());
            }
            let expected = with_message_ids(&expected, &state.message_ids);
            if !expected.is_null() && matches(&expected, input) {
                state.cursor += 1;
                accepted = true;
                return;
            }
            let recorded = self.next(state);
            state.failure.get_or_insert(format!(
                "entry {}: expected {recorded:?}, got {operation} {input}",
                state.cursor
            ));
        });
        accepted
    }

    async fn response(&self, operation: &str) -> Option<Value> {
        self.when(|state| {
            if state.failure.is_some() {
                return Some(None);
            }
            let data = match self.next(state) {
                Some(Entry::Reply {
                    operation: replied,
                    data,
                }) if replied == operation => with_message_ids(data, &state.message_ids),
                _ => return None,
            };
            state.cursor += 1;
            state.in_flight += 1;
            Some(Some(data))
        })
        .await
    }

    /// The next event, or `None` when the stream ends.
    async fn next_event(&self) -> Option<Value> {
        let label = self
            .when(|state| match self.next(state) {
                _ if state.in_flight > 0 => None,
                Some(Entry::Event { label, .. }) => {
                    state.reached.extend(*label);
                    Some(*label)
                }
                Some(Entry::Exit) => {
                    state.cursor += 1;
                    state.exited = true;
                    Some(Some("exit"))
                }
                _ => None,
            })
            .await;
        if label == Some("exit") {
            return None;
        }
        self.when(|state| {
            if state.in_flight > 0 || label.is_some_and(|label| !state.released.contains(label)) {
                return None;
            }
            match self.next(state) {
                Some(Entry::Event { event, .. }) => {
                    let event = with_message_ids(event, &state.message_ids);
                    state.cursor += 1;
                    Some(Some(event))
                }
                _ => Some(None),
            }
        })
        .await
    }

    async fn stream_events(&self, mut stream: TcpStream) {
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let mut closed = [0; 1];
        loop {
            let (mut reader, mut writer) = stream.split();
            let event = tokio::select! {
                event = self.next_event() => event,
                _ = reader.read(&mut closed) => return,
            };
            let Some(event) = event else {
                return;
            };
            let line = format!("data: {event}\n\n");
            if writer.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    async fn serve(&self, mut stream: TcpStream) {
        let Some((method, target, body)) = read_request(&mut stream).await else {
            return;
        };
        let url = reqwest::Url::parse(&format!("http://replay{target}")).unwrap();
        let path = url.path().to_owned();
        if path == "/api/info" {
            let info = json!({
                "version": self.version,
                "pid": 1,
                "urls": [],
                "paths": { "tmp": "/tmp" },
            });
            return respond(&mut stream, 200, &info).await;
        }
        let (operation, input) = operation_of(&method, &url, body);
        {
            let state = self.state.borrow();
            if state.exited && state.cursor >= self.entries.len() {
                return;
            }
        }
        if operation != "event.subscribe" {
            self.inbound_delivered().await;
        }
        if operation == "session.prompt" {
            self.state
                .send_modify(|state| state.prompts.push(input.clone()));
        }
        // A dropped connection is what the client sees of a call that was not recorded.
        if !self.expect(&operation, &input) {
            return;
        }
        if operation == "event.subscribe" {
            self.state.send_modify(|state| state.exited = false);
            if let Some(hold) = (self.hold)(&path) {
                hold.await;
            }
            return self.stream_events(stream).await;
        }
        let Some(data) = self.response(&operation).await else {
            return;
        };
        self.state
            .send_modify(|state| state.answered.push(path.clone()));
        let hold = if data == "<hang>" {
            Some(Box::pin(std::future::pending()) as BoxFuture<'static, ()>)
        } else {
            (self.hold)(&path)
        };
        let held = hold.is_some();
        if held {
            self.state.send_modify(|state| state.in_flight -= 1);
        }
        if let Some(hold) = hold {
            let mut closed = [0; 1];
            tokio::select! {
                () = hold => {}
                _ = stream.read(&mut closed) => {
                    return self.state.send_modify(|state| state.dropped.push(path));
                }
            }
        }
        if let Some(image) = data["imageBase64"].as_str() {
            let image = decode_base64_terminal_frame(image).expect("a recorded image");
            send(&mut stream, 200, "image/png", &image).await;
        } else {
            match (data["status"].as_u64(), data.get("body")) {
                (Some(status), Some(body)) => respond(&mut stream, status, body).await,
                _ if data.is_null() => respond(&mut stream, 204, &Value::Null).await,
                _ => respond(&mut stream, 200, &data).await,
            }
        }
        if !held {
            // The client closes the connection once it has read the answer.
            let _ = stream.read(&mut [0; 1]).await;
            self.state.send_modify(|state| state.in_flight -= 1);
        }
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<(String, String, Value)> {
    let mut received = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let text = String::from_utf8_lossy(&received).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                let named = name.eq_ignore_ascii_case("content-length");
                named.then(|| value.parse::<usize>().unwrap())
            });
            if body.len() >= length.unwrap_or(0) {
                let mut start = head.split(' ');
                let method = start.next()?.to_owned();
                let target = start.next()?.to_owned();
                return Some((
                    method,
                    target,
                    serde_json::from_str(body).unwrap_or_default(),
                ));
            }
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        received.extend_from_slice(&buffer[..read]);
    }
}

async fn respond(stream: &mut TcpStream, status: u64, body: &Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    send(stream, status, "application/json", body.as_bytes()).await;
}

async fn send(stream: &mut TcpStream, status: u64, content_type: &str, body: &[u8]) {
    let length = body.len();
    let head = format!(
        "HTTP/1.1 {status} Status\r\ncontent-type: {content_type}\r\n\
         content-length: {length}\r\nconnection: close\r\n\r\n"
    );
    // The client may have stopped waiting.
    let _ = stream.write_all(&[head.as_bytes(), body].concat()).await;
    let _ = stream.shutdown().await;
}

fn decoded(segment: &str) -> String {
    let url = reqwest::Url::parse(&format!("http://replay/?value={segment}")).unwrap();
    let (_, value) = url.query_pairs().next().unwrap();
    value.into_owned()
}

/// `operationOf`.
fn operation_of(method: &str, url: &reqwest::Url, body: Value) -> (String, Value) {
    let mut input = serde_json::Map::new();
    let fields = body.as_object().cloned().unwrap_or_default();
    let query = url.query_pairs();
    input.extend(query.map(|(key, value)| (key.into_owned(), json!(value))));
    // The client sends absent optional fields as `null`; recordings omit them.
    input.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
    let segments: Vec<String> = url.path_segments().unwrap().map(decoded).collect();
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let mut set = |key: &str, value: &str| {
        input.insert(key.to_owned(), json!(value));
    };
    let operation = match (method, &segments[1..]) {
        ("GET", ["event"]) => "event.subscribe",
        ("GET", ["model"]) => "model.list",
        ("GET", ["agent"]) => "agent.list",
        ("GET", ["command"]) => "command.list",
        ("GET", ["skill"]) => "skill.list",
        ("GET", ["experimental", "job"]) => "job.list",
        ("GET", ["shell"]) => "shell.list",
        ("GET", ["shell", id]) => {
            set("id", id);
            "shell.get"
        }
        ("GET", ["shell", id, "output"]) => {
            set("id", id);
            "shell.output"
        }
        ("DELETE", ["shell", id]) => {
            set("id", id);
            "shell.remove"
        }
        ("POST", ["rpc", id, call]) => {
            set("rpcID", id);
            set("method", call);
            "rpc.call"
        }
        ("POST", ["session"]) => "session.create",
        ("GET", ["session", "active"]) => "session.active",
        ("PUT", ["experimental", "mcp", server]) => {
            set("server", server);
            "mcp.add"
        }
        ("DELETE", ["experimental", "mcp", server]) => {
            set("server", server);
            "mcp.remove"
        }
        (
            "PUT",
            [
                "experimental",
                "session",
                id,
                "instructions",
                "entries",
                key,
            ],
        ) => {
            set("sessionID", id);
            set("key", key);
            "session.instructions.entry.put"
        }
        (method, ["session", id, rest @ ..]) => {
            set("sessionID", id);
            match (method, rest) {
                ("GET", []) => "session.get",
                ("PATCH", []) => "session.update",
                ("POST", ["prompt"]) => "session.prompt",
                ("POST", ["command"]) => "session.command",
                ("POST", ["compact"]) => "session.compact",
                ("POST", ["interrupt"]) => "session.interrupt",
                ("POST", ["model"]) => "session.switchModel",
                ("POST", ["agent"]) => "session.switchAgent",
                ("POST", ["move"]) => "session.move",
                ("POST", ["synthetic"]) => "session.synthetic",
                ("POST", ["fork"]) => "session.fork",
                ("POST", ["revert", "stage"]) => "session.revert.stage",
                ("POST", ["revert", "commit"]) => "session.revert.commit",
                ("DELETE", ["revert"]) => "session.revert.clear",
                ("DELETE", ["inbox", inbox_id]) => {
                    set("inboxID", inbox_id);
                    "session.inbox.cancel"
                }
                ("GET", ["message"]) => "message.list",
                ("GET", ["permission"]) => "permission.list",
                ("GET", ["form"]) => "session.form.list",
                ("POST", ["form", form_id, "reply"]) => {
                    set("formID", form_id);
                    "session.form.reply"
                }
                ("DELETE", ["form", form_id]) => {
                    set("formID", form_id);
                    "session.form.cancel"
                }
                ("POST", ["permission", request_id, "reply"]) => {
                    set("requestID", request_id);
                    "permission.reply"
                }
                _ => "unknown",
            }
        }
        _ => "unknown",
    };
    let operation = match operation {
        "unknown" => format!("{method} {}", url.path()),
        operation => operation.to_owned(),
    };
    (operation, Value::Object(input))
}

fn mcp_rules() -> Vec<Value> {
    vec![
        json!({ "action": "t3-code-*", "resource": "*", "effect": "deny" }),
        json!({ "action": "t3-code-c26f2f1fb6fbbcc2_*", "resource": "*", "effect": "allow" }),
    ]
}

pub fn t3_rules() -> Vec<Value> {
    let mut rules = vec![json!({ "action": "*", "resource": "*", "effect": "allow" })];
    rules.extend(mcp_rules());
    rules
}

fn build_path() -> Value {
    json!({
        "action": "external_directory",
        "resource": "/home/.local/share/opencode/tool-output/*",
        "effect": "allow",
    })
}

/// The first three ask; the rest allow the agent's paths and T3's own server.
pub fn supervised_rules() -> Vec<Value> {
    let asks = ["shell", "edit", "external_directory"];
    let mut rules: Vec<Value> = asks
        .iter()
        .map(|action| json!({ "action": action, "resource": "*", "effect": "ask" }))
        .collect();
    rules.push(build_path());
    rules.extend(mcp_rules());
    rules
}

pub fn child_supervised_rules() -> Vec<Value> {
    let mut rules = supervised_rules();
    rules.remove(3);
    rules
}

pub fn located(data: Value) -> Value {
    json!({ "location": { "directory": WORK }, "data": data })
}

pub fn agent_list() -> Value {
    located(json!([{
        "id": "build",
        "name": "Build",
        "request": { "settings": {}, "headers": {}, "body": {} },
        "description": "The default agent.",
        "mode": "primary",
        "hidden": false,
        "permissions": [{ "action": "*", "resource": "*", "effect": "allow" }, build_path()],
    }]))
}

pub fn session_info(id: &str) -> Value {
    json!({
        "id": id,
        "title": TITLE,
        "permissions": t3_rules(),
        "projectID": "global",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
        "cost": 0,
        "tokens": {
            "input": 0,
            "output": 0,
            "reasoning": 0,
            "cache": { "read": 0, "write": 0 },
        },
        "time": { "created": 1_790_656_601_394_i64, "updated": 1_790_656_601_394_i64 },
        "location": { "directory": WORK },
    })
}

/// The reads of a directory's models.
pub fn directory_models(directory: &str) -> Vec<Entry> {
    let catalog = json!({
        "location": { "directory": directory },
        "data": [{
            "id": "big-pickle",
            "modelID": "big-pickle",
            "providerID": "opencode",
            "family": "big-pickle",
            "name": "Big Pickle",
            "compatibility": { "reasoningField": "reasoning_content" },
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": { "apiKey": "public", "provider": "opencode" },
            "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
            "variants": [],
            "time": { "released": 1_760_659_200_000_i64 },
            "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
            "status": "active",
            "enabled": true,
            "limit": { "context": 200_000, "input": 160_000, "output": 32_000 },
        }],
    });
    vec![
        out("model.list", json!({ "location[directory]": directory })),
        reply("model.list", catalog),
    ]
}

pub fn opening() -> Vec<Entry> {
    let mut entries = vec![asked("event.subscribe")];
    entries.extend(directory_models(WORK));
    entries
}

pub fn requests_of(session_id: &str, permissions: Value, forms: Value) -> Vec<Entry> {
    vec![
        out("permission.list", json!({ "sessionID": session_id })),
        reply_data("permission.list", permissions),
        out("session.form.list", json!({ "sessionID": session_id })),
        reply_data("session.form.list", forms),
    ]
}

pub fn no_requests(session_id: &str) -> Vec<Entry> {
    requests_of(session_id, json!([]), json!([]))
}

/// `session.get` and what resuming reads after it.
pub fn loaded(session_id: &str) -> Vec<Entry> {
    let mut entries = vec![
        out("session.get", json!({ "sessionID": session_id })),
        reply_data("session.get", session_info(session_id)),
    ];
    entries.extend(no_requests(session_id));
    entries
}

pub fn empty_shells() -> Vec<Entry> {
    vec![asked("shell.list"), reply("shell.list", located(json!([])))]
}

pub fn accepted(session_id: &str, id: &str) -> Entry {
    reply_data(
        "session.prompt",
        json!({
            "id": id,
            "sessionID": session_id,
            "time": { "created": 1_790_656_601_410_i64 },
            "type": "user",
            "payload": { "text": "hi" },
            "delivery": "steer",
        }),
    )
}

/// A prompt whose id the transcript names again later.
pub fn prompted_as(session_id: &str, id: &str) -> Vec<Entry> {
    let input = json!({ "sessionID": session_id, "id": id, "text": "<any>" });
    vec![out("session.prompt", input), accepted(session_id, id)]
}

pub fn prompted() -> Vec<Entry> {
    let input = json!({ "sessionID": SESSION, "text": "<any>" });
    vec![out("session.prompt", input), accepted(SESSION, PROMPT_ID)]
}

pub fn steered_as(session_id: &str, id: &str) -> Vec<Entry> {
    let input = json!({
        "sessionID": session_id,
        "id": id,
        "text": "<any>",
        "delivery": "steer",
    });
    vec![out("session.prompt", input), accepted(session_id, id)]
}

pub fn instructions(session_id: &str) -> Vec<Entry> {
    let input = json!({ "sessionID": session_id, "key": "t3-code", "value": "<any>" });
    vec![
        out("session.instructions.entry.put", input),
        reply("session.instructions.entry.put", Value::Null),
    ]
}

/// `withInstructions`: the first turn writes them before it sends anything.
pub fn with_instructions(mut entries: Vec<Entry>) -> Vec<Entry> {
    let sends = [
        "session.prompt",
        "session.command",
        "session.compact",
        "command.list",
        "skill.list",
        "rpc.call",
    ];
    let first = entries.iter().position(
        |entry| matches!(entry, Entry::Out { operation, .. } if sends.contains(&operation.as_str())),
    );
    if let Some(first) = first {
        let added = entries[..first].iter().position(
            |entry| matches!(entry, Entry::Reply { operation, .. } if operation == "mcp.add"),
        );
        let at = added.map_or(first, |added| added + 1);
        entries.splice(at..at, instructions(SESSION));
    }
    entries
}

pub fn interrupt(session_id: &str, answer: Value) -> Vec<Entry> {
    vec![
        out("session.interrupt", json!({ "sessionID": session_id })),
        reply("session.interrupt", answer),
    ]
}

pub fn interrupted(session_id: &str) -> Vec<Entry> {
    interrupt(session_id, json!({ "interrupted": true }))
}

pub fn active(running: &[&str]) -> Vec<Entry> {
    let running: Value = running
        .iter()
        .map(|id| ((*id).to_owned(), json!({ "type": "running" })))
        .collect::<serde_json::Map<_, _>>()
        .into();
    vec![
        asked("session.active"),
        reply_data("session.active", running),
    ]
}

pub fn messages(input: Value, data: Value) -> Vec<Entry> {
    vec![
        out("message.list", input),
        reply("message.list", json!({ "data": data, "cursor": {} })),
    ]
}

pub fn updated(session_id: &str, permissions: Value) -> Vec<Entry> {
    let input = json!({ "sessionID": session_id, "permissions": permissions });
    vec![
        out("session.update", input),
        reply("session.update", Value::Null),
    ]
}

pub fn revert_staged(message_id: &str) -> Vec<Entry> {
    let input = json!({ "sessionID": SESSION, "messageID": message_id, "files": false });
    vec![
        out("session.revert.stage", input),
        reply_data(
            "session.revert.stage",
            json!({ "messageID": message_id, "files": [] }),
        ),
        out("session.revert.commit", json!({ "sessionID": SESSION })),
    ]
}

pub fn child_created(child: &str) -> Value {
    json!({
        "sessionID": child,
        "slug": "hidden-orchid",
        "version": "2.0.18",
        "projectID": "global",
        "parentID": SESSION,
        "location": { "directory": WORK },
        "subpath": "",
        "title": "Sleep",
        "agent": "general",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
    })
}

/// A background subagent call that `message_id` makes.
pub fn subagent_call(message_id: &str, call: &str, child: &str) -> Vec<Entry> {
    let tool = |extra: Value| {
        let mut data = json!({
            "sessionID": SESSION,
            "assistantMessageID": message_id,
            "id": call,
        });
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        data
    };
    let input = json!({ "description": "Sleep", "prompt": "sleep", "background": true });
    let called = json!({ "name": "subagent", "input": input, "executed": false });
    let progress = json!({ "metadata": { "sessionID": child, "status": "running" } });
    vec![
        event(
            "session.tool.input.started",
            tool(json!({ "name": "subagent" })),
        ),
        event("session.tool.called", tool(called)),
        event("session.created", child_created(child)),
        event("session.tool.progress", tool(progress)),
    ]
}

pub fn background_launch(child: &str) -> Vec<Entry> {
    let mut entries = prompted();
    entries.push(execution(SESSION, "started"));
    entries.extend(subagent_call("msg_assistant", "call-background", child));
    entries
}

pub fn report_text(child: &str, state: &str, text: &str) -> String {
    format!(
        "<subagent sessionID=\"{child}\" state=\"{state}\" description=\"Sleep\">\n{text}\n</subagent>"
    )
}

/// The report of a background subagent, queued in the session that called it.
pub fn report(inbox_id: &str, child: &str, state: &str, text: &str) -> Entry {
    let metadata = json!({
        "source": "subagent",
        "childID": child,
        "agent": "General",
        "state": state,
    });
    let payload = json!({
        "text": report_text(child, state, text),
        "description": "Sleep",
        "metadata": metadata,
    });
    enqueued(inbox_id, "synthetic", payload)
}

pub fn enqueued(inbox_id: &str, kind: &str, payload: Value) -> Entry {
    event(
        "session.inbox.enqueued",
        json!({
            "inboxID": inbox_id,
            "sessionID": SESSION,
            "item": { "type": kind, "payload": payload, "delivery": "steer" },
        }),
    )
}

/// A prompt another client sent.
pub fn foreign_prompt(inbox_id: &str, text: &str) -> Entry {
    enqueued(inbox_id, "user", json!({ "text": text, "files": [] }))
}

pub fn delivered(session_id: &str, inbox_id: &str) -> Entry {
    event(
        "session.inbox.delivered",
        json!({ "sessionID": session_id, "inboxID": inbox_id }),
    )
}

/// An event whose only effect shows that the ones before it were handled.
pub fn model_selected(session_id: &str, model: &str) -> Entry {
    event(
        "session.model.selected",
        json!({
            "sessionID": session_id,
            "model": { "providerID": "opencode", "id": model },
        }),
    )
}

/// What a test lends the adapter besides the transcript.
pub struct Options {
    pub version: &'static str,
    pub external: bool,
    pub supervised: bool,
    pub goal: Value,
    pub hold: Hold,
    pub timeouts: OpenCode2Timeouts,
    pub stat: FileStat,
    /// Where the host finds an attachment's file, by its id.
    pub attachments: HashMap<String, String>,
    pub extracted_text: Option<ResolvePathFn<str>>,
    pub gateway: Option<InferenceGatewayAccess>,
    pub log_info: OpenCodeLogWarning,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            version: "2.0.18",
            external: false,
            supervised: false,
            goal: Value::Null,
            hold: Arc::new(|_| None),
            timeouts: OpenCode2Timeouts {
                reconnect_delay: Duration::from_millis(10),
                agent_list_retry: Duration::from_millis(1),
                ..OpenCode2Timeouts::default()
            },
            stat: file_stat(),
            attachments: HashMap::new(),
            extracted_text: None,
            gateway: None,
            log_info: Arc::new(|_, _| {}),
        }
    }
}

impl Options {
    pub fn version(version: &'static str) -> Self {
        Self {
            version,
            ..Self::default()
        }
    }

    pub fn supervised() -> Self {
        Self {
            supervised: true,
            ..Self::default()
        }
    }

    pub fn external() -> Self {
        Self {
            external: true,
            ..Self::default()
        }
    }
}

/// Holds the answers of the paths that end in `suffix` until the test opens it.
pub struct Holding {
    open: watch::Sender<bool>,
    seen: watch::Sender<bool>,
}

impl Holding {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: watch::Sender::new(false),
            seen: watch::Sender::new(false),
        })
    }

    fn wait(&self) -> BoxFuture<'static, ()> {
        self.seen.send_replace(true);
        let mut open = self.open.subscribe();
        Box::pin(async move {
            let _ = open.wait_for(|open| *open).await;
        })
    }

    /// Holds the look for an attached image; then the image is there.
    pub fn image_lookup(options: &mut Options) -> Arc<Self> {
        let holding = Self::closed();
        let held = Arc::clone(&holding);
        options.stat = Arc::new(move |_| {
            let wait = held.wait();
            Box::pin(async move {
                wait.await;
                Ok(4)
            })
        });
        holding
    }

    /// Holds the look for a document's text; needs a runtime with several threads, since the host
    /// answers it without a future.
    pub fn text_lookup(options: &mut Options) -> Arc<Self> {
        let holding = Self::closed();
        let held = Arc::clone(&holding);
        options.extracted_text = Some(Arc::new(move |_: &str| {
            let wait = held.wait();
            tokio::task::block_in_place(|| Handle::current().block_on(wait));
            None
        }));
        holding
    }

    pub fn new(suffix: &'static str) -> (Arc<Self>, Hold) {
        let holding = Self::closed();
        let held = Arc::clone(&holding);
        let hold: Hold = Arc::new(move |path| {
            if !path.ends_with(suffix) {
                return None;
            }
            Some(held.wait())
        });
        (holding, hold)
    }

    pub async fn reading(&self) {
        let mut seen = self.seen.subscribe();
        let reading = tokio::time::timeout(STUCK, seen.wait_for(|seen| *seen)).await;
        reading.expect("nothing read the held path").unwrap();
    }

    pub fn open(&self) {
        self.open.send_replace(true);
    }
}

/// An open session on the played server.
pub struct Run {
    pub adapter: OpenCode2Adapter,
    pub runtime: Arc<OpenCode2SessionRuntime>,
    pub mcp_sessions: McpProviderSessions,
    script: Arc<Script>,
    exits: Arc<watch::Sender<u32>>,
    events: watch::Sender<Vec<Value>>,
    offers: watch::Sender<Vec<ProviderContinuationRequest>>,
}

fn owned_runtime(base_url: String, exits: &Arc<watch::Sender<u32>>) -> OpenCode2Runtime {
    let starts = Arc::new(AtomicU32::new(0));
    let (started, exited, exiting) = (Arc::clone(&starts), Arc::clone(exits), Arc::clone(exits));
    OpenCode2Runtime {
        start: Arc::new(move |_, _, password, _, _| {
            started.fetch_add(1, Ordering::SeqCst);
            let url = base_url.clone();
            Box::pin(async move {
                Ok(OpenCodeServerProcess {
                    url,
                    server_password: password,
                    version: String::new(),
                })
            })
        }),
        wait_exit: Arc::new(move |_| {
            let mut exits = exiting.subscribe();
            let before = *exits.borrow();
            Box::pin(async move {
                let _ = exits.wait_for(|exits| *exits > before).await;
                0
            })
        }),
        is_running: Arc::new(move |_| {
            let running = starts.load(Ordering::SeqCst) > *exited.borrow();
            Box::pin(std::future::ready(running))
        }),
        close_server: Arc::new(|_| Box::pin(std::future::ready(()))),
    }
}

pub fn policy(supervised: bool) -> Value {
    json!({
        "runtimeMode": if supervised { "approval-required" } else { "full-access" },
        "interactionMode": "default",
        "cwd": WORK,
    })
}

pub fn big_pickle() -> Value {
    json!({ "instanceId": "opencode", "model": "opencode/big-pickle" })
}

/// Deserializes an input the test wrote as JSON.
pub fn input<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

pub fn session_input() -> Value {
    json!({
        "threadId": THREAD,
        "providerSessionId": "provider-session:opencode2-adapter",
        "modelSelection": big_pickle(),
        "runtimePolicy": policy(false),
    })
}

pub fn provider_thread() -> Value {
    let now = now_iso();
    json!({
        "id": "provider-thread:opencode2-adapter",
        "driver": OPENCODE_PROVIDER,
        "providerInstanceId": "opencode",
        "providerSessionId": "provider-session:opencode2-adapter",
        "appThreadId": THREAD,
        "ownerNodeId": null,
        "nativeThreadRef": {
            "driver": OPENCODE_PROVIDER,
            "nativeId": SESSION,
            "strength": "strong",
        },
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": now,
        "updatedAt": now,
    })
}

/// The provider thread of another session.
pub fn other_thread(session_id: &str) -> Value {
    let mut thread = provider_thread();
    thread["id"] = json!("provider-thread:opencode2-adapter:other");
    thread["nativeThreadRef"]["nativeId"] = json!(session_id);
    thread
}

/// `turnInput` with `withLineage`.
pub fn turn_input(thread: &Value) -> Value {
    json!({
        "appThread": {
            "id": THREAD,
            "title": TITLE,
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": THREAD,
            },
        },
        "threadId": THREAD,
        "runId": "run:opencode2-adapter",
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": "attempt:opencode2-adapter",
        "rootNodeId": "node:opencode2-adapter",
        "providerThread": thread,
        "message": {
            "messageId": "message:opencode2-adapter",
            "text": "hi",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": big_pickle(),
        "runtimePolicy": policy(false),
    })
}

pub fn saying(thread: &Value, text: &str) -> Value {
    let mut turn = turn_input(thread);
    turn["message"]["text"] = json!(text);
    turn
}

/// The turn after the first ones, `ordinal` in its thread.
pub fn later_turn(thread: &Value, ordinal: u64) -> Value {
    let mut turn = turn_input(thread);
    turn["runId"] = json!(format!("run:opencode2-adapter:{ordinal}"));
    turn["attemptId"] = json!(format!("attempt:opencode2-adapter:{ordinal}"));
    turn["runOrdinal"] = json!(ordinal);
    turn["providerTurnOrdinal"] = json!(ordinal);
    turn
}

/// `continuationTurn`.
pub fn continuation_turn(
    thread: &Value,
    offer: &ProviderContinuationRequest,
    suffix: &str,
) -> Value {
    let mut turn = later_turn(thread, 2);
    turn["runId"] = json!(format!("run:opencode2-adapter:{suffix}"));
    turn["attemptId"] = json!(format!("attempt:opencode2-adapter:{suffix}"));
    turn["message"]["messageId"] = json!(offer.message_id);
    turn["message"]["text"] = json!(offer.detail.clone().unwrap_or_default());
    turn["message"]["createdBy"] = json!("agent");
    turn["message"]["creationSource"] = json!("provider");
    turn
}

pub fn turn_id_in(session_id: &str, attempt_id: &str) -> String {
    let native_id = format!("{session_id}:attempt:{attempt_id}");
    derive::provider_turn(OPENCODE_PROVIDER, &native_id)
}

pub fn turn_id() -> String {
    turn_id_in(SESSION, "attempt:opencode2-adapter")
}

/// The settled provider turn whose prompt was `native_id`.
pub fn recorded_turn(key: &str, ordinal: u64, native_id: &str) -> Value {
    let now = now_iso();
    json!({
        "id": format!("provider-turn:{key}"),
        "providerThreadId": "provider-thread:opencode2-adapter",
        "nodeId": format!("node:{key}"),
        "runAttemptId": format!("attempt:{key}"),
        "nativeTurnRef": {
            "driver": OPENCODE_PROVIDER,
            "nativeId": native_id,
            "strength": "weak",
        },
        "ordinal": ordinal,
        "status": "completed",
        "startedAt": now,
        "completedAt": now,
    })
}

pub fn steer_input(thread: &Value, turn_id: &str, text: &str) -> Value {
    let mut message = turn_input(thread)["message"].take();
    message["messageId"] = json!(STEER_MESSAGE);
    message["text"] = json!(text);
    json!({
        "threadId": THREAD,
        "runId": "run:opencode2-adapter",
        "providerThread": thread,
        "providerTurnId": turn_id,
        "message": message,
    })
}

type Answer<T> = Result<T, ProviderAdapterV2Error>;

impl Run {
    /// `openCode2ReplayRuntime`.
    pub async fn open(entries: Vec<Entry>, options: Options) -> Self {
        let script = Arc::new(Script {
            entries,
            state: watch::Sender::default(),
            version: options.version.to_owned(),
            hold: options.hold,
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::clone(&script);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let script = Arc::clone(&served);
                tokio::spawn(async move { script.serve(stream).await });
            }
        });
        let exits = Arc::new(watch::Sender::new(0));
        let server = OpenCode2Server::make(
            OpenCode2ServerInput {
                binary_path: "opencode".to_owned(),
                server_url: if options.external {
                    base_url.clone()
                } else {
                    String::new()
                },
                server_password: "replay".to_owned(),
                directory: WORK.to_owned(),
                environment: Default::default(),
                prepare_environment: None,
                environment_key: None,
            },
            ApiServer::connector(),
            &(Arc::new(|bytes: &mut [u8]| bytes.fill(7)) as _),
            owned_runtime(base_url, &exits),
        );
        let requests = server_provider_continuation_requests::layer();
        let mcp_sessions = server_mcp_provider_sessions::layer();
        let services = OpenCode2AdapterServices {
            server: Arc::new(server),
            id_allocator: Arc::new(IdAllocatorV2::default()),
            host: OpenCodeProviderHost {
                cwd: "/base".to_owned(),
                base_dir: "/base".to_owned(),
                compatibility: Arc::new(|_, _| None),
                resolve_attachment_path: Arc::new(move |attachment: &Value| {
                    let id = attachment["id"].as_str()?;
                    options.attachments.get(id).cloned()
                }),
                resolve_extracted_text_path: options.extracted_text,
            },
            mcp_sessions: mcp_sessions.clone(),
            continuation_requests: requests.clone(),
            gateway: options.gateway,
            log_warning: Arc::new(|_, _| {}),
            stat: options.stat,
            timeouts: options.timeouts,
        };
        let adapter = make("opencode", services).with_log_info(options.log_info);
        let opened = adapter.open_open_code2_session(input(session_input()));
        let opened = tokio::time::timeout(STUCK, opened).await;
        let runtime = match opened {
            Ok(Ok(runtime)) => Arc::new(runtime),
            _ => panic!(
                "the session did not open: {:?}",
                script.state.borrow().failure
            ),
        };
        let run = Self {
            adapter,
            runtime,
            mcp_sessions,
            script,
            exits,
            events: watch::Sender::default(),
            offers: watch::Sender::default(),
        };
        let (events, mut stream) = (run.events.clone(), run.runtime.events());
        tokio::spawn(async move {
            while let Some(Ok(event)) = stream.next().await {
                let event = serde_json::to_value(event).unwrap();
                events.send_modify(|events| events.push(event));
            }
        });
        let offers = run.offers.clone();
        tokio::spawn(async move {
            loop {
                let request = requests.take().await;
                offers.send_modify(|offers| offers.push(request));
            }
        });
        run
    }

    /// `resumed`: gives the provider thread too.
    pub async fn resumed(entries: Vec<Entry>, options: Options) -> (Self, Value) {
        let mut all = opening();
        all.extend(loaded(SESSION));
        if ["2.2.5", "2.2.6"].contains(&options.version) {
            all.extend([
                asked("rpc.call"),
                reply("rpc.call", json!({ "output": null })),
            ]);
        }
        match options.version {
            "2.0.18" => {}
            "2.2.6" => all.extend([
                out("job.list", json!({ "kind": "shell" })),
                reply("job.list", json!({ "data": [] })),
            ]),
            _ => all.extend(empty_shells()),
        }
        let mut rest = Vec::new();
        if options.supervised {
            rest.extend([asked("agent.list"), reply("agent.list", agent_list())]);
            rest.extend(updated(SESSION, json!(supervised_rules())));
        }
        rest.extend(entries);
        all.extend(with_instructions(rest));
        let mut thread = provider_thread();
        if !options.goal.is_null() {
            thread["goal"] = options.goal.clone();
        }
        let supervised = options.supervised;
        let run = Self::open(all, options).await;
        let thread = run.resume(thread, policy(supervised)).await;
        (run, thread)
    }

    pub async fn resume(&self, thread: Value, runtime_policy: Value) -> Value {
        let resumed = self.runtime.resume_thread(input(json!({
            "providerThread": thread,
            "threadId": THREAD,
            "modelSelection": big_pickle(),
            "runtimePolicy": runtime_policy,
        })));
        self.answer(resumed).await.unwrap()
    }

    fn describe(&self) -> String {
        let state = self.script.state.borrow();
        let next = self.script.next(&state);
        let kinds: Vec<Value> = self
            .events
            .borrow()
            .iter()
            .map(|event| event["type"].clone())
            .collect();
        format!(
            "failure: {:?}; at entry {} of {}: {next:?}; events: {kinds:?}",
            state.failure,
            state.cursor,
            self.script.entries.len()
        )
    }

    /// Waits for `future`, and names where the transcript stands when it never ends.
    pub async fn answer<T>(&self, future: impl Future<Output = T>) -> T {
        match tokio::time::timeout(STUCK, future).await {
            Ok(value) => value,
            Err(_) => panic!("stuck; {}", self.describe()),
        }
    }

    pub async fn start(&self, turn: Value) -> Answer<()> {
        self.answer(self.runtime.start_turn(input(turn))).await
    }

    pub async fn stop(&self, thread: &Value, turn_id: &str, restart: bool) -> Answer<()> {
        let stop = self.runtime.interrupt_turn(input(json!({
            "providerThread": thread,
            "providerTurnId": turn_id,
            "requestRuntimeRestart": restart,
        })));
        self.answer(stop).await
    }

    pub async fn steer(&self, thread: &Value, turn_id: &str, text: &str) -> Answer<()> {
        let steer = steer_input(thread, turn_id, text);
        self.answer(self.runtime.steer_turn(input(steer))).await
    }

    pub async fn respond(&self, request_id: &Value, answer: Value) -> Answer<()> {
        let mut response = answer;
        response["requestId"] = request_id.clone();
        let responded = self.runtime.respond_to_runtime_request(input(response));
        self.answer(responded).await
    }

    /// Rolls back to `kept`, or to the start of the thread.
    pub async fn roll_back(
        &self,
        thread: &Value,
        kept: Option<&Value>,
        turns: &[&Value],
    ) -> Answer<()> {
        let target = match kept {
            Some(turn) => json!({
                "type": "provider_turn",
                "checkpointId": "checkpoint:kept",
                "appRunOrdinal": 1,
                "providerTurn": turn,
            }),
            None => json!({
                "type": "thread_start",
                "checkpointId": "checkpoint:start",
                "appRunOrdinal": 0,
            }),
        };
        let rolled_back = self.runtime.rollback_thread(input(json!({
            "providerThread": thread,
            "target": target,
            "providerThreadTurns": turns,
        })));
        self.answer(rolled_back).await.map(|_| ())
    }

    pub async fn fork(&self, thread: &Value, extra: Value) -> Answer<Value> {
        let mut fork = json!({
            "sourceProviderThread": thread,
            "targetThreadId": "thread:opencode2-adapter:fork",
        });
        let extra = extra.as_object().cloned().unwrap_or_default();
        fork.as_object_mut().unwrap().extend(extra);
        self.answer(self.runtime.fork_thread(input(fork))).await
    }

    pub async fn has_background(&self, thread: &Value) -> bool {
        let runtime = &self.runtime;
        let pending = runtime.has_pending_background_work_for_thread(thread.clone(), None);
        pending.unwrap().await
    }

    /// Everything the session has emitted once `done` holds for it.
    pub async fn until(&self, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let mut events = self.events.subscribe();
        self.answer(async {
            let seen = events.wait_for(|events| done(events)).await.unwrap();
            seen.clone()
        })
        .await
    }

    /// Everything emitted up to the `count`th `turn.terminal`.
    pub async fn ended(&self, count: usize) -> Vec<Value> {
        let mut events = self
            .until(|events| rows(events, "turn.terminal").len() >= count)
            .await;
        let mut seen = 0;
        let last = events.iter().position(|event| {
            seen += usize::from(event["type"] == "turn.terminal");
            seen == count
        });
        events.truncate(last.unwrap() + 1);
        events
    }

    /// The statuses of the first `count` turns that ended.
    pub async fn statuses(&self, count: usize) -> Vec<Value> {
        let events = self.ended(count).await;
        let ended = rows(&events, "turn.terminal");
        ended.iter().map(|event| event["status"].clone()).collect()
    }

    /// Waits for the thread update that [`model_selected`] causes.
    pub async fn selected(&self, model: &str) {
        let model = format!("opencode/{model}");
        self.until(|events| {
            rows(events, "provider_thread.updated").iter().any(|event| {
                event["providerThread"]["nativeMetadata"]["modelSelection"]["model"] == *model
            })
        })
        .await;
    }

    /// The first `count` requests the session shows as pending.
    pub async fn requests(&self, count: usize) -> Vec<Value> {
        let events = self
            .until(|events| pending_requests(events).len() >= count)
            .await;
        pending_requests(&events)
    }

    /// The first `count` continuation offers.
    pub async fn offers(&self, count: usize) -> Vec<ProviderContinuationRequest> {
        let mut offers = self.offers.subscribe();
        self.answer(async {
            let seen = offers.wait_for(|offers| offers.len() >= count).await;
            seen.unwrap().clone()
        })
        .await
    }

    pub fn offered(&self) -> usize {
        self.offers.borrow().len()
    }

    pub fn prompts(&self) -> Vec<Value> {
        self.script.state.borrow().prompts.clone()
    }

    pub async fn reached(&self, label: &'static str) {
        let reached = self
            .script
            .when(|state| state.reached.contains(label).then_some(()));
        self.answer(reached).await;
    }

    pub fn release(&self, label: &'static str) {
        self.script.state.send_modify(|state| {
            state.released.insert(label);
        });
    }

    /// How many answers the server gave for `path`.
    pub fn answered(&self, path: &str) -> usize {
        let state = self.script.state.borrow();
        state.answered.iter().filter(|known| *known == path).count()
    }

    /// Waits until the adapter hung up on a held answer.
    pub async fn dropped(&self, suffix: &str) {
        let dropped = self.script.when(|state| {
            let mut dropped = state.dropped.iter();
            dropped.any(|path| path.ends_with(suffix)).then_some(())
        });
        self.answer(dropped).await;
    }

    /// The owned server's process ends.
    pub fn exit_server(&self) {
        self.exits.send_modify(|exits| *exits += 1);
    }

    /// `assertComplete`: every entry was played and nothing else was asked.
    pub async fn finish(self) {
        let played = self.script.when(|state| {
            while matches!(self.script.next(state), Some(Entry::Exit)) {
                state.cursor += 1;
            }
            let done = state.cursor >= self.script.entries.len();
            (done || state.failure.is_some()).then_some(())
        });
        self.answer(played).await;
        self.answer(self.runtime.close()).await;
        let failure = self.script.state.borrow().failure.clone();
        assert_eq!(failure, None);
    }
}

pub fn rows(events: &[Value], kind: &str) -> Vec<Value> {
    let events = events.iter().filter(|event| event["type"] == kind);
    events.cloned().collect()
}

fn pending_requests(events: &[Value]) -> Vec<Value> {
    let requests = rows(events, "runtime_request.updated").into_iter();
    requests
        .map(|mut event| event["runtimeRequest"].take())
        .filter(|request| request["status"] == "pending")
        .collect()
}

/// The texts of the assistant message updates.
pub fn answers(events: &[Value]) -> Vec<Value> {
    let mut items = rows(events, "turn_item.updated");
    items.retain(|event| event["turnItem"]["type"] == "assistant_message");
    items
        .iter()
        .map(|event| event["turnItem"]["text"].clone())
        .collect()
}

/// The provider turns that ended, in order.
pub fn settled_turns(events: &[Value]) -> Vec<Value> {
    let turns = rows(events, "provider_turn.updated").into_iter();
    turns
        .map(|mut event| event["providerTurn"].take())
        .filter(|turn| turn["status"] != "running")
        .collect()
}

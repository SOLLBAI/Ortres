//! Against what Node's gateway answered, asked and wrote
//! (rust/fixtures/golden/inference_gateway/node.json).

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use axum::http::Request;
use ortres_provider::provider_core::server_inference_gateway::CredentialLease;
use ortres_store::migrations::LATEST_MIGRATION_ID;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::request_log::{InferenceRequestRecord, record_in};
use super::upstream::send_upstream;
use super::*;
use crate::inference::inference_admission::{
    AdmissionScope, InferenceAdmissionError, InferenceAdmissionErrorReason,
    InferenceAdmissionOptions, make_with_options as make_admission,
};
use crate::mcp::mcp_session_registry::{
    McpCredentialRequest, McpSessionRegistryOptions, PinnedInferenceServer, make_with_options,
};
use crate::owned_tables::{OwnedTables, now_millis};
use crate::without_node::new_database;

const NODE: &str = include_str!("../../../../../fixtures/golden/inference_gateway/node.json");
const LIMIT: Duration = Duration::from_secs(60);
const DAY: i64 = 24 * 60 * 60 * 1_000;
const TIMES: [&str; 4] = ["queue_wait_ms", "ttft_ms", "decode_ms", "duration_ms"];
/// Of the client library or of the connection, as in the recorder.
const TRANSPORT: [&str; 9] = [
    "host",
    "connection",
    "content-length",
    "accept-language",
    "accept-encoding",
    "sec-fetch-mode",
    "user-agent",
    "traceparent",
    "b3",
];

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn bytes_of(piece: &Value) -> Vec<u8> {
    if let Some(hex) = piece["hex"].as_str() {
        return hex::decode(hex).unwrap();
    }
    if let Some(repeated) = piece["repeat"].as_str() {
        let times = usize::try_from(piece["times"].as_u64().unwrap()).unwrap();
        return repeated.repeat(times).into_bytes();
    }
    piece.as_str().unwrap_or_default().as_bytes().to_vec()
}

fn shown(bytes: &[u8]) -> Value {
    if bytes.len() > 16 * 1024 {
        json!({ "length": bytes.len(), "sha256": hex::encode(Sha256::digest(bytes)) })
    } else {
        json!(String::from_utf8_lossy(bytes))
    }
}

/// The recorder's upstream: a plain socket, which can answer what no HTTP library would.
#[derive(Clone, Default)]
struct Upstream {
    script: Arc<Mutex<VecDeque<Value>>>,
    seen: Arc<Mutex<Vec<Value>>>,
    affinities: Arc<Mutex<Vec<String>>>,
}

impl Upstream {
    async fn listen(self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let upstream = self.clone();
                tokio::spawn(async move { upstream.answer(socket).await });
            }
        });
        port
    }

    fn affinity(&self, value: &str) -> String {
        let mut known = self.affinities.lock().unwrap();
        let at = known.iter().position(|one| one == value);
        let at = at.unwrap_or_else(|| {
            known.push(value.to_owned());
            known.len() - 1
        });
        format!("affinity-{}", at + 1)
    }

    /// Whether a whole request came.
    async fn see(&self, socket: &mut TcpStream) -> bool {
        let mut received = Vec::new();
        loop {
            if socket.read_buf(&mut received).await.unwrap_or(0) == 0 {
                return false;
            }
            let Some(end) = received.windows(4).position(|four| four == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&received[..end]).into_owned();
            let mut lines = head.split("\r\n");
            let mut target = lines.next().unwrap().split(' ');
            let mut headers: Vec<(String, String)> = lines
                .map(|line| line.split_once(':').unwrap())
                .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
                .collect();
            headers.sort();
            let length = headers.iter().find(|(name, _)| name == "content-length");
            let length = length.map_or(0, |(_, length)| length.parse::<usize>().unwrap());
            let body = &received[end + 4..];
            if body.len() < length {
                continue;
            }
            let headers = headers
                .into_iter()
                .filter(|(name, _)| !TRANSPORT.contains(&name.as_str()));
            let headers = headers.map(|(name, value)| {
                let is_hash = matches!(&*name, "x-proxy-session-id" | "x-proxy-turn-id");
                let value = if is_hash {
                    self.affinity(&value)
                } else {
                    value
                };
                (name, json!(value))
            });
            let seen = json!({
                "method": target.next(),
                "path": target.next(),
                "headers": Value::Object(headers.collect()),
                "body": shown(body),
            });
            self.seen.lock().unwrap().push(seen);
            return true;
        }
    }

    async fn answer(&self, mut socket: TcpStream) {
        if !self.see(&mut socket).await {
            return;
        }
        let answer = self.script.lock().unwrap().pop_front();
        let Some(answer) = answer.filter(|answer| answer != "reset") else {
            return;
        };
        let mut head = format!("HTTP/1.1 {} Answer\r\n", answer["status"]);
        for (name, value) in answer["headers"].as_object().unwrap() {
            head.push_str(&format!("{name}: {}\r\n", value.as_str().unwrap()));
        }
        head.push_str("connection: close\r\ntransfer-encoding: chunked\r\n\r\n");
        // Each of these fails once the gateway gave the request up.
        let _ = socket.write_all(head.as_bytes()).await;
        for part in list(&answer["parts"]) {
            let bytes = bytes_of(&part);
            let mut chunk = format!("{:x}\r\n", bytes.len()).into_bytes();
            chunk.extend(bytes);
            chunk.extend(b"\r\n");
            let _ = socket.write_all(&chunk).await;
            // So that the parts come one by one, as in the recording.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        match answer["then"].as_str().unwrap() {
            "end" => {
                let _ = socket.write_all(b"0\r\n\r\n").await;
                let _ = socket.shutdown().await;
            }
            "hold" => {
                let _ = socket.read_to_end(&mut Vec::new()).await;
            }
            _ => {}
        }
    }
}

struct WorldThreads(Value);

impl GatewayThreads for WorldThreads {
    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        let shell = self.0[thread_id].get("shell").cloned();
        std::future::ready(shell).boxed()
    }

    fn consumed_transfers<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        let transfers = list(&self.0[thread_id]["contextTransfers"]);
        std::future::ready(transfers).boxed()
    }

    fn run_and_messages<'a>(
        &'a self,
        thread_id: &'a str,
        _run_id: &'a str,
    ) -> BoxFuture<'a, (Vec<Value>, Vec<Value>)> {
        let thread = &self.0[thread_id];
        std::future::ready((list(&thread["runs"]), list(&thread["messages"]))).boxed()
    }
}

/// One slot for each server, and none for `full`.
struct OneSlot(Arc<dyn InferenceAdmission>);

impl InferenceAdmission for OneSlot {
    fn admit(
        &self,
        ticket: AdmissionTicket,
    ) -> BoxFuture<'static, Result<AdmissionScope, InferenceAdmissionError>> {
        if ticket.server_id != "full" {
            return self.0.admit(ticket);
        }
        let refused = InferenceAdmissionError {
            reason: InferenceAdmissionErrorReason::QueueFull,
            message: "Too many requests wait for this server.".to_owned(),
        };
        std::future::ready(Err(refused)).boxed()
    }
}

fn one_slot() -> Arc<dyn InferenceAdmission> {
    Arc::new(OneSlot(make_admission(InferenceAdmissionOptions {
        capacity: Arc::new(|_| std::future::ready(1).boxed()),
        publish: Arc::new(|_, _| std::future::ready(()).boxed()),
        now_millis: Arc::new(now_millis),
        sleep: Arc::new(|wait| tokio::time::sleep(wait).boxed()),
    })))
}

fn read_plain_key() -> ReadApiKey {
    Arc::new(|config| {
        let key = config["apiKey"].as_str().map(|key| js_trim(key).to_owned());
        std::future::ready(key).boxed()
    })
}

fn routing(servers: &Value, snapshots: &Value) -> InferenceRouting {
    let settings = Arc::new(json!({ "inferenceServers": servers }));
    let snapshots = list(snapshots);
    InferenceRouting::new(
        Arc::new(move || std::future::ready(Some(Arc::clone(&settings))).boxed()),
        Arc::new(move || snapshots.clone()),
        read_plain_key(),
    )
}

#[derive(Default)]
struct Credentials {
    tokens: HashMap<String, String>,
    /// Each is good for as long as its lease is held.
    leases: Vec<CredentialLease>,
}

impl Credentials {
    async fn issue(
        &mut self,
        registry: &McpSessionRegistry,
        servers: &Value,
        name: &str,
        of: &Value,
    ) {
        let id = text(&of["server"]);
        let server = PinnedInferenceServer {
            config: servers[&id].clone(),
            id,
        };
        if let Some(thread_id) = of["thread"].as_str() {
            let issued = registry.issue(&McpCredentialRequest {
                thread_id: thread_id.to_owned(),
                provider_instance_id: "replay".to_owned(),
                inference_server: Some(server),
                ..McpCredentialRequest::default()
            });
            let token = issued.config.inference_gateway.unwrap().token;
            self.tokens.insert(name.to_owned(), token);
            let bearer = issued.config.authorization_header;
            let bearer = bearer.strip_prefix("Bearer ").unwrap().to_owned();
            self.tokens.insert(format!("{name}Mcp"), bearer);
            return;
        }
        let (credential, lease) =
            registry.issue_background_inference(&server, of["instance"].as_str());
        self.tokens.insert(name.to_owned(), credential.token);
        if name == "released" {
            lease.release().await;
        } else {
            self.leases.push(lease);
        }
    }

    fn fill(&self, text: &str) -> String {
        let Some((before, rest)) = text.split_once("{{") else {
            return text.to_owned();
        };
        let (name, after) = rest.split_once("}}").unwrap();
        format!("{before}{}{after}", self.tokens[name])
    }
}

/// The recorder's world, over a database of its own.
struct World {
    upstream: Upstream,
    credentials: Credentials,
    gateway: Arc<InferenceGateway>,
    stops: Arc<InferenceStops>,
    database: PathBuf,
    recorded: mpsc::UnboundedReceiver<()>,
    _home: TempDir,
}

impl World {
    async fn new(world: &Value) -> Self {
        let upstream = Upstream::default();
        let port = upstream.clone().listen().await;
        let freed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = freed.local_addr().unwrap().port();
        drop(freed);
        let servers = world["servers"].to_string();
        let servers = servers.replace("{{upstream}}", &format!("http://127.0.0.1:{port}"));
        let servers = servers.replace("{{closed}}", &format!("http://127.0.0.1:{closed}"));
        let servers: Value = serde_json::from_str(&servers).unwrap();

        let now = Arc::new(AtomicI64::new(1_000));
        let clock = Arc::clone(&now);
        let options = McpSessionRegistryOptions {
            liveness_window_ms: None,
            now: Some(Arc::new(move || clock.load(Ordering::SeqCst) as f64)),
        };
        let address = Some("0.0.0.0:43123".parse().unwrap());
        let registry = make_with_options("environment-1", address, &options);
        let mut credentials = Credentials::default();
        let all = world["credentials"].as_object().unwrap();
        let expired = &all["expired"];
        credentials
            .issue(&registry, &servers, "expired", expired)
            .await;
        now.fetch_add(2 * DAY, Ordering::SeqCst);
        for (name, of) in all.iter().filter(|(name, _)| *name != "expired") {
            credentials.issue(&registry, &servers, name, of).await;
        }
        registry.revoke_thread("thread-revoked");
        let sessions = world["sessions"].clone();
        let named = registry.attribute_harness_sessions(
            "opencode",
            Arc::new(move |session: &str| sessions[session].as_str().map(str::to_owned)),
        );
        credentials.leases.push(named);

        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let tables = Arc::new(OwnedTables::default());
        tables.set_location(database.clone(), LATEST_MIGRATION_ID);
        let (told, recorded) = mpsc::unbounded_channel();
        let write = record_in(tables);
        let stops = Arc::new(crate::inference_stops::layer());
        let gateway = InferenceGateway::new(GatewayParts {
            credentials: registry,
            routing: routing(&servers, &world["snapshots"]),
            read_api_key: read_plain_key(),
            admission: one_slot(),
            stops: Arc::clone(&stops),
            threads: Arc::new(WorldThreads(world["threads"].clone())),
            record: Arc::new(move |row| {
                let (written, told) = (write(row), told.clone());
                async move {
                    written.await;
                    let _ = told.send(());
                }
                .boxed()
            }),
            upstream: send_upstream(),
            now_millis: Arc::new(now_millis),
        });
        Self {
            upstream,
            credentials,
            gateway,
            stops,
            database,
            recorded,
            _home: home,
        }
    }

    async fn ask(&self, case: &Value) -> Value {
        let method = case["method"].as_str().unwrap_or("GET");
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/inference/{}", text(&case["path"])));
        for (name, value) in case["headers"].as_object().into_iter().flatten() {
            request = request.header(name, self.credentials.fill(value.as_str().unwrap()));
        }
        let request = request.body(Body::from(bytes_of(&case["body"]))).unwrap();
        let (parts, body) = request.into_parts();
        let (answer, body) = (Arc::clone(&self.gateway).handle(&parts, body).await).into_parts();
        let mut headers = serde_json::Map::new();
        for name in answer.headers.keys() {
            let value = request_header(&answer.headers, name.as_str());
            headers.insert(name.to_string(), json!(value));
        }
        let leaves_after = case["leavesAfter"].as_str();
        let mut body = body.into_data_stream();
        let (mut read, mut ended) = (Vec::new(), "complete");
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else {
                ended = "broken";
                break;
            };
            read.extend_from_slice(&chunk);
            if leaves_after.is_some_and(|last| String::from_utf8_lossy(&read).contains(last)) {
                ended = "left";
                break;
            }
        }
        // The connection of a HEAD request leaves the body out.
        if method == "HEAD" {
            read.clear();
        }
        json!({
            "status": answer.status.as_u16(),
            "headers": headers,
            "body": shown(&read),
            "ended": ended,
        })
    }

    async fn rows(&mut self, count: usize) -> Vec<Value> {
        for _ in 0..count {
            self.recorded.recv().await.unwrap();
        }
        let connection = Connection::open(&self.database).unwrap();
        connection.busy_timeout(LIMIT).unwrap();
        let mut rows = Vec::new();
        {
            let select = "SELECT * FROM inference_requests ORDER BY rowid";
            let mut select = connection.prepare(select).unwrap();
            let names: Vec<String> = select
                .column_names()
                .into_iter()
                .map(str::to_owned)
                .collect();
            let mut found = select.query([]).unwrap();
            while let Some(row) = found.next().unwrap() {
                let columns = names.iter().enumerate().map(|(at, name)| {
                    let value = match row.get_ref(at).unwrap() {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(number) => json!(number),
                        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                        other => panic!("{name}: {other:?}"),
                    };
                    (name.clone(), value)
                });
                rows.push(masked(columns.collect()));
            }
        }
        connection
            .execute("DELETE FROM inference_requests", [])
            .unwrap();
        rows
    }
}

/// Without what differs in every run.
fn masked(mut row: serde_json::Map<String, Value>) -> Value {
    let id = row.shift_remove("request_id").unwrap();
    assert_eq!(text(&id).len(), 36);
    assert!(row.shift_remove("received_at").unwrap().is_i64());
    for name in TIMES {
        if !row[name].is_null() {
            row[name] = json!("measured");
        }
    }
    Value::Object(row)
}

#[tokio::test]
async fn answers_asks_and_writes_what_node_does() {
    let golden = golden();
    let mut world = World::new(&golden["world"]).await;
    for case in list(&golden["cases"]) {
        let name = text(&case["name"]);
        let script = list(&case["upstream"]);
        world.upstream.script.lock().unwrap().extend(script);
        let played = tokio::time::timeout(LIMIT, async {
            let answered = world.ask(&case).await;
            let rows = world.rows(list(&case["rows"]).len()).await;
            (answered, rows)
        });
        let (answered, rows) = played
            .await
            .unwrap_or_else(|_| panic!("{name} never ended"));
        assert_eq!(answered, case["answered"], "{name}");
        let seen = std::mem::take(&mut *world.upstream.seen.lock().unwrap());
        assert_eq!(json!(seen), case["seen"], "{name}");
        assert_eq!(json!(rows), case["rows"], "{name}");
        assert!(world.upstream.script.lock().unwrap().is_empty(), "{name}");
    }
    for (thread_id, stopped) in golden["stopped"].as_object().unwrap() {
        let mut stop = json!(world.stops.latest(thread_id).await);
        if !stop.is_null() {
            stop["at"] = json!("measured");
        }
        assert_eq!(&stop, stopped, "{thread_id}");
    }
}

/// Tells when the gateway let go of its request.
struct Held(Arc<AtomicBool>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

type Pushed = mpsc::UnboundedReceiver<io::Result<Bytes>>;

/// One reply, whose parts are pushed by hand. Without `answers` not even its headers come.
fn pushed(parts: Pushed, answers: bool, given_up: &Arc<AtomicBool>) -> SendUpstream {
    let reply = Mutex::new(Some((parts, Held(Arc::clone(given_up)))));
    Arc::new(move |_| {
        let held = reply.lock().unwrap().take().unwrap();
        async move {
            if !answers {
                std::future::pending::<()>().await;
            }
            let body = stream::unfold(held, |(mut parts, held)| async move {
                let part = parts.recv().await?;
                Some((part, (parts, held)))
            });
            let sse = HeaderValue::from_static("text/event-stream");
            Ok(UpstreamReply {
                status: StatusCode::OK,
                headers: HeaderMap::from_iter([(CONTENT_TYPE, sse)]),
                body: body.boxed(),
            })
        }
        .boxed()
    })
}

fn wire_row(row: &InferenceRequestRecord) -> Value {
    json!({
        "serverId": row.server_id,
        "model": row.model,
        "threadId": row.thread_id,
        "runId": row.run_id,
        "parentRunId": row.parent_run_id,
        "purpose": row.purpose,
        "status": row.status.as_str(),
        "fallbackFrom": row.fallback_from,
        "staticPrefixHash": row.static_prefix_hash,
        "receivedAt": row.received_at,
        "queueWaitMs": row.queue_wait_ms,
        "ttftMs": row.ttft_ms,
        "decodeMs": row.decode_ms,
        "durationMs": row.duration_ms,
        "failureCause": row.failure_cause,
        "upstreamHttpStatus": row.upstream_http_status,
        "promptTokens": row.usage.prompt_tokens,
        "cachedPromptTokens": row.usage.cached_prompt_tokens,
        "completionTokens": row.usage.completion_tokens,
        "reasoningTokens": row.usage.reasoning_tokens,
    })
}

/// What a client got so far.
#[derive(Default)]
struct Got {
    status: Option<u16>,
    body: String,
}

async fn play(golden: &Value, one: &Value) -> Value {
    let server = json!({
        "baseUrl": "http://rtx.test/v1", "apiKey": "rtx-key", "enabled": true,
    });
    let servers = json!({ "rtx": server });
    let options = McpSessionRegistryOptions::default();
    let registry = make_with_options("environment-1", None, &options);
    let mut credentials = Credentials::default();
    let plain = json!({ "server": "rtx", "thread": "thread-plain" });
    credentials
        .issue(&registry, &servers, "plain", &plain)
        .await;

    let given_up = Arc::<AtomicBool>::default();
    let (push, parts) = mpsc::unbounded_channel();
    let (told, mut rows) = mpsc::unbounded_channel();
    let started = Instant::now();
    let gateway = InferenceGateway::new(GatewayParts {
        credentials: registry,
        routing: routing(&servers, &golden["world"]["snapshots"]),
        read_api_key: read_plain_key(),
        admission: one_slot(),
        stops: Arc::new(crate::inference_stops::layer()),
        threads: Arc::new(WorldThreads(golden["world"]["threads"].clone())),
        record: Arc::new(move |row| {
            let _ = told.send(row);
            std::future::ready(()).boxed()
        }),
        upstream: pushed(parts, one["answers"] == true, &given_up),
        now_millis: Arc::new(move || i64::try_from(started.elapsed().as_millis()).unwrap()),
    });
    let request = Request::post("/inference/rtx/v1/chat/completions")
        .header(AUTHORIZATION, credentials.fill("Bearer {{plain}}"))
        .body(Body::from(text(&golden["requestBody"])));
    let (request, body) = request.unwrap().into_parts();
    let got = Arc::<Mutex<Got>>::default();
    let reading = Arc::clone(&got);
    let client = tokio::spawn(async move {
        let answer = gateway.handle(&request, body).await;
        reading.lock().unwrap().status = Some(answer.status().as_u16());
        let mut body = answer.into_body().into_data_stream();
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else {
                return "broken";
            };
            let chunk = String::from_utf8_lossy(&chunk).into_owned();
            reading.lock().unwrap().body.push_str(&chunk);
        }
        "complete"
    });

    let mut push = Some(push);
    for step in list(&one["steps"]) {
        if let Some(passes) = step["passes"].as_u64() {
            // The clock only moves on once everybody waits for it.
            tokio::time::sleep(Duration::from_millis(passes)).await;
        } else if let Some(part) = step["push"].as_str() {
            let part = Bytes::from(part.to_owned());
            push.as_ref().unwrap().send(Ok(part)).unwrap();
        } else if step["end"] == true {
            push = None;
        } else if step["fail"] == true {
            let failed = Err(io::Error::other("reset"));
            push.as_ref().unwrap().send(failed).unwrap();
        } else {
            client.abort();
        }
    }
    let ended = client.await.unwrap_or("left");
    let row = rows.recv().await.unwrap();
    assert!(rows.try_recv().is_err());
    let got = got.lock().unwrap();
    json!({
        "answered": { "status": got.status, "body": got.body, "ended": ended },
        "aborted": given_up.load(Ordering::SeqCst),
        "row": wire_row(&row),
    })
}

#[tokio::test(start_paused = true)]
async fn waits_as_long_as_node_does() {
    let golden = golden();
    for one in list(&golden["timed"]) {
        let played = play(&golden, &one).await;
        let recorded = json!({
            "answered": one["answered"],
            "aborted": one["aborted"],
            "row": one["row"],
        });
        assert_eq!(played, recorded, "{}", one["name"]);
    }
}

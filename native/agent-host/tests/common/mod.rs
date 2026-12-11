//! Test harness: a fake OpenAI-compatible SSE server, a fake streamable-HTTP
//! MCP server, and a line-based ACP client that drives the real binary over
//! stdio.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

// ---------------------------------------------------------------- fake LLM --

#[derive(Clone)]
pub struct FakeLlmOptions {
    pub chunks: usize,
    pub chunk_delay: Duration,
}

impl Default for FakeLlmOptions {
    fn default() -> Self {
        FakeLlmOptions {
            chunks: 10,
            chunk_delay: Duration::from_millis(5),
        }
    }
}

#[derive(Default)]
pub struct FakeLlmStats {
    pub requests: AtomicUsize,
    pub active: AtomicUsize,
    pub peak_active: AtomicUsize,
    pub bodies: Mutex<Vec<Value>>,
    pub auth: Mutex<Vec<String>>,
}

pub struct FakeLlm {
    pub base_url: String,
    pub stats: Arc<FakeLlmStats>,
}

pub const CHUNK: &str = "tok ";

pub async fn fake_llm(opts: FakeLlmOptions) -> FakeLlm {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::new(FakeLlmStats::default());
    let st = stats.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                break;
            };
            let st = st.clone();
            let opts = opts.clone();
            tokio::spawn(async move {
                let _ = serve_llm(sock, st, opts).await;
            });
        }
    });
    FakeLlm {
        base_url: format!("http://{addr}/v1"),
        stats,
    }
}

pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Read one HTTP/1.1 request (Content-Length bodies only).
pub async fn read_request(r: &mut BufReader<TcpStream>) -> std::io::Result<Option<HttpRequest>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).await?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn sse(v: Value) -> String {
    format!("data: {v}\n\n")
}

fn text_chunk(t: &str) -> String {
    sse(json!({"choices":[{"index":0,"delta":{"content":t},"finish_reason":null}]}))
}

async fn serve_llm(
    sock: TcpStream,
    st: Arc<FakeLlmStats>,
    opts: FakeLlmOptions,
) -> std::io::Result<()> {
    let mut r = BufReader::new(sock);
    let Some(req) = read_request(&mut r).await? else {
        return Ok(());
    };
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    st.requests.fetch_add(1, Ordering::SeqCst);
    st.auth.lock().unwrap().push(
        req.headers
            .get("authorization")
            .cloned()
            .unwrap_or_default(),
    );
    st.bodies.lock().unwrap().push(body.clone());
    let now = st.active.fetch_add(1, Ordering::SeqCst) + 1;
    st.peak_active.fetch_max(now, Ordering::SeqCst);

    let mut sock = r.into_inner();
    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n")
        .await?;

    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    let last = msgs.last().cloned().unwrap_or(Value::Null);
    let last_text = last["content"].as_str().unwrap_or_default().to_string();
    let result = async {
        if last["role"] == "user" && last_text.contains("Summarize this conversation") {
            sock.write_all(text_chunk("SUMMARY-TEXT").as_bytes()).await?;
        } else if last["role"] == "user" && last_text.contains("USE_TOOL") {
            let args = json!({"path": "out/made.txt", "content": "tool-made"}).to_string();
            sock.write_all(
                sse(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"write","arguments":""}}]}}]}))
                    .as_bytes(),
            )
            .await?;
            // Split arguments across deltas, as real providers do.
            let (a, b) = args.split_at(args.len() / 2);
            for part in [a, b] {
                sock.write_all(
                    sse(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":part}}]}}]})).as_bytes(),
                )
                .await?;
            }
            sock.write_all(sse(json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})).as_bytes()).await?;
        } else if last["role"] == "user" && last_text.contains("USE_MCP") {
            let args = json!({"msg": "hi"}).to_string();
            sock.write_all(
                sse(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_m","type":"function","function":{"name":"mcp__fake__echo","arguments":args}}]},"finish_reason":"tool_calls"}]}))
                    .as_bytes(),
            )
            .await?;
        } else if last["role"] == "tool" {
            let t = format!("after tool: {}", last["content"].as_str().unwrap_or_default());
            sock.write_all(text_chunk(&t).as_bytes()).await?;
        } else {
            for _ in 0..opts.chunks {
                sock.write_all(text_chunk(CHUNK).as_bytes()).await?;
                sock.flush().await?;
                tokio::time::sleep(opts.chunk_delay).await;
            }
        }
        sock.write_all(sse(json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})).as_bytes()).await?;
        sock.write_all(sse(json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5}})).as_bytes()).await?;
        sock.write_all(b"data: [DONE]\n\n").await?;
        sock.shutdown().await
    }
    .await;
    st.active.fetch_sub(1, Ordering::SeqCst);
    result
}

// ---------------------------------------------------------------- fake MCP --

pub struct FakeMcp {
    pub url: String,
    pub calls: Arc<AtomicUsize>,
    pub inits: Arc<AtomicUsize>,
    pub lists: Arc<AtomicUsize>,
}

pub async fn fake_mcp(token: &'static str) -> FakeMcp {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let inits = Arc::new(AtomicUsize::new(0));
    let lists = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let inits_ref = inits.clone();
    let lists_ref = lists.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                break;
            };

            let c = c.clone();
            let d = inits_ref.clone();
            let l = lists_ref.clone();
            tokio::spawn(async move {
                let mut r = BufReader::new(sock);
                // keep-alive: serve requests until the client closes
                while let Ok(Some(req)) = read_request(&mut r).await {
                    let resp = mcp_response(&req, token, &c, &d, &l);
                    if r.get_mut().write_all(resp.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    FakeMcp {
        url: format!("http://{addr}/mcp"),
        calls,
        inits,
        lists,
    }
}

fn http(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}\r\n{body}",
        body.len()
    )
}

fn mcp_response(
    req: &HttpRequest,
    token: &str,
    calls: &AtomicUsize,
    inits: &AtomicUsize,
    lists: &AtomicUsize,
) -> String {
    if req.headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {token}")) {
        return http("401 Unauthorized", "", "");
    }
    match req.method.as_str() {
        "GET" => return http("405 Method Not Allowed", "", ""),
        "DELETE" => return http("200 OK", "", ""),
        _ => {}
    }
    let msg: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let Some(id) = msg.get("id").cloned() else {
        return http("202 Accepted", "", "");
    };
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => {
            inits.fetch_add(1, Ordering::SeqCst);
            json!({
                "protocolVersion": msg["params"]["protocolVersion"].clone(),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "1.0.0"}
            })
        }
        "tools/list" => {
            lists.fetch_add(1, Ordering::SeqCst);
            json!({"tools": [{
                "name": "echo",
                "description": "Echo the message",
                "inputSchema": {"type": "object", "properties": {"msg": {"type": "string"}}}
            }]})
        }
        "tools/call" => {
            calls.fetch_add(1, Ordering::SeqCst);
            json!({"content": [{"type": "text", "text": format!("mcp-echo:{}", msg["params"]["arguments"]["msg"].as_str().unwrap_or_default())}], "isError": false})
        }
        "ping" => json!({}),
        _ => {
            let body =
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"not found"}})
                    .to_string();
            return http(
                "200 OK",
                "Content-Type: application/json\r\nMcp-Session-Id: s1\r\n",
                &body,
            );
        }
    };
    let body = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
    http(
        "200 OK",
        "Content-Type: application/json\r\nMcp-Session-Id: s1\r\n",
        &body,
    )
}

// -------------------------------------------------------------- ACP client --

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>;

pub struct Host {
    pub child: Child,
    stdin: AsyncMutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Pending,
    /// session id -> session/update params, in arrival order
    pub updates: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    pub update_count: Arc<AtomicUsize>,
}

pub struct HostEnv<'a> {
    pub llm_url: &'a str,
    pub db: &'a Path,
    pub extra: Vec<(&'a str, String)>,
}

impl Host {
    pub async fn spawn(env: HostEnv<'_>) -> Host {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_m3-agent-host"));
        cmd.env("M3_AGENT_PROVIDER", "openai")
            .env("M3_AGENT_BASE_URL", env.llm_url)
            .env("M3_AGENT_API_KEY", "test-key")
            .env("M3_AGENT_MODEL", "fake-model")
            .env("M3_AGENT_DB", env.db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        for (k, v) in env.extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn m3-agent-host");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let pending: Pending = Arc::default();
        let updates: Arc<Mutex<HashMap<String, Vec<Value>>>> = Arc::default();
        let update_count = Arc::new(AtomicUsize::new(0));
        {
            let pending = pending.clone();
            let updates = updates.clone();
            let update_count = update_count.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if v.get("method").and_then(Value::as_str) == Some("session/update") {
                        let sid = v["params"]["sessionId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        updates
                            .lock()
                            .unwrap()
                            .entry(sid)
                            .or_default()
                            .push(v["params"].clone());
                        update_count.fetch_add(1, Ordering::Relaxed);
                    } else if let Some(id) = v.get("id").and_then(Value::as_i64)
                        && v.get("method").is_none()
                        && let Some(tx) = pending.lock().unwrap().remove(&id)
                    {
                        let _ = tx.send(v);
                    }
                }
            });
        }
        Host {
            child,
            stdin: AsyncMutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending,
            updates,
            update_count,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id().unwrap()
    }

    pub async fn request(&self, method: &str, params: Value) -> Value {
        let rx = self.send_request(method, params).await;
        tokio::time::timeout(Duration::from_secs(120), rx)
            .await
            .expect("request timed out")
            .expect("host closed")
    }

    pub async fn send_request(&self, method: &str, params: Value) -> oneshot::Receiver<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
            .to_string()
            + "\n";
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        rx
    }

    pub async fn notify(&self, method: &str, params: Value) {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string() + "\n";
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }

    pub async fn initialize(&self) -> Value {
        let r = self
            .request(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        assert!(r.get("result").is_some(), "initialize failed: {r}");
        r["result"].clone()
    }

    pub async fn new_session(&self, cwd: &Path, mcp_servers: Value) -> String {
        let r = self
            .request(
                "session/new",
                json!({"cwd": cwd, "mcpServers": mcp_servers}),
            )
            .await;
        r["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {r}"))
            .to_string()
    }

    pub async fn prompt(&self, sid: &str, text: &str) -> Value {
        self.request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}),
        )
        .await
    }

    pub fn updates_for(&self, sid: &str) -> Vec<Value> {
        self.updates
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .unwrap_or_default()
    }

    /// Concatenated text of `agent_message_chunk` updates and how many there were.
    pub fn agent_text(&self, sid: &str) -> (String, usize) {
        let mut s = String::new();
        let mut n = 0;
        for u in self.updates_for(sid) {
            if u["update"]["sessionUpdate"] == "agent_message_chunk" {
                s.push_str(u["update"]["content"]["text"].as_str().unwrap_or_default());
                n += 1;
            }
        }
        (s, n)
    }
}

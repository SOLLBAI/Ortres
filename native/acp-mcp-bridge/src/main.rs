//! `t3-acp-mcp-bridge`: the stdio MCP server ACP agents spawn per session. It relays
//! newline-delimited JSON-RPC from stdin to M3 Code's HTTP MCP endpoint and writes the
//! replies to stdout, the same protocol as the Node `acp-mcp-bridge` subcommand, in a
//! few megabytes instead of a Node runtime per session.

mod http;
mod sse;

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use serde_json::{Map, Value, json};

const WORKER_STACK_BYTES: usize = 256 * 1024;

struct Bridge {
    endpoint: http::Endpoint,
    authorization: String,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    output: Mutex<io::Stdout>,
}

impl Bridge {
    fn write_message(&self, message: &Value) {
        let Ok(mut line) = serde_json::to_string(message) else {
            return;
        };
        line.push('\n');
        let mut output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        // The agent may already have closed our stdout; nothing is left to tell it.
        let _ = output.write_all(line.as_bytes());
        let _ = output.flush();
    }

    fn respond_with_error(&self, id: Value, message: String, code: i64) {
        self.write_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }));
    }

    fn handle_payload(&self, payload: Value) {
        let entries = match payload {
            Value::Array(entries) => entries,
            entry => vec![entry],
        };
        for entry in entries {
            if let Some(version) = entry
                .get("result")
                .and_then(|result| result.get("protocolVersion"))
                .and_then(Value::as_str)
                .filter(|version| !version.is_empty())
            {
                *self
                    .protocol_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(version.to_string());
            }
            self.write_message(&entry);
        }
    }

    fn forward(&self, line: &str, id: Option<Value>) {
        if let Err(error) = self.try_forward(line, id.as_ref())
            && let Some(id) = id
        {
            self.respond_with_error(
                id,
                format!("M3 Code MCP bridge request failed: {error}"),
                -32603,
            );
        }
    }

    fn try_forward(&self, line: &str, id: Option<&Value>) -> Result<(), String> {
        let session_id = self
            .session_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let protocol_version = self
            .protocol_version
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("authorization", self.authorization.as_str()),
        ];
        if let Some(session_id) = session_id.as_deref() {
            headers.push(("mcp-session-id", session_id));
        }
        if let Some(protocol_version) = protocol_version.as_deref() {
            headers.push(("mcp-protocol-version", protocol_version));
        }
        let mut response = http::post(&self.endpoint, &headers, line.as_bytes())
            .map_err(|error| error.to_string())?;
        if let Some(session_id) = response.header("mcp-session-id") {
            *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(session_id.to_string());
        }
        if !(200..300).contains(&response.status) {
            if let Some(id) = id {
                self.respond_with_error(
                    id.clone(),
                    format!(
                        "M3 Code MCP endpoint responded with HTTP {}.",
                        response.status
                    ),
                    -32603,
                );
            }
            return Ok(());
        }
        if response.status == 202 || response.status == 204 {
            return Ok(());
        }
        let media_type = response
            .header("content-type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media_type == "text/event-stream" {
            let mut parser = sse::SseParser::default();
            let mut chunk = [0u8; 8192];
            loop {
                let read = response
                    .body
                    .read(&mut chunk)
                    .map_err(|error| error.to_string())?;
                let events = if read == 0 {
                    parser.finish()
                } else {
                    parser.feed(&chunk[..read])
                };
                for data in events {
                    let payload: Value =
                        serde_json::from_str(&data).map_err(|error| error.to_string())?;
                    self.handle_payload(payload);
                }
                if read == 0 {
                    return Ok(());
                }
            }
        }
        let mut body = Vec::new();
        response
            .body
            .read_to_end(&mut body)
            .map_err(|error| error.to_string())?;
        let text = String::from_utf8_lossy(&body);
        if text.trim().is_empty() {
            return Ok(());
        }
        let payload: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        self.handle_payload(payload);
        Ok(())
    }
}

/// Opens once the `initialize` / `notifications/initialized` request it guards is answered.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        let (opened, changed) = &*self.0;
        *opened.lock().unwrap_or_else(|e| e.into_inner()) = true;
        changed.notify_all();
    }

    fn is_open(&self) -> bool {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait(&self) {
        let (opened, changed) = &*self.0;
        let mut guard = opened.lock().unwrap_or_else(|e| e.into_inner());
        while !*guard {
            guard = changed.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Opens its gate however the worker ends.
struct OpenOnDrop(Gate);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

fn spawn(task: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .stack_size(WORKER_STACK_BYTES)
        .spawn(task)
        .expect("spawn MCP bridge worker")
}

fn run(bridge: Arc<Bridge>, input: impl BufRead) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    // Only session establishment is ordered; SSE replies must not wait behind it,
    // and calls stay concurrent once the session exists.
    let mut session_gate: Option<Gate> = None;
    let mut input = input;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match input.read_until(b'\n', &mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if raw.last() == Some(&b'\n') {
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
        }
        let line = String::from_utf8_lossy(&raw).into_owned();
        if line.trim().is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&line) else {
            bridge.respond_with_error(Value::Null, "Parse error".to_string(), -32700);
            continue;
        };
        let Value::Object(envelope) = parsed else {
            continue;
        };
        workers.retain(|worker| !worker.is_finished());
        let id = envelope.get("id").cloned();
        let bridge = Arc::clone(&bridge);
        if is_response(&envelope) {
            workers.push(spawn(move || bridge.forward(&line, id)));
        } else if is_session_handshake(&envelope) {
            let prior = session_gate.take();
            let gate = Gate::default();
            session_gate = Some(gate.clone());
            workers.push(spawn(move || {
                let _open = OpenOnDrop(gate);
                if let Some(prior) = prior {
                    prior.wait();
                }
                bridge.forward(&line, id);
            }));
        } else {
            let pending = session_gate.clone().filter(|gate| !gate.is_open());
            workers.push(spawn(move || {
                if let Some(gate) = pending {
                    gate.wait();
                }
                bridge.forward(&line, id);
            }));
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
}

fn is_response(envelope: &Map<String, Value>) -> bool {
    envelope.contains_key("id")
        && (envelope.contains_key("result") || envelope.contains_key("error"))
}

fn is_session_handshake(envelope: &Map<String, Value>) -> bool {
    matches!(
        envelope.get("method").and_then(Value::as_str),
        Some("initialize" | "notifications/initialized")
    )
}

fn main() -> ExitCode {
    let (Ok(endpoint), Ok(authorization)) = (
        std::env::var("T3_ACP_MCP_ENDPOINT"),
        std::env::var("T3_ACP_MCP_AUTHORIZATION"),
    ) else {
        eprintln!("acp-mcp-bridge requires T3_ACP_MCP_ENDPOINT and T3_ACP_MCP_AUTHORIZATION.");
        return ExitCode::from(2);
    };
    let endpoint = match http::parse_endpoint(&endpoint) {
        Ok(endpoint) => endpoint,
        Err(message) => {
            eprintln!("acp-mcp-bridge: {message}");
            return ExitCode::from(2);
        }
    };
    let bridge = Arc::new(Bridge {
        endpoint,
        authorization,
        session_id: Mutex::new(None),
        protocol_version: Mutex::new(None),
        output: Mutex::new(io::stdout()),
    });
    run(bridge, io::stdin().lock());
    ExitCode::SUCCESS
}

//! Runs the built bridge against a stub MCP endpoint over real sockets and pipes.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
    authorization: Option<String>,
}

fn read_request(stream: &mut TcpStream) -> (Vec<(String, String)>, String) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut headers = Vec::new();
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map(|(_, value)| value.parse().unwrap())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (headers, String::from_utf8(body).unwrap())
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
}

fn respond_sse(stream: &mut TcpStream, chunks: &[&str]) {
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .unwrap();
    for chunk in chunks {
        stream
            .write_all(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes())
            .unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(20));
    }
    stream.write_all(b"0\r\n\r\n").unwrap();
}

fn handle(mut stream: TcpStream, seen: Arc<Mutex<Vec<Seen>>>) {
    let (headers, body) = read_request(&mut stream);
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let message: Value = serde_json::from_str(&body).unwrap();
    let method = message["method"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| "(response)".to_string());
    seen.lock().unwrap().push(Seen {
        method: method.clone(),
        session_id: header("mcp-session-id"),
        protocol_version: header("mcp-protocol-version"),
        authorization: header("authorization"),
    });
    let id = message["id"].clone();
    match method.as_str() {
        "initialize" => {
            // Slow on purpose: later calls must still wait for the session.
            thread::sleep(Duration::from_millis(300));
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-06-18", "capabilities": { "tools": {} },
                "serverInfo": { "name": "stub", "version": "0" } } });
            respond(
                &mut stream,
                "200 OK",
                &[
                    ("Content-Type", "application/json"),
                    ("Mcp-Session-Id", "s-1"),
                ],
                &reply.to_string(),
            );
        }
        "notifications/initialized" | "(response)" => respond(&mut stream, "202 Accepted", &[], ""),
        "tools/list" => {
            let progress = json!({ "jsonrpc": "2.0", "method": "notifications/progress",
                "params": { "progressToken": 1, "progress": 0.5, "message": "a\u{2028}b" } });
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [] } });
            let first = format!("event: message\ndata: {progress}\n\n");
            let second = format!("data: {reply}\r\n\r\n");
            let (head, tail) = second.split_at(10);
            respond_sse(&mut stream, &[&first, head, tail]);
        }
        "batch" => {
            let reply = json!([
                { "jsonrpc": "2.0", "method": "notifications/message", "params": {} },
                { "jsonrpc": "2.0", "id": id, "result": {} }
            ]);
            respond(
                &mut stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                &format!("{reply:#}"),
            );
        }
        "bad-sse" => respond_sse(&mut stream, &["data: {not json\n\n"]),
        _ => respond(&mut stream, "500 Internal Server Error", &[], "boom"),
    }
}

fn start_stub() -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let recorded = Arc::clone(&recorded);
            thread::spawn(move || handle(stream.unwrap(), recorded));
        }
    });
    (endpoint, seen)
}

fn run_bridge(endpoint: &str, input: &str) -> (Vec<Value>, Vec<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_t3-acp-mcp-bridge"))
        .env("T3_ACP_MCP_ENDPOINT", endpoint)
        .env("T3_ACP_MCP_AUTHORIZATION", "Bearer secret-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let values = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (values, lines)
}

fn by_id(values: &[Value], id: Value) -> Value {
    values
        .iter()
        .find(|value| value["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no reply for id {id} in {values:?}"))
}

#[test]
fn relays_a_session_like_the_node_bridge() {
    let (endpoint, seen) = start_stub();
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "",
        "not json",
        "[1,2]",
        r#"{"jsonrpc":"2.0","id":3,"method":"explode"}"#,
        r#"{"jsonrpc":"2.0","id":"b","method":"batch"}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"bad-sse"}"#,
        r#"{"jsonrpc":"2.0","id":"srv-1","result":{}}"#,
        r#"{"jsonrpc":"2.0","method":"explode"}"#,
    ]
    .join("\r\n")
        + "\n";
    let (values, lines) = run_bridge(&endpoint, &input);

    assert_eq!(
        by_id(&values, json!(1))["result"]["protocolVersion"],
        "2025-06-18"
    );
    assert_eq!(by_id(&values, json!(2))["result"], json!({ "tools": [] }));
    let progress = values
        .iter()
        .find(|value| value["method"] == "notifications/progress")
        .expect("progress notification forwarded");
    assert_eq!(progress["params"]["message"], "a\u{2028}b");
    assert!(lines.iter().any(|line| line.contains('\u{2028}')));
    assert_eq!(
        values
            .iter()
            .filter(|value| value["error"]["code"] == -32700)
            .count(),
        1
    );
    assert_eq!(
        by_id(&values, json!(3))["error"],
        json!({ "code": -32603, "message": "M3 Code MCP endpoint responded with HTTP 500." })
    );
    assert_eq!(by_id(&values, json!("b"))["result"], json!({}));
    assert!(
        values
            .iter()
            .any(|value| value["method"] == "notifications/message")
    );
    let bad = by_id(&values, json!(4));
    assert_eq!(bad["error"]["code"], -32603);
    assert!(
        bad["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("M3 Code MCP bridge request failed: ")
    );
    // Notifications and the relayed response to the server get no reply.
    assert_eq!(values.len(), 8, "{lines:#?}");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 8);
    // A response to the server skips the handshake queue; everything else waits for it.
    let ordered: Vec<&Seen> = seen.iter().filter(|r| r.method != "(response)").collect();
    assert_eq!(ordered[0].method, "initialize");
    assert_eq!(ordered[0].session_id, None);
    assert_eq!(ordered[1].method, "notifications/initialized");
    for request in &ordered[1..] {
        assert_eq!(request.session_id.as_deref(), Some("s-1"), "{request:?}");
        assert_eq!(request.protocol_version.as_deref(), Some("2025-06-18"));
    }
    assert!(
        seen.iter()
            .all(|request| request.authorization.as_deref() == Some("Bearer secret-token"))
    );
}

#[test]
fn reports_an_unreachable_endpoint_per_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    drop(listener);
    let (values, _) = run_bridge(
        &endpoint,
        "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/list\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"x\"}\n",
    );
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["id"], 9);
    assert!(
        values[0]["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("M3 Code MCP bridge request failed: ")
    );
}

#[test]
fn exits_with_code_2_without_its_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_t3-acp-mcp-bridge"))
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("T3_ACP_MCP_ENDPOINT"));
}

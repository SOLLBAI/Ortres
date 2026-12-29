use std::time::Duration;

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;

const CASES: &str = include_str!("../../../../fixtures/golden/acp-mcp-commands/cases.json");
const NODE: &str = include_str!("../../../../fixtures/golden/acp-mcp-commands/node.json");

type Requests = Arc<Mutex<Vec<Value>>>;

fn recorded(method: &str, headers: &HeaderMap, body: &str) -> Value {
    let mut request = json!({ "method": method });
    for (field, name) in [
        ("authorization", "authorization"),
        ("accept", "accept"),
        ("contentType", "content-type"),
        ("session", SESSION_ID),
        ("version", SESSION_VERSION),
    ] {
        if let Some(value) = headers.get(name) {
            request[field] = json!(value.to_str().unwrap());
        }
    }
    request["body"] = json!(body);
    request
}

/// Answers as the recorder's server does, and keeps what it was asked.
async fn serve(answers: Value) -> (String, Requests) {
    let requests = Requests::default();
    let log = Arc::clone(&requests);
    let app = axum::Router::new().fallback(move |request: Request| {
        let (log, answers) = (Arc::clone(&log), answers.clone());
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            let request = recorded(parts.method.as_str(), &parts.headers, &body);
            log.lock().unwrap().push(request);
            let message: Value = serde_json::from_str(&body).unwrap_or_default();
            let method = message["method"].as_str().unwrap_or("none");
            let answer = &answers[method];
            let status = answer["status"].as_u64().unwrap_or(202);
            let text = answer["body"].as_str().unwrap_or_default();
            let text = text.replace("$id", &message["id"].to_string());
            let mut response: Response = text.into_response();
            *response.status_mut() = StatusCode::from_u16(status.try_into().unwrap()).unwrap();
            let headers = response.headers_mut();
            headers.clear();
            for (field, name) in [("type", "content-type"), ("session", SESSION_ID)] {
                if let Some(value) = answer[field].as_str() {
                    headers.insert(name, value.parse().unwrap());
                }
            }
            response
        }
    });
    (listen(app).await, requests)
}

async fn listen(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    format!("http://{address}/mcp")
}

fn variables(url: String) -> impl Fn(&str) -> Option<String> {
    move |name| match name {
        "T3_ACP_MCP_ENDPOINT" => Some(url.clone()),
        "T3_ACP_MCP_AUTHORIZATION" => Some("Bearer golden".to_owned()),
        _ => None,
    }
}

async fn finished<T>(running: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(30);
    tokio::time::timeout(limit, running).await.unwrap()
}

#[tokio::test]
async fn runs_each_case_as_node_did() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let node: Vec<Value> = serde_json::from_str(NODE).unwrap();
    assert_eq!(cases.len(), node.len());
    for (case, node) in cases.iter().zip(&node) {
        let (url, requests) = serve(case["answers"].clone()).await;
        let is_configured = case["isConfigured"] != false;
        let known = variables(url);
        let argv: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
        let input = case["stdin"].as_str().unwrap_or_default().as_bytes();
        let (output, mut printed) = tokio::io::duplex(1 << 20);
        let variable = |name: &str| is_configured.then(|| known(name)).flatten();
        let (code, reason) = finished(run_command(&argv, variable, input, output)).await;
        let mut stdout = String::new();
        finished(printed.read_to_string(&mut stdout)).await.unwrap();
        // The recording has no line end where Node printed the reason with a stack.
        let end = if code == 2 { "\n" } else { "" };
        let answer = json!({
            "name": case["name"],
            "exitCode": code,
            "stdout": stdout,
            "stderr": format!("{reason}{end}"),
            "requests": *requests.lock().unwrap(),
        });
        assert_eq!(answer, *node);
    }
}

/// An endpoint whose tool call stays open until the notification or answer that follows arrives.
#[tokio::test]
async fn passes_an_answer_on_while_the_call_that_asked_for_it_is_open() {
    let arrived = Arc::new(Notify::new());
    let app = axum::Router::new().fallback(move |body: String| {
        let arrived = Arc::clone(&arrived);
        async move {
            let message: Value = serde_json::from_str(&body).unwrap();
            if message["method"] != "tools/call" {
                assert_eq!(message["result"], json!({ "action": "accept" }));
                arrived.notify_one();
                return StatusCode::ACCEPTED.into_response();
            }
            let asked = "data: {\"jsonrpc\":\"2.0\",\"id\":\"ask\",\"method\":\"x\"}\n\n";
            let first = futures::stream::iter([Ok::<_, std::io::Error>(asked)]);
            let last = futures::stream::once(async move {
                arrived.notified().await;
                Ok("data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n")
            });
            let body = futures::StreamExt::chain(first, last);
            let headers = [("content-type", "text/event-stream")];
            (headers, axum::body::Body::from_stream(body)).into_response()
        }
    });
    let url = listen(app).await;
    let (mut stdin, input) = tokio::io::duplex(4096);
    let (output, printed) = tokio::io::duplex(4096);
    let running = tokio::spawn(async move {
        run_command(&[BRIDGE.to_owned()], variables(url), input, output).await
    });
    let mut printed = BufReader::new(printed).lines();
    let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call" });
    stdin
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let asked = finished(printed.next_line()).await.unwrap().unwrap();
    assert!(asked.contains("\"ask\""), "{asked}");
    let answer = json!({ "jsonrpc": "2.0", "id": "ask", "result": { "action": "accept" } });
    stdin
        .write_all(format!("{answer}\n").as_bytes())
        .await
        .unwrap();
    let answered = finished(printed.next_line()).await.unwrap().unwrap();
    assert_eq!(answered, r#"{"jsonrpc":"2.0","id":7,"result":{}}"#);
    drop(stdin);
    assert_eq!(finished(running).await.unwrap(), (0, String::new()));
}

#[tokio::test]
async fn tells_the_agent_when_the_server_is_gone_or_answers_no_json() {
    let app = axum::Router::new().fallback(|| async { "no json" });
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}/mcp", closed.local_addr().unwrap());
    drop(closed);
    for url in [listen(app).await, gone] {
        let (output, mut printed) = tokio::io::duplex(4096);
        let input = &b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n"[..];
        let argv = [BRIDGE.to_owned()];
        let (code, _) = finished(run_command(&argv, variables(url), input, output)).await;
        assert_eq!(code, 0);
        let mut stdout = String::new();
        finished(printed.read_to_string(&mut stdout)).await.unwrap();
        let answer: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(answer["id"], 3);
        assert_eq!(answer["error"]["code"], -32603);
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("Ortres MCP bridge request failed: "),
            "{message}"
        );
        assert!(!message.contains("golden"));
    }
}

#[test]
fn reads_events_that_are_split_anywhere() {
    let text = "data: {\"a\":\"é\"}\r\n\r\ndata: 1\rdata: 2\r\rdata: 3\n";
    let mut events = EventData::default();
    let read: Vec<String> = text.bytes().flat_map(|byte| events.feed(&[byte])).collect();
    assert_eq!(read, ["{\"a\":\"é\"}", "1\n2"]);
}

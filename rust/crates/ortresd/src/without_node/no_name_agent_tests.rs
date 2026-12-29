use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use tokio::io::DuplexStream;
use tokio::sync::Notify;

use super::*;

const CASES: &str = include_str!("../../../../fixtures/golden/noname-agent/cases.json");
const NODE: &str = include_str!("../../../../fixtures/golden/noname-agent/node.json");
const MODELS: &str = r#"{"providers":[{"id":"spark1","models":["glm","mini"],"off":null}]}"#;
const SESSION: &str = "$session";

type Requests = Arc<Mutex<Vec<String>>>;

/// The turn of a case: what comes after `$cancel` waits until the turn is cancelled.
fn chat(case: &Value, cancelled: Arc<Notify>) -> Response {
    let text = case["chat"].as_str().unwrap_or_default();
    let (before, after) = match text.split_once("$cancel") {
        Some((before, after)) => (before.to_owned(), Some(after.to_owned())),
        None => (text.to_owned(), None),
    };
    let first = futures::stream::iter([Ok::<_, std::io::Error>(before)]);
    let rest = futures::stream::iter(after).then(move |after| {
        let cancelled = Arc::clone(&cancelled);
        async move {
            cancelled.notified().await;
            Ok(after)
        }
    });
    let status = case["chatStatus"].as_u64().unwrap_or(200);
    let status = StatusCode::from_u16(status.try_into().unwrap()).unwrap();
    (status, Body::from_stream(first.chain(rest))).into_response()
}

/// Answers as the recorder's server does, and keeps what it was asked.
async fn no_name(case: Value) -> (String, Requests) {
    let requests = Requests::default();
    let log = Arc::clone(&requests);
    let cancelled = Arc::new(Notify::new());
    let app = axum::Router::new().fallback(move |request: Request| {
        let (log, case, cancelled) = (Arc::clone(&log), case.clone(), Arc::clone(&cancelled));
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            let path = parts.uri.path();
            let asked = format!("{} {path} {body}", parts.method);
            log.lock().unwrap().push(asked);
            match path {
                "/ui/models" => MODELS.into_response(),
                "/ui/chat" => chat(&case, cancelled),
                "/ui/cancel" => {
                    cancelled.notify_one();
                    "{}".into_response()
                }
                _ => "{}".into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    (format!("http://{address}/"), requests)
}

/// The program that started the agent, as far as a case tells what it does.
struct Client {
    agent: DuplexStream,
    printed: tokio::io::Lines<BufReader<DuplexStream>>,
    replies: Value,
    session: String,
    lines: Vec<Value>,
}

impl Client {
    async fn send(&mut self, message: &Value) {
        let line = format!("{message}\n").replace(SESSION, &self.session);
        self.agent.write_all(line.as_bytes()).await.unwrap();
    }

    async fn read_until(&mut self, text: &str) {
        loop {
            let limit = Duration::from_secs(30);
            let line = tokio::time::timeout(limit, self.printed.next_line()).await;
            let line = line.unwrap().unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if let Some(session) = message["result"]["sessionId"].as_str() {
                self.session = session.to_owned();
            }
            let kept = line.replace(&self.session, SESSION);
            self.lines.push(serde_json::from_str(&kept).unwrap());
            if let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) {
                let mut reply = self.replies[method].clone();
                reply["jsonrpc"] = json!("2.0");
                reply["id"] = id.clone();
                self.send(&reply).await;
            }
            if line.contains(text) {
                return;
            }
        }
    }
}

#[tokio::test]
async fn runs_each_case_as_node_did() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let node: Vec<Value> = serde_json::from_str(NODE).unwrap();
    assert_eq!(cases.len(), node.len());
    for (case, node) in cases.iter().zip(&node) {
        let (url, requests) = no_name(case.clone()).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let make = super::super::no_name_client::make(http);
        // Not the address of the environment, which other tests share.
        let make: MakeNoNameClient = Arc::new(move |_| make(&url));
        let (agent, input) = tokio::io::duplex(1 << 16);
        let (output, printed) = tokio::io::duplex(1 << 16);
        let serving = tokio::spawn(serve(make, input, output));
        let mut client = Client {
            agent,
            printed: BufReader::new(printed).lines(),
            replies: case["replies"].clone(),
            session: SESSION.to_owned(),
            lines: Vec::new(),
        };
        for step in case["steps"].as_array().unwrap() {
            let mut message = step["send"].clone();
            message["jsonrpc"] = json!("2.0");
            client.send(&message).await;
            client.read_until(step["until"].as_str().unwrap()).await;
        }
        let Client {
            agent,
            session,
            lines,
            ..
        } = client;
        drop(agent);
        assert_eq!(serving.await.unwrap(), Ok(()));
        let requests: Vec<String> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.replace(&session, SESSION))
            .collect();
        let answer = json!({ "name": case["name"], "lines": lines, "requests": requests });
        assert_eq!(answer, *node);
    }
}

#[tokio::test]
async fn ends_with_a_reason_at_a_line_that_is_no_json() {
    let make: MakeNoNameClient = {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        super::super::no_name_client::make(http)
    };
    let (output, _printed) = tokio::io::duplex(1 << 10);
    let ended = serve(make, &b"\n{no json}\n"[..], output).await;
    assert!(ended.unwrap_err().starts_with("A line on stdin is no JSON"));
}

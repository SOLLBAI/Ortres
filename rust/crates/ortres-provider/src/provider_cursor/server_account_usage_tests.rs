#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::Map;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

fn golden() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/cursor_usage/node.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `textOf` of rust-cursor-usage-golden.ts.
fn text_of(page: &Value, start: u64) -> String {
    if let Some(text) = page["text"].as_str() {
        return text.to_owned();
    }
    let mut events = Vec::new();
    for run in page["runs"].as_array().into_iter().flatten() {
        let first = start + run["from"].as_u64().unwrap();
        for index in 0..run["count"].as_u64().unwrap() {
            let mut event = Map::new();
            event.insert("timestamp".into(), (first + index).to_string().into());
            event.extend(run["event"].as_object().unwrap().clone());
            events.push(Value::Object(event));
        }
    }
    let mut body = page["fields"].as_object().cloned().unwrap_or_default();
    body.insert("usageEventsDisplay".into(), events.into());
    Value::Object(body).to_string()
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

async fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut received = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        received.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&received).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let mut lines = head.lines();
        let mut words = lines.next()?.split(' ');
        let headers: HashMap<String, String> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let length: usize = headers.get("content-length")?.parse().ok()?;
        if body.len() >= length {
            return Some(Request {
                method: words.next()?.to_owned(),
                path: words.next()?.to_owned(),
                headers,
                body: body.to_owned(),
            });
        }
    }
}

/// Answers as `case` says and keeps every request as the recorder writes it down.
async fn fake_cursor(case: Value, start: u64) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (case, seen) = (Arc::new(case), Arc::clone(&requests));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (case, seen) = (Arc::clone(&case), Arc::clone(&seen));
            tokio::spawn(async move {
                let Some(request) = read_request(&mut socket).await else {
                    return;
                };
                let header = |name: &str| request.headers.get(name).cloned().unwrap_or_default();
                seen.lock().unwrap().push(format!(
                    "{} {} {} {} {}",
                    request.method,
                    request.path,
                    header("authorization"),
                    header("connect-protocol-version"),
                    request.body
                ));
                let body: Value = serde_json::from_str(&request.body).unwrap();
                let page = case["pages"].get(&request.path).or_else(|| {
                    let team = body["teamId"].as_u64().map(|team| team.to_string());
                    let page = usize::try_from(body["page"].as_u64()?).ok()?;
                    case["usage"].get(team.unwrap_or_default())?.get(page - 1)
                });
                let (status, text) = match page {
                    Some(page) => (page["status"].as_u64().unwrap_or(200), text_of(page, start)),
                    None => (500, String::new()),
                };
                let response = format!(
                    "HTTP/1.1 {status} Answer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (endpoint, requests)
}

fn credential() -> CursorCredentialSource {
    CursorCredentialSource::ApiKey {
        api_key: "key".to_owned(),
    }
}

fn row(record: &UsageRecord) -> Value {
    json!([
        record.provider.as_str(),
        record.timestamp_ms,
        record.model,
        record.rate_model,
        record.session_id,
        record.totals.uncached_input_tokens,
        record.totals.cached_input_tokens,
        record.totals.cache_creation_tokens,
        record.totals.output_tokens,
        record.totals.reasoning_tokens,
        record.reported_cost_usd,
        "standard",
        record.dedupe_key,
    ])
}

#[tokio::test]
async fn reads_accounts_as_node_does() {
    let golden = golden();
    let start = golden["start"].as_u64().unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 52);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let node = &case["node"];
        let (endpoint, requests) = fake_cursor(case.clone(), start).await;
        let result = CursorAccountUsageReader::at(endpoint)
            .read(
                &credential(),
                case["since"].as_f64().unwrap(),
                case["until"].as_f64().unwrap(),
            )
            .await;
        assert_eq!(json!(result.account_key), node["accountKey"], "{name}");
        assert_eq!(json!(result.error), node["error"], "{name}");
        assert_eq!(json!(result.missing), node["missing"], "{name}");
        assert_eq!(json!(result.records.len()), node["count"], "{name}");
        let rows: Vec<Value> = result.records.iter().map(row).collect();
        let shown = if rows.len() > 12 {
            vec![rows[0].clone(), rows[rows.len() - 1].clone()]
        } else {
            rows.clone()
        };
        assert!(same_json(&Value::Array(shown), &node["records"]), "{name}");
        let text = js_json::stringify(&Value::Array(rows)).unwrap();
        assert_eq!(json!(sha256_hex(&text)), node["digest"], "{name}");
        if !node["requests"].is_null() {
            let mut requests = requests.lock().unwrap().clone();
            requests.sort_unstable();
            assert_eq!(json!(requests), node["requests"], "{name}");
        }
    }
}

#[tokio::test]
async fn keeps_a_session_until_cursor_refuses_it() {
    let golden = golden();
    let start = golden["start"].as_u64().unwrap();
    for (name, exchanges) in [("nothing at all", 1), ("signed out", 2)] {
        let cases = golden["cases"].as_array().unwrap();
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        let (endpoint, requests) = fake_cursor(case.clone(), start).await;
        let reader = CursorAccountUsageReader::at(endpoint);
        let first = reader.read(&credential(), 0.0, 10.0).await;
        assert_eq!(reader.read(&credential(), 0.0, 10.0).await, first);
        let requests = requests.lock().unwrap();
        let exchanged = requests
            .iter()
            .filter(|request| request.contains("/auth/exchange_user_api_key"));
        assert_eq!(exchanged.count(), exchanges, "{name}");
    }
}

#[test]
fn reads_times_as_javascript_numbers() {
    for (text, number) in [
        ("1780000000000", Some(1_780_000_000_000.0)),
        (" +1.5e3 ", Some(1500.0)),
        ("", None),
        ("  ", None),
        ("inf", None),
        ("NaN", None),
        ("1e999", None),
        ("12x", None),
    ] {
        assert_eq!(js_number(text), number, "{text:?}");
    }
}

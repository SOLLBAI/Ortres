use std::sync::Mutex;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Exit, Failure};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::rpc::{CHECK_IMAGES, REFRESH, admit, answer, answer_internal, changes};
use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpRequest, fetch_http_client};
use crate::inference::inference_image_checks::{COLOURS, challenge_image_url};
use crate::inference::inference_server_registry::test_support::respond;
use crate::project::project_clone_node::test_node::{FakeNode, start};
use crate::server_settings_codec::decode_server_settings;

const SETTINGS: &str = "internal.inference.settings";
const CURRENT: &str = "internal.inference.current";
const INTERNAL_REFRESH: &str = "internal.inference.refresh";

fn golden(name: &str) -> String {
    let folder = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/server.refreshInferenceServers/"
    );
    std::fs::read_to_string(format!("{folder}{name}")).unwrap()
}

/// What Node sends of `settings`.
fn sent(settings: &Value) -> Value {
    let decoded = decode_server_settings(settings).unwrap();
    json!({
        "inferenceServers": decoded["inferenceServers"],
        "secretProviders": {},
        "providerHealthRefreshIntervalMs": 0,
    })
}

/// The chat API of record.mjs: `qwen3-vl` names colours, `qwen3` refuses images.
fn chat(body: &[u8]) -> (u16, String) {
    let request: Value = serde_json::from_slice(body).unwrap();
    let Some(content) = request["messages"][0]["content"].as_array() else {
        return (400, "{\"error\":\"messages required\"}".to_owned());
    };
    let image = content.iter().find(|part| part["type"] == "image_url");
    let colour = image.map(|image| {
        let shown = |colour: &&&str| {
            challenge_image_url(colour).as_deref() == image["image_url"]["url"].as_str()
        };
        *COLOURS.iter().find(shown).unwrap()
    });
    let answer = match colour {
        Some(_) if request["model"] != "qwen3-vl" => {
            return (400, "{\"error\":\"no images\"}".to_owned());
        }
        Some(colour) => format!("It is {colour}."),
        None => "None.".to_owned(),
    };
    let choice = json!({ "message": { "content": answer }, "finish_reason": "stop" });
    (200, json!({ "choices": [choice] }).to_string())
}

/// The model server of server.json.
fn model_server() -> HttpClient {
    let fixture: Value = serde_json::from_str(&golden("server.json")).unwrap();
    let origin = format!("http://127.0.0.1:{}", fixture["port"]);
    let key = format!("Bearer {}", fixture["key"].as_str().unwrap());
    let answer = move |request: HttpRequest| {
        let path = request.url.strip_prefix(&origin);
        let path = path.ok_or_else(|| "connection refused".to_owned())?;
        let auth = request
            .headers
            .iter()
            .find(|(name, _)| name == "authorization");
        if path.starts_with("/v1/") && auth.is_none_or(|(_, value)| *value != key) {
            return Ok(respond(401, "{\"error\":\"api key required\"}"));
        }
        let route = format!("{} {path}", request.method);
        if route == "POST /v1/chat/completions" {
            let (status, body) = chat(&request.body.unwrap());
            return Ok(respond(status, &body));
        }
        let route = &fixture["routes"][&route];
        let Some(status) = route["status"].as_u64() else {
            return Ok(respond(404, ""));
        };
        let body = route["body"].as_str().unwrap();
        let mut response = respond(u16::try_from(status).unwrap(), body);
        if let Some(location) = route["location"].as_str() {
            let headers = &mut response.headers;
            headers.insert("location".to_owned(), location.to_owned());
        }
        Ok(response)
    };
    fetch_http_client(Arc::new(move |request| ready(answer(request)).boxed()))
}

/// Node, whose settings a test changes.
fn node_with(settings: &Arc<Mutex<Value>>) -> FakeNode {
    let settings = Arc::clone(settings);
    start(move |tag, _| {
        assert_eq!(tag, READ_SETTINGS);
        Exit::Success(settings.lock().unwrap().clone())
    })
}

fn host_over(node: &Arc<NodeCalls>) -> Arc<InferenceHost> {
    let (node, background) = (Arc::clone(node), LivePolicy::new());
    Arc::new(InferenceHost::new(node, background, model_server()))
}

async fn send(host: &InferenceHost, cache: &tempfile::TempDir, settings: &Value) {
    let payload = json!({ "cacheDir": cache.path(), "settings": settings });
    let taken = answer_internal(host, SETTINGS, &payload).await;
    assert_eq!(taken, Ok(Value::Null));
}

fn without_times(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(without_times),
        Value::Object(fields) => {
            for (name, field) in fields {
                if name == "checkedAt" && field.is_string() {
                    *field = json!("<time>");
                } else {
                    without_times(field);
                }
            }
        }
        _ => {}
    }
}

async fn next(stream: &mut ChunkStream) -> Vec<Value> {
    let next = tokio::time::timeout(Duration::from_secs(20), stream.next());
    next.await.unwrap().unwrap().unwrap()
}

/// Waits for the queue on the first server's snapshot. A probe can change the snapshot in between.
async fn until_queue(seen: &mut ChunkStream, wanted: Option<&Value>) {
    while next(seen).await[0][0].get("gatewayQueue") != wanted {}
}

/// One server called `gpu`, which runs one request at a time.
fn one_server() -> Value {
    sent(&json!({ "inferenceServers": { "gpu": {
        "baseUrl": "http://127.0.0.1:18772/v1",
        "apiKey": "fake-model-key",
        "maxConcurrency": 1,
    } } }))
}

#[tokio::test]
async fn answers_as_node_does() {
    let fixture: Value = serde_json::from_str(&golden("server.json")).unwrap();
    let settings = sent(&fixture["settings"]);
    let node = node_with(&Arc::new(Mutex::new(settings.clone())));
    let cache = tempfile::tempdir().unwrap();
    let host = host_over(&node.node);
    send(&host, &cache, &settings).await;
    let mut compared = 0;
    for line in golden("node.ndjson").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let tag = case["method"].as_str().unwrap();
        assert!(rpc::is_valid_input(tag, &case["payload"]));
        let mut ours = answer(&host, tag, &case["payload"]).await.unwrap();
        without_times(&mut ours);
        assert_eq!(ours, case["exit"]["value"], "{}", case["name"]);
        compared += 1;
    }
    assert_eq!(compared, 11);

    // The next process knows what the checks found.
    let next = host_over(&node.node);
    send(&next, &cache, &settings).await;
    let mut servers = answer(&next, REFRESH, &json!({})).await.unwrap();
    without_times(&mut servers);
    let checked = json!({ "supported": true, "source": "checked", "checkedAt": "<time>" });
    let model = &servers["inferenceServers"][0]["models"][0];
    assert_eq!(model["capabilities"]["image"], checked);
}

#[tokio::test]
async fn probes_the_settings_node_has_now() {
    let empty = sent(&json!({}));
    let now = Arc::new(Mutex::new(empty.clone()));
    let node = node_with(&now);
    let cache = tempfile::tempdir().unwrap();
    let host = host_over(&node.node);
    send(&host, &cache, &empty).await;
    let refresh = async || {
        let servers = answer_internal(&host, INTERNAL_REFRESH, &json!({ "id": "gpu" })).await;
        servers.unwrap()
    };
    assert_eq!(refresh().await, json!([]));
    *now.lock().unwrap() = one_server();
    let servers = refresh().await;
    assert_eq!(servers[0]["status"], "ready");
    // Node cannot read its settings: what is known stays.
    *now.lock().unwrap() = Value::Null;
    assert_eq!(refresh().await, servers);
    let current = answer_internal(&host, CURRENT, &json!({})).await;
    assert_eq!(current, Ok(servers));
}

#[tokio::test]
async fn follows_the_settings_node_sends() {
    let cache = tempfile::tempdir().unwrap();
    let host = host_over(&Arc::default());
    let mut seen = changes(Arc::clone(&host));
    send(&host, &cache, &sent(&json!({}))).await;
    assert_eq!(next(&mut seen).await, [json!([])]);
    send(&host, &cache, &one_server()).await;
    let checking = next(&mut seen).await;
    assert_eq!(checking[0][0]["status"], "checking");
    let probed = next(&mut seen).await;
    assert_eq!(probed[0][0]["status"], "ready");
}

#[tokio::test]
async fn hands_out_a_slot_until_its_stream_ends() {
    let cache = tempfile::tempdir().unwrap();
    let host = host_over(&Arc::default());
    send(&host, &cache, &one_server()).await;
    answer(&host, REFRESH, &json!({})).await.unwrap();
    let mut seen = changes(Arc::clone(&host));

    let ticket = |thread: &str| {
        let ticket = json!({ "serverId": "gpu", "purpose": "interactive", "threadId": thread });
        admit(Arc::clone(&host), &ticket)
    };
    let request = |thread: &str| json!({ "threadId": thread, "purpose": "interactive" });
    let mut first = ticket("t1");
    assert_eq!(next(&mut first).await, [Value::Null]);
    let running = json!({ "capacity": 1, "active": [request("t1")], "waiting": [] });
    until_queue(&mut seen, Some(&running)).await;
    let mut second = ticket("t2");
    assert!(second.next().now_or_never().is_none());
    let mut waiting = request("t2");
    waiting["position"] = json!(1);
    let both = json!({ "capacity": 1, "active": [request("t1")], "waiting": [waiting] });
    until_queue(&mut seen, Some(&both)).await;

    drop(first);
    assert_eq!(next(&mut second).await, [Value::Null]);
    let running = json!({ "capacity": 1, "active": [request("t2")], "waiting": [] });
    until_queue(&mut seen, Some(&running)).await;
    drop(second);
    until_queue(&mut seen, None).await;

    let mut refused = admit(Arc::clone(&host), &json!({ "serverId": "gpu" }));
    assert!(matches!(refused.next().await, Some(Err(Failure::Die(_)))));
}

#[tokio::test(start_paused = true)]
async fn knows_no_server_before_node_sent_its_settings() {
    let host = host_over(&Arc::default());
    let current = answer_internal(&host, CURRENT, &json!({})).await;
    assert_eq!(current, Ok(json!([])));
    let input = json!({ "serverId": "gpu", "model": "m" });
    for (tag, input) in [(REFRESH, json!({})), (CHECK_IMAGES, input)] {
        let unanswered = answer(&host, tag, &input).await;
        assert!(matches!(unanswered, Err(Failure::Die(_))), "{tag}");
    }
    let unread = answer_internal(&host, SETTINGS, &json!({ "settings": {} })).await;
    assert!(unread.is_err());
}

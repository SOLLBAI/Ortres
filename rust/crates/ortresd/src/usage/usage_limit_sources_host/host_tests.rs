use futures::stream::StreamExt as _;
use std::sync::Mutex;

use futures::future::ready;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::HttpRequest;
use crate::inference::inference_server_registry::test_support::respond;
use crate::project::project_clone_node::test_node::{FakeNode, start};
use crate::secrets::secret_host::test_support::told_by_node;
use crate::server_settings_codec::decode_server_settings;

const REFERENCE: &str = "op://Work/Hub/key";

fn golden(name: &str) -> String {
    let folder = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/provider.consumeResetCredit/"
    );
    std::fs::read_to_string(format!("{folder}{name}")).unwrap()
}

fn fixture() -> Value {
    serde_json::from_str(&golden("hub.json")).unwrap()
}

/// What Node sends of `settings`.
fn sent(settings: &Value) -> Value {
    let decoded = decode_server_settings(settings).unwrap();
    json!({
        "usageLimitSources": decoded["usageLimitSources"],
        "secretProviders": decoded["secretProviders"],
        "providerHealthRefreshIntervalMs": 0,
    })
}

/// The answers of fake-hub.mjs.
fn route(hub: &Value, path: &str, name: Option<&str>, body: &Value) -> (u16, Value) {
    match path {
        "/quota" => (200, hub["quota"].clone()),
        "/team/v0/management/auth-files" => (200, json!({ "files": hub["files"] })),
        "/team/v0/management/auth-files/models" => match hub["models"].get(name.unwrap()) {
            Some(models) => (200, json!({ "models": models })),
            None => (404, json!({})),
        },
        "/team/v0/management/reset-quota" => {
            let fails = hub["cooldownFails"].as_array().unwrap();
            let status = if fails.contains(&body["auth_index"]) {
                500
            } else {
                200
            };
            (status, json!({}))
        }
        "/team/v0/management/api-call" => {
            let url = body["url"].as_str().unwrap();
            let ok = |body: &Value| json!({ "status": 200, "body": body });
            let answer = if url.ends_with("/consume") {
                let data: Value = serde_json::from_str(body["data"].as_str().unwrap()).unwrap();
                hub["consume"][data["credit_id"].as_str().unwrap()].clone()
            } else if url.ends_with("/rate-limit-reset-credits") {
                ok(&hub["credits"])
            } else {
                ok(&hub["usage"][body["auth_index"].as_str().unwrap()])
            };
            let text = answer["body"].to_string();
            (
                200,
                json!({ "status_code": answer["status"], "body": text }),
            )
        }
        _ => (404, json!({})),
    }
}

fn fake_hub() -> HttpClient {
    let hub = fixture();
    let key = format!("Bearer {}", hub["key"].as_str().unwrap());
    Arc::new(move |request: HttpRequest| {
        let url = reqwest::Url::parse(&request.url).unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let mut headers = request.headers.iter();
        let auth = headers.find(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let (status, answer) = if auth.is_some_and(|(_, value)| *value == key) {
            let name = url.query_pairs().find(|(key, _)| key == "name");
            let name = name.map(|(_, value)| value.into_owned());
            let body = request.body.as_deref();
            let body = body.map_or(Value::Null, |body| serde_json::from_slice(body).unwrap());
            route(&hub, url.path(), name.as_deref(), &body)
        } else {
            (401, json!({ "error": "wrong key" }))
        };
        ready(Ok(respond(status, &answer.to_string()))).boxed()
    })
}

/// Node, whose settings a test changes.
fn node_with(settings: &Arc<Mutex<Value>>) -> FakeNode {
    let settings = Arc::clone(settings);
    start(move |tag, _| {
        assert_eq!(tag, READ_SETTINGS);
        Exit::Success(settings.lock().unwrap().clone())
    })
}

fn host_over(node: &FakeNode) -> Arc<UsageLimitSourcesHost> {
    let secrets = told_by_node(node, REFERENCE, "made-up-key");
    let calls = Arc::clone(&node.node);
    let host = UsageLimitSourcesHost::new(calls, LivePolicy::new(), secrets, fake_hub());
    Arc::new(host)
}

fn send(host: &UsageLimitSourcesHost, settings: &Value) {
    let payload = json!({ "settings": settings });
    assert_eq!(host.receive_settings(&payload), Some(()));
}

fn current(host: &UsageLimitSourcesHost) -> Value {
    let current = host.current().map(|service| service.current());
    Value::Array(current.unwrap_or_default())
}

async fn refresh(host: &UsageLimitSourcesHost) -> Value {
    let service = host.started().await.unwrap();
    service.refresh().await;
    Value::Array(service.current())
}

/// JSON has one kind of number, and the time of a reading is not a part of it.
fn comparable(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(comparable).collect(),
        Value::Object(fields) => {
            let field = |(name, field): (&String, &Value)| {
                let is_time = name == "checkedAt" && field.is_string();
                let field = if is_time {
                    json!("<time>")
                } else {
                    comparable(field)
                };
                (name.clone(), field)
            };
            Value::Object(fields.iter().map(field).collect())
        }
        Value::Number(number) => json!(number.as_f64()),
        value => value.clone(),
    }
}

fn exit(answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(value) => json!({ "_tag": "Success", "value": value }),
        Err(Failure::Fail(error)) => {
            json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] })
        }
        Err(other) => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn answers_as_node_does() {
    let settings = sent(&fixture()["settings"]);
    let node = node_with(&Arc::new(Mutex::new(settings.clone())));
    let host = host_over(&node);
    send(&host, &settings);
    let recorded = golden("node.ndjson");
    let mut lines = recorded
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let theirs = lines.next().unwrap();
    let ours = refresh(&host).await;
    assert_eq!(comparable(&ours), comparable(&theirs["snapshots"]));
    let mut compared = 0;
    for case in lines {
        assert_eq!(case["method"], CONSUME_RESET_CREDIT);
        let payload = &case["payload"];
        assert!(is_valid_consume(payload));
        let ours = exit(consume_for_client(Some(&host), payload).await);
        assert_eq!(ours, case["exit"], "{}", case["name"]);
        compared += 1;
    }
    assert_eq!(compared, 15);
}

#[tokio::test]
async fn reads_the_settings_node_has_now() {
    let empty = sent(&json!({}));
    let now = Arc::new(Mutex::new(empty.clone()));
    let node = node_with(&now);
    let host = host_over(&node);
    // Nothing is read before Node has sent its settings.
    assert_eq!(current(&host), json!([]));
    send(&host, &empty);
    assert_eq!(refresh(&host).await, json!([]));
    *now.lock().unwrap() = sent(&fixture()["settings"]);
    let read = refresh(&host).await;
    assert_eq!(read.as_array().unwrap().len(), 4);
    let current = current(&host);
    assert_eq!(current, read);
    assert!(!current.to_string().contains("made-up-key"));
}

#[tokio::test]
async fn reads_a_key_from_the_secret_provider_node_sent() {
    let mut settings = sent(&fixture()["settings"]);
    let hub = settings["usageLimitSources"]["hub"].clone();
    settings["usageLimitSources"] = json!({ "hub": hub });
    settings["usageLimitSources"]["hub"]["managementKey"] =
        json!({ "provider": "vault", "reference": REFERENCE });
    settings["secretProviders"] = json!({
        "vault": { "kind": "one_password", "label": "Team vault", "config": { "account": "example" } },
    });
    let node = node_with(&Arc::new(Mutex::new(settings.clone())));
    let host = host_over(&node);
    send(&host, &settings);
    let read = refresh(&host).await;
    assert_eq!(read[0].get("error"), None, "{read}");
    assert_eq!(read[0]["accounts"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn follows_the_settings_node_sends() {
    let empty = sent(&json!({}));
    let now = Arc::new(Mutex::new(empty.clone()));
    let node = node_with(&now);
    let host = host_over(&node);
    send(&host, &empty);
    let mut seen = host.when_started().await.unwrap().stream_changes();
    let mut next = async || {
        let next = tokio::time::timeout(Duration::from_secs(20), seen.next());
        next.await.unwrap().unwrap()
    };
    assert_eq!(next().await, Vec::<Value>::new());
    let settings = sent(&fixture()["settings"]);
    *now.lock().unwrap() = settings.clone();
    send(&host, &settings);
    assert_eq!(next().await.len(), 4);
}

#[tokio::test]
async fn leaves_a_client_to_node_until_it_has_started() {
    let node = node_with(&Arc::default());
    let host = host_over(&node);
    let credit = json!({ "sourceId": "hub", "accountId": "a", "creditId": "c" });
    let handed_back = Err(hand_back_because(Deferred::Unsupported));
    assert_eq!(consume_for_client(None, &credit).await, handed_back);
    assert_eq!(consume_for_client(Some(&host), &credit).await, handed_back);
    assert_eq!(host.receive_settings(&json!({ "settings": null })), None);
    assert!(host.current().is_none());
}

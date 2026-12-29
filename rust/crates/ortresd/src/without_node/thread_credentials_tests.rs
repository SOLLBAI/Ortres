//! Against what Node answered (rust/fixtures/golden/thread_credentials/node.json), one step after
//! another.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::to_bytes;
use axum::http::Request as HttpRequest;
use pretty_assertions::assert_eq;

use super::*;
use crate::auth::owner::Answering;
use crate::mcp::caller::identify;
use crate::node_calls::{NodeCallError, NodeCalls};

const NODE: &str = include_str!("../../../../fixtures/golden/thread_credentials/node.json");
const LONG: Duration = Duration::from_secs(30);

fn no_servers() -> Snapshots {
    Arc::new(Vec::new)
}

struct Replay {
    node: Arc<NodeCalls>,
    settings: Arc<Mutex<Value>>,
    now: Arc<AtomicI64>,
    /// What the recording calls the values that differ in every run.
    names: HashMap<String, String>,
}

/// The recorder's threads: some have a project on a forge, and of some nothing is known.
fn forges() -> ServesThread {
    Arc::new(|thread_id| {
        let forge = match thread_id.as_str() {
            "thread-gone" | "thread-unread" => None,
            other => Some(other == "thread-forge"),
        };
        std::future::ready(forge).boxed()
    })
}

impl Replay {
    fn new() -> Self {
        let server = json!({
            "baseUrl": "http://127.0.0.1:1234/v1", "apiKey": "saved-key", "enabled": true,
        });
        let mut off = server.clone();
        off["enabled"] = json!(false);
        let settings = json!({ "inferenceServers": { "local": server, "off": off } });
        let settings = Arc::new(Mutex::new(settings));
        let read = Arc::clone(&settings);
        let credentials = ThreadCredentials::new(
            Arc::new(move || {
                let settings = Arc::new(read.lock().unwrap().clone());
                std::future::ready(Some(settings)).boxed()
            }),
            forges(),
            no_servers(),
        );
        let now = Arc::new(AtomicI64::new(1_000));
        let clock = Arc::clone(&now);
        let options = McpSessionRegistryOptions {
            liveness_window_ms: None,
            now: Some(Arc::new(move || clock.load(Ordering::SeqCst) as f64)),
        };
        let address = Some("0.0.0.0:43123".parse().unwrap());
        let registry = make_with_options("environment-1", address, &options);
        credentials.hold(registry).unwrap();
        let node = Arc::<NodeCalls>::default();
        node.answer_here(credentials.answer_here());
        Self {
            node,
            settings,
            now,
            names: HashMap::new(),
        }
    }

    fn fill(&self, value: &Value) -> Value {
        let text = self.names.iter().fold(value.to_string(), |text, named| {
            text.replace(&format!("{{{{{}}}}}", named.0), named.1)
        });
        serde_json::from_str(&text).unwrap()
    }

    fn change(&self, change: &Value) {
        let mut settings = self.settings.lock().unwrap();
        for (name, value) in change.as_object().unwrap() {
            if name != "inferenceServers" {
                settings[name] = value.clone();
                continue;
            }
            let servers = settings[name].as_object_mut().unwrap();
            for (id, server) in value.as_object().unwrap() {
                if server.is_null() {
                    servers.remove(id);
                } else {
                    servers.insert(id.clone(), server.clone());
                }
            }
        }
    }

    async fn asked(&mut self, step: &Value) {
        let name = step["step"].as_str().unwrap();
        let payload = self.fill(&step["payload"]);
        let answer = self.node.call(step["tag"].as_str().unwrap(), payload, LONG);
        let Some(expected) = step.get("answer") else {
            let refused = answer.await;
            assert!(matches!(refused, Err(NodeCallError::Failed(_))), "{name}");
            return;
        };
        let answer = answer.await.unwrap_or_else(|_| panic!("{name} failed"));
        for (named, place) in step["keep"].as_object().unwrap() {
            let value = answer.pointer(place.as_str().unwrap()).unwrap();
            let value = value.as_str().unwrap();
            let value = value.strip_prefix("Bearer ").unwrap_or(value).to_owned();
            assert!(!value.contains('.') && value.len() >= 36, "{name}");
            self.names.insert(named.clone(), value);
        }
        assert_eq!(sorted(answer), sorted(self.fill(expected)), "{name}");
    }

    /// A request to `/mcp` that nobody is named for.
    async fn refused(&self, step: &Value) {
        let name = step["step"].as_str().unwrap();
        let mut request = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "127.0.0.1");
        for (name, value) in step["headers"].as_object().unwrap() {
            request = request.header(name, value.as_str().unwrap());
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let caller = identify(&Answering::Node, peer, &parts).await;
        let caller = caller.unwrap_or_else(|_| panic!("{name}"));
        let Err(refusal) = caller.without_node(&self.node, &parts).await else {
            panic!("{name} was let in");
        };
        let (parts, body) = refusal.into_parts();
        assert_eq!(json!(parts.status.as_u16()), step["status"], "{name}");
        let body = to_bytes(body, usize::MAX).await.unwrap();
        assert_eq!(body, step["body"].as_str().unwrap(), "{name}");
        let mut headers: BTreeMap<&str, &str> = (parts.headers.iter())
            .map(|(name, value)| (name.as_str(), value.to_str().unwrap()))
            .collect();
        // Compression is a layer that the recording is without.
        assert_eq!(headers.remove("vary"), Some("Accept-Encoding"), "{name}");
        assert_eq!(json!(headers), step["answered"], "{name}");
    }
}

/// The order of the capabilities says nothing.
fn sorted(mut answer: Value) -> Value {
    if let Some(Value::Array(capabilities)) = answer.get_mut("capabilities") {
        capabilities.sort_by_key(Value::to_string);
    }
    answer
}

#[tokio::test]
async fn answers_every_recorded_step_as_node_did() {
    let steps: Vec<Value> = serde_json::from_str(NODE).unwrap();
    let mut replay = Replay::new();
    for step in &steps {
        if let Some(passed) = step["passes"].as_i64() {
            replay.now.fetch_add(passed, Ordering::SeqCst);
        } else if let Some(change) = step.get("settings") {
            replay.change(change);
        } else if step["tag"].is_string() {
            replay.asked(step).await;
        } else {
            replay.refused(step).await;
        }
    }
    assert!(replay.names.len() > 10);
}

#[tokio::test]
async fn names_the_agent_of_a_request_once_for_all_of_it() {
    let mut replay = Replay::new();
    let steps: Vec<Value> = serde_json::from_str(NODE).unwrap();
    replay.asked(&steps[0]).await;
    let request = HttpRequest::builder()
        .header("host", "127.0.0.1")
        .header("authorization", format!("Bearer {}", replay.names["forge"]));
    let (parts, ()) = request.body(()).unwrap().into_parts();
    let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let caller = identify(&Answering::Node, peer, &parts).await;
    let caller = caller.unwrap_or_else(|_| panic!("refused"));
    let caller = caller.without_node(&replay.node, &parts).await;
    let caller = caller.unwrap_or_else(|_| panic!("refused"));
    // Nobody is asked again.
    let scope = caller.scope(&NodeCalls::default(), &parts).await.unwrap();
    assert_eq!(scope.thread.unwrap().thread_id, "thread-forge");
    assert_eq!(scope.forge, Some(true));
}

#[tokio::test]
async fn answers_nothing_before_it_is_open_or_without_settings() {
    let none: ReadSettings = Arc::new(|| std::future::ready(None).boxed());
    let credentials = ThreadCredentials::new(none, forges(), no_servers());
    let node = Arc::<NodeCalls>::default();
    node.answer_here(credentials.answer_here());
    let issue = json!({
        "op": "issue",
        "threadId": "thread-forge",
        "providerInstanceId": "replay",
        "browserToolsAvailable": false,
        "capabilities": [],
        "subagent": false,
        "inferenceServerId": "local",
    });
    let caller = json!({ "method": "POST", "headers": {} });
    for (tag, payload) in [(CREDENTIALS, &issue), (CALLER, &caller)] {
        let answer = node.call(tag, payload.clone(), LONG).await;
        let expected = defect("The thread credentials are not open yet");
        assert_eq!(answer, Err(NodeCallError::Failed(expected)));
    }

    let home = tempfile::tempdir().unwrap();
    let address: SocketAddr = "[::1]:4000".parse().unwrap();
    credentials.open(home.path(), address).unwrap();
    assert!(credentials.open(home.path(), address).is_err());
    let answer = node.call(CREDENTIALS, issue.clone(), LONG).await;
    let expected = defect("The settings could not be read");
    assert_eq!(answer, Err(NodeCallError::Failed(expected)));
    let mut unlinked = issue;
    unlinked["inferenceServerId"] = Value::Null;
    let issued = node.call(CREDENTIALS, unlinked, LONG).await.unwrap();
    assert_eq!(issued["endpoint"], "http://[::1]:4000/mcp");
    let id = std::fs::read_to_string(home.path().join("environment-id")).unwrap();
    assert_eq!(issued["environmentId"], id.trim());
    // Settings that cannot be read have every switch off.
    let caller = json!({
        "method": "POST",
        "headers": { "authorization": issued["authorizationHeader"] },
    });
    let named = node.call(CALLER, caller, LONG).await.unwrap();
    assert_eq!(named["linkedEnvironments"], false);
    assert_eq!(named["workflows"], false);
}

#[tokio::test]
async fn lends_a_harness_process_a_credential_until_it_gives_it_back() {
    let settings = Arc::new(json!({
        "inferenceServers": { "local": {
            "baseUrl": "http://127.0.0.1:1234/v1", "apiKey": "saved-key", "enabled": true,
        } },
        "providerInstances": {
            "opencode": { "inferenceServerId": "local" },
            "cloud": {},
        },
    }));
    let credentials = ThreadCredentials::new(
        Arc::new(move || std::future::ready(Some(Arc::clone(&settings))).boxed()),
        forges(),
        Arc::new(|| {
            vec![json!({
                "id": "local",
                "displayName": "Local",
                "status": "ready",
                "apiProtocols": ["chat-completions"],
                "models": [{ "id": "m", "servedContextWindow": 1000 }],
            })]
        }),
    );
    let home = tempfile::tempdir().unwrap();
    let address: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    credentials.open(home.path(), address).unwrap();
    let registry = credentials.opened().unwrap();
    let node = Arc::<NodeCalls>::default();
    node.answer_here(credentials.answer_here());
    let ask = async |payload: Value| node.call(ORCHESTRATION_CODEX, payload, LONG).await;
    let lend = |instance: &str, protocol: &str| {
        json!({
            "op": "gatewayCredential",
            "leaseId": "a",
            "providerInstanceId": instance,
            "protocol": protocol,
        })
    };
    let release = json!({ "op": "gatewayRelease", "leaseId": "a" });

    for unmanaged in [
        lend("cloud", "chat-completions"),
        lend("opencode", "responses"),
        release.clone(),
    ] {
        assert_eq!(ask(unmanaged).await, Ok(Value::Null));
    }
    let first = ask(lend("opencode", "chat-completions")).await.unwrap();
    assert_eq!(
        first["server"],
        json!({
            "serverId": "local",
            "displayName": "Local",
            "models": [{ "id": "m", "contextWindow": 1000 }],
        })
    );
    assert_eq!(first["credential"]["serverId"], "local");
    let base_url = "http://127.0.0.1:4000/inference/local/v1";
    assert_eq!(first["credential"]["baseUrl"], base_url);
    let token = |lent: &Value| lent["credential"]["token"].as_str().unwrap().to_owned();
    let caller = registry.resolve_inference(&token(&first)).unwrap();
    assert_eq!(caller.provider_instance_id.as_deref(), Some("opencode"));
    assert_eq!(caller.thread_id, None);

    // The same process again, with one lease.
    let second = ask(lend("opencode", "chat-completions")).await.unwrap();
    assert!(registry.resolve_inference(&token(&first)).is_none());
    assert!(registry.resolve_inference(&token(&second)).is_some());
    assert_eq!(ask(release).await, Ok(Value::Null));
    assert!(registry.resolve_inference(&token(&second)).is_none());

    let chat = InferenceApiProtocol::ChatCompletions;
    let lent = credentials.background_credential("opencode", chat).await;
    let (lent, lease) = lent.unwrap();
    let caller = registry.resolve_inference(&lent.credential.token).unwrap();
    assert_eq!(caller.provider_instance_id, None);
    lease.release().await;
    assert!(registry.resolve_inference(&lent.credential.token).is_none());
    assert!(
        credentials
            .background_credential("cloud", chat)
            .await
            .is_none()
    );

    let of_codex = json!({ "op": "runtime", "leaseId": "a" });
    assert!(node.ask_here(ORCHESTRATION_CODEX, &of_codex).is_none());
}

#[tokio::test]
async fn looks_for_the_forge_of_a_thread_once_a_minute() {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let none: ReadSettings = Arc::new(|| std::future::ready(None).boxed());
    let credentials = ThreadCredentials::new(
        none,
        Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::future::ready(None).boxed()
        }),
        no_servers(),
    );
    assert_eq!(credentials.forge_of("thread-1").await, None);
    assert_eq!(credentials.forge_of("thread-1").await, None);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    credentials.forge_of("thread-2").await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

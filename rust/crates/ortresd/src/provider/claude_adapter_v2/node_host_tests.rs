//! The other side is `apps/server/src/ortresd/OrtresdClaudeInstances.test.ts`.

use crate::node_calls::test_link::FakeLink as _;
use futures::StreamExt as _;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::super::DRIVER;
use super::super::test_harness::*;
use super::*;
use crate::claude_model_options::bundled_claude_model_catalog;
use crate::provider::claude_code_model_routes::ResolveSettingsOptions;

struct Node {
    calls: Arc<NodeCalls>,
    /// The tag and the payload of each request.
    seen: Arc<SyncMutex<Vec<(String, Value)>>>,
    answering: tokio::task::JoinHandle<()>,
}

impl Node {
    fn answering(answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> Self {
        let calls = Arc::new(NodeCalls::default());
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let mut requests = calls.subscribe();
        let (answers, requested) = (Arc::clone(&calls), Arc::clone(&seen));
        let answering = tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let tag = request["tag"].as_str().unwrap();
                    let payload = &request["payload"];
                    lock(&requested).push((tag.to_owned(), payload.clone()));
                    let id = request["id"].as_u64().unwrap();
                    answers.answer(id, Exit::Success(answer(tag, payload)));
                }
            }
        });
        Self {
            calls,
            seen,
            answering,
        }
    }

    /// What a session needs, with the routes of a Bedrock account.
    fn serving() -> Self {
        Self::answering(|tag, payload| match payload["op"].as_str() {
            Some("catalog") => {
                let mut catalog = bundled_claude_model_catalog();
                catalog["overageIncluded"] = "Opus".into();
                catalog
            }
            None => {
                assert_eq!(tag, ORCHESTRATION_CLAUDE_MODELS);
                json!({ "models": [{
                    "value": "haiku",
                    "resolvedModel": "us.anthropic.claude-haiku-4-5-20251001-v1:0",
                }] })
            }
            _ => Value::Null,
        })
    }

    async fn leave(self) -> Arc<NodeCalls> {
        self.answering.abort();
        let _ = self.answering.await;
        self.calls
    }

    fn payloads(&self, op: &str) -> Vec<Value> {
        let seen = lock(&self.seen);
        let payloads = seen.iter().map(|(_, payload)| payload);
        payloads
            .filter(|payload| payload["op"] == op)
            .cloned()
            .collect()
    }
}

fn away() -> Arc<NodeCalls> {
    Arc::new(NodeCalls::default())
}

fn input(config: Value) -> ProviderDriverCreateInput<Value> {
    ProviderDriverCreateInput {
        instance_id: "claude_work".to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config,
        inference_server_id: None,
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

struct Made {
    make: MakeAdapter,
    seen: Arc<SyncMutex<Seen>>,
    attachments: tempfile::TempDir,
    home: tempfile::TempDir,
}

/// The adapters over a CLI that is recorded in `seen`.
fn made(node: Arc<NodeCalls>) -> Made {
    let seen = Arc::new(SyncMutex::new(Seen::default()));
    let (attachments, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let env = super::super::test_harness::driver_env(
        &seen,
        Options::default(),
        text(attachments.path()),
        text(home.path()),
    );
    Made {
        make: make_adapters(node, env),
        seen,
        attachments,
        home,
    }
}

async fn harness(node: &Node) -> Harness {
    let made = made(Arc::clone(&node.calls));
    let adapter = (made.make)(input(json!({}))).await.ok().unwrap();
    Harness::over(made.seen, adapter, made.attachments, made.home).await
}

#[tokio::test]
async fn keeps_the_adapter_of_an_instance_until_its_input_changes() {
    let node = Node::serving();
    let made = made(Arc::clone(&node.calls));
    let get = async |config: Value| (made.make)(input(config)).await.ok().unwrap();
    let first = get(json!({})).await;
    assert_eq!(
        (first.instance_id(), first.driver()),
        ("claude_work", DRIVER)
    );
    assert!(Arc::ptr_eq(&first, &get(json!({})).await));
    let changed = get(json!({ "launchArgs": "--verbose" })).await;
    assert!(!Arc::ptr_eq(&first, &changed));
}

#[tokio::test]
async fn an_error_does_not_quote_the_settings() {
    let made = made(away());
    let config = json!({ "binaryPath": ["private-value"] });
    let error = (made.make)(input(config)).await.err().unwrap();
    assert_eq!(error, "The settings of this Claude instance are not valid.");
}

#[tokio::test(start_paused = true)]
async fn a_turn_runs_on_the_models_and_routes_of_node() {
    let node = Node::serving();
    let harness = harness(&node).await;
    let mut turn = harness.turn("routed", 1, "hello");
    turn["modelSelection"]["model"] = "claude-haiku-4-5".into();
    harness.start(turn).await.unwrap();
    assert_eq!(harness.options()["model"], "haiku");
    let seen = lock(&node.seen).clone();
    let (_, routed) = seen
        .iter()
        .find(|(tag, _)| tag == ORCHESTRATION_CLAUDE_MODELS)
        .unwrap();
    assert_eq!(routed["providerInstanceId"], "claude_work");
    assert_eq!(
        routed["cwd"],
        harness.turn("cwd", 1, "")["runtimePolicy"]["cwd"]
    );
}

#[tokio::test(start_paused = true)]
async fn tells_node_of_the_session_and_its_usage_limits() {
    let node = Node::serving();
    let harness = harness(&node).await;
    harness
        .start(harness.turn("told", 1, "hello"))
        .await
        .unwrap();
    harness
        .offer(system_frame("init", "init-1", json!({})))
        .await;
    harness
        .offer(json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed_warning",
                // Named by the bucket that Node's status check saw.
                "rateLimitType": "seven_day_overage_included",
                "utilization": 0.5,
            },
            "uuid": "rate-limit",
            "session_id": NATIVE_SESSION,
        }))
        .await;
    harness.settle().await;
    let started = node.payloads("started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["providerInstanceId"], "claude_work");
    let limits = node.payloads("usageLimits");
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0]["providerInstanceId"], "claude_work");
    let window = &limits[0]["report"]["windows"][0];
    assert_eq!(window["id"], "seven_day_opus");
    assert_eq!(window["usedPercent"], 50.0);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_session_and_a_turn_without_an_answer() {
    let made_away = made(away());
    let error = (made_away.make)(input(json!({}))).await.err().unwrap();
    assert_eq!(error, UNANSWERED);

    let node = Node::serving();
    let harness = harness(&node).await;
    let adapter = Arc::clone(&harness.adapter);
    let _calls = node.leave().await;
    let turn = harness.turn("away", 1, "hello");
    let refused = harness.start(turn).await.unwrap_err();
    assert!(refused.to_cause().to_string().contains(UNANSWERED));
    assert_eq!(harness.processes(), 0);
    let session = decode(json!({
        "threadId": "thread-2",
        "providerSessionId": "provider-session-2",
        "modelSelection": model_selection(),
        "runtimePolicy": runtime_policy("/repo"),
    }));
    let refused = adapter.open_session(session).await.err().unwrap();
    assert!(refused.to_cause().to_string().contains(UNANSWERED));
}

#[tokio::test(start_paused = true)]
async fn starts_no_cli_when_node_does_not_say_whether_it_is_updated() {
    let harness = Harness::with(Options {
        installation_gate: Some(Arc::new(NodeInstallationGate(away()))),
        ..Options::default()
    })
    .await;
    let refused = harness.start(harness.turn("gate", 1, "hello")).await;
    assert!(refused.is_err());
    assert_eq!(harness.processes(), 0);
}

#[tokio::test]
async fn launch_settings_that_pick_the_model_keep_the_catalog_and_stay_here() {
    let node = Node::serving();
    let route = node_routes(&node.calls, "claude_work");
    let base: ClaudeModelCatalog = decode(bundled_claude_model_catalog());
    let launch = json!({ "env": { "ANTHROPIC_API_KEY": "private-value" } });
    let kept = route(base.clone(), None, Some(launch)).await.unwrap();
    assert_eq!(kept, base);
    assert!(lock(&node.seen).is_empty());
    let routed = route(base.clone(), None, None).await.unwrap();
    assert_ne!(routed, base);
    let unanswered = node_routes(&away(), "claude_work");
    assert_eq!(unanswered(base, None, None).await.unwrap_err(), UNANSWERED);
}

fn environment(config_dir: &str) -> Vec<(String, String)> {
    vec![("CLAUDE_CONFIG_DIR".to_owned(), config_dir.to_owned())]
}

#[tokio::test]
async fn node_reads_its_own_config_folder_and_the_worker_any_other() {
    let node = Node::answering(|_, payload| match payload["op"].as_str().unwrap() {
        "worker" => json!({
            "executablePath": "/nowhere/ortres-node",
            "isExecutable": true,
            "entry": "",
        }),
        _ => match payload["method"].as_str().unwrap() {
            "resolveSettings" => {
                json!({ "result": { "effective": { "model": "opus" }, "sources": [] } })
            }
            "getSubagentMessages" => json!({ "result": [{ "type": "user" }] }),
            _ => json!({ "failed": "Session not found" }),
        },
    });
    let host = environment("/home/claude");
    let history: Arc<dyn ClaudeHistory> = Arc::new(NodeHistory::new(
        Arc::clone(&node.calls),
        Some("/home/claude".to_owned()),
    ));

    let resolve = resolve_claude_settings(Arc::clone(&history), host.clone());
    let resolved = resolve(ResolveSettingsOptions {
        cwd: Some("/repo".to_owned()),
        setting_sources: vec!["user".to_owned()],
        server_managed_settings: None,
    });
    assert_eq!(
        resolved.await.unwrap().effective,
        json!({ "model": "opus" })
    );
    let read = subagent_messages(Arc::clone(&history), host.clone());
    let messages = read("s".to_owned(), "a".to_owned(), json!({ "limit": 1 })).await;
    assert_eq!(messages, Ok(vec![json!({ "type": "user" })]));
    let options = json!({ "dir": "/repo" });
    let forked = history.run("forkSession", "s", &options, &host).await;
    assert_eq!(forked.unwrap_err().cause.to_string(), "Session not found");

    let asked = node.payloads("history");
    let asked: Vec<(&str, &str, Value)> = asked
        .iter()
        .map(|payload| {
            let options = payload["options"].as_str().unwrap();
            (
                payload["method"].as_str().unwrap(),
                payload["sessionId"].as_str().unwrap(),
                serde_json::from_str(options).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        asked,
        [
            (
                "resolveSettings",
                "none",
                json!({ "cwd": "/repo", "settingSources": ["user"] })
            ),
            (
                "getSubagentMessages",
                "s",
                json!({ "limit": 1, "agentId": "a" })
            ),
            ("forkSession", "s", options.clone()),
        ]
    );

    // The worker that Node names does not exist here.
    let other = environment("/home/work");
    for (method, environment) in [("forkSession", &other), ("getSessionMessages", &host)] {
        let error = history.run(method, "s", &options, environment).await;
        let error = error.unwrap_err().cause.to_string();
        assert!(error.contains("ortres-node"), "{error}");
    }
    assert_eq!(node.payloads("history").len(), 3);
    assert_eq!(node.payloads("worker").len(), 1);
}

#[tokio::test]
async fn a_server_without_node_reads_the_files_of_claude_itself() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("settings.json"), r#"{ "model": "opus" }"#).unwrap();
    let node = away();
    node.answer_here(Box::new(|tag, _| {
        assert_ne!(tag, ORCHESTRATION_CLAUDE, "nothing here can answer it");
        None
    }));
    let resolve = resolve_claude_settings(Arc::new(LocalHistory), claude_home(home.path()));
    let resolved = resolve(ResolveSettingsOptions {
        cwd: Some(text(home.path())),
        setting_sources: vec!["user".to_owned()],
        server_managed_settings: None,
    });
    assert_eq!(resolved.await.unwrap().effective["model"], "opus");
}

#[tokio::test]
async fn an_unanswered_history_fails_and_is_asked_again() {
    let host = environment("/home/claude");
    let history = NodeHistory::new(away(), Some("/home/claude".to_owned()));
    for method in ["forkSession", "getSessionMessages"] {
        let error = history.run(method, "s", &json!({}), &host).await;
        assert_eq!(error.unwrap_err().method, method);
    }
    assert!(history.worker.get().is_none());
}

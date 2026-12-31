//! The other side is `apps/server/src/ortresd/OrtresdCodexInstances.test.ts`.

use crate::node_calls::test_link::FakeLink as _;
use std::sync::Mutex as SyncMutex;

use futures::StreamExt as _;
use ortres_protocol::Exit;
use ortres_provider::provider_core::server_usage_limits::ServerProviderUsageWindow;
use pretty_assertions::assert_eq;

use super::super::adapter_tests::create_tests::{RecordingFactory, adapter_env, no_app_server};
use super::super::adapter_tests::harness::{Setup, lock};
use super::*;

type Seen = Arc<SyncMutex<Vec<Value>>>;

/// Node, answering every request at once.
fn node(answer: impl Fn(&Value) -> Value + Send + 'static) -> (Arc<NodeCalls>, Seen) {
    let (calls, seen) = (Arc::new(NodeCalls::default()), Seen::default());
    let mut requests = calls.subscribe();
    let (answers, requested) = (Arc::clone(&calls), Arc::clone(&seen));
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                assert_eq!(request["tag"], ORCHESTRATION_CODEX);
                let payload = &request["payload"];
                lock(&requested).push(payload.clone());
                let id = request["id"].as_u64().unwrap();
                answers.answer(id, Exit::Success(answer(payload)));
            }
        }
    });
    (calls, seen)
}

fn away() -> Arc<NodeCalls> {
    Arc::new(NodeCalls::default())
}

fn ops(seen: &Seen) -> Vec<String> {
    let seen = lock(seen);
    let ops = seen.iter().map(|payload| payload["op"].as_str().unwrap());
    ops.map(str::to_owned).collect()
}

fn runtime_answer(payload: &Value) -> Value {
    match payload["op"].as_str().unwrap() {
        "runtime" => json!({ "runtime": {
            "binaryPath": "/managed/codex",
            "homePath": "/managed/home",
            "launchArgs": "-c managed=true",
            "environment": { "CODEX_HOME": "/managed/home" },
            "revision": "profile-1",
        } }),
        "runtimeRenew" => json!(true),
        "gateway" => json!({ "resolution": null }),
        _ => Value::Null,
    }
}

fn input(config: Value, environment: Vec<Value>) -> ProviderDriverCreateInput<Value> {
    ProviderDriverCreateInput {
        instance_id: "codex".to_owned(),
        display_name: None,
        accent_color: None,
        environment,
        enabled: true,
        config,
        inference_server_id: None,
    }
}

fn no_snapshot() -> SnapshotOf {
    Arc::new(|_| None)
}

fn make_adapter(node: Arc<NodeCalls>) -> (MakeAdapter, Arc<RecordingFactory>) {
    let launches = Arc::new(RecordingFactory::default());
    let env = adapter_env(no_app_server(), &launches);
    (make_node_codex_adapter(node, env, no_snapshot()), launches)
}

/// The error of a session of `input`; [`RecordingFactory`] never opens one.
async fn open(make: &MakeAdapter, input: ProviderDriverCreateInput<Value>) -> Value {
    let adapter = make(input).await.unwrap_or_else(|error| panic!("{error}"));
    let setup = Setup::new("node-host", Vec::new());
    match adapter.open_session(setup.open_input()).await {
        Ok(_) => panic!("the session opened"),
        Err(error) => error.to_cause(),
    }
}

#[tokio::test]
async fn keeps_the_adapter_of_an_instance_until_its_input_changes() {
    let (make, _) = make_adapter(away());
    let get = async |config: Value| make(input(config, Vec::new())).await.ok().unwrap();
    let first = get(json!({})).await;
    assert_eq!((first.instance_id(), first.driver()), ("codex", "codex"));
    assert!(Arc::ptr_eq(&first, &get(json!({})).await));
    let changed = get(json!({ "launchArgs": "-c other=true" })).await;
    assert!(!Arc::ptr_eq(&first, &changed));
}

#[tokio::test]
async fn an_error_does_not_quote_the_settings() {
    let (make, _) = make_adapter(away());
    let config = json!({ "binaryPath": ["private-value"] });
    let error = make(input(config, Vec::new())).await.err().unwrap();
    assert_eq!(error, "The settings of this Codex instance are not valid.");
}

#[tokio::test(start_paused = true)]
async fn a_managed_session_starts_with_nodes_runtime_and_gives_it_back() {
    let (node, seen) = node(runtime_answer);
    let (make, launches) = make_adapter(node);
    open(&make, input(json!({ "setupMode": "managed" }), Vec::new())).await;
    // Paused time moves on once every task waits, so the release has been sent.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(
        ops(&seen),
        ["runtime", "runtimeRenew", "gateway", "runtimeRelease"]
    );
    let lease_id = lock(&seen)[0]["leaseId"].clone();
    assert!(lease_id.is_string());
    assert_eq!(lock(&seen)[3]["leaseId"], lease_id);
    let launches = lock(&launches.0);
    let launch = &launches[0];
    assert_eq!(launch.settings.binary_path, "/managed/codex");
    assert_eq!(launch.settings.home_path, "/managed/home");
    assert_eq!(launch.settings.launch_args, "-c managed=true");
    // Node already merged the environment.
    assert_eq!(
        launch.environment,
        HashMap::from([("CODEX_HOME".to_owned(), "/managed/home".to_owned())])
    );
}

#[tokio::test(start_paused = true)]
async fn renews_a_runtime_for_as_long_as_its_scope_is_open() {
    let (node, seen) = node(runtime_answer);
    let scope = ProviderAuthScope::make();
    let runtime = node_runtime(node, "codex".to_owned())(scope.clone())
        .await
        .unwrap();
    assert_eq!(runtime.revision, "profile-1");
    let renewals = || {
        let ops = ops(&seen);
        ops.iter().filter(|op| *op == "runtimeRenew").count()
    };
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(renewals(), 3);
    scope.close().await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(renewals(), 3);
    assert_eq!(ops(&seen).last().unwrap(), "runtimeRelease");
}

#[tokio::test]
async fn a_refused_or_unanswered_runtime_opens_nothing() {
    let refused =
        json!({ "instanceId": "codex", "operation": "runtime", "detail": "Sign in first." });
    let (refusing, _) = node(move |payload| match payload["op"].as_str() {
        Some("runtime") => json!({ "refused": refused }),
        _ => Value::Null,
    });
    let unanswered = "Could not prepare the managed Codex runtime. Try again.";
    for (node, detail) in [(refusing, "Sign in first."), (away(), unanswered)] {
        let (make, launches) = make_adapter(node);
        let error = open(&make, input(json!({ "setupMode": "managed" }), Vec::new())).await;
        assert_eq!(error["cause"]["_tag"], "ProviderSetupError");
        assert_eq!(error["cause"]["detail"], detail);
        assert!(lock(&launches.0).is_empty());
    }
}

#[tokio::test]
async fn an_own_sign_in_starts_in_the_codex_home_of_its_environment() {
    let (node, seen) = node(runtime_answer);
    let (make, launches) = make_adapter(node);
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().to_string_lossy().into_owned();
    let variable = json!({ "name": "CODEX_HOME", "value": home, "sensitive": false });
    open(&make, input(json!({}), vec![variable])).await;
    assert_eq!(ops(&seen), ["gateway"]);
    let launches = lock(&launches.0);
    assert_eq!(launches[0].settings.home_path, home);
    assert_eq!(launches[0].environment["HOST_VALUE"], "kept");
}

#[tokio::test]
async fn never_falls_back_to_the_cloud_login_when_the_link_is_local_or_unknown() {
    let (down, _) = node(
        |_| json!({ "resolution": { "managed": false, "reason": "The server is down.", "local": true } }),
    );
    let unknown = "Could not check the inference server of this provider. Try again.";
    for (node, reason) in [(down, "The server is down."), (away(), unknown)] {
        let (make, launches) = make_adapter(node);
        let error = open(&make, input(json!({}), Vec::new())).await;
        let message = error["cause"]["message"].as_str().unwrap();
        assert!(message.starts_with(reason), "{message}");
        assert!(lock(&launches.0).is_empty());
    }
}

#[tokio::test]
async fn reads_the_server_an_instance_is_linked_to() {
    let (node, _) = node(|_| {
        json!({ "resolution": { "managed": true, "server": {
            "serverId": "rtx",
            "displayName": "RTX",
            "models": [{ "id": "qwen", "contextWindow": 32_768, "images": false }],
        } } })
    });
    let server = NodeGateway(node)
        .managed_server("codex", InferenceApiProtocol::Responses)
        .await;
    let model = ManagedInferenceModel {
        id: "qwen".to_owned(),
        context_window: Some(32_768),
        max_output_tokens: None,
        reasoning_efforts: None,
        images: Some(false),
    };
    assert_eq!(
        server,
        Some(ManagedInferenceServer {
            server_id: "rtx".to_owned(),
            display_name: "RTX".to_owned(),
            models: vec![model],
        })
    );
}

#[tokio::test]
async fn an_unchecked_version_is_refused_rather_than_guessed() {
    let (node, _) = node(|payload| match payload["version"].as_str() {
        Some("0.1.0") => json!({ "advisory": {
            "status": "broken",
            "message": null,
            "recommendedVersion": "0.2.0",
            "recommendedRange": null,
        } }),
        _ => json!({ "advisory": null }),
    });
    let check = node_compatibility(node, "codex".to_owned());
    let advisory = check("0.1.0".to_owned()).await.unwrap().unwrap();
    assert_eq!(advisory.status, "broken");
    assert_eq!(advisory.recommended_version.as_deref(), Some("0.2.0"));
    assert_eq!(check("0.2.0".to_owned()).await, Ok(None));
    let unchecked = node_compatibility(away(), "codex".to_owned());
    let error = unchecked("0.2.0".to_owned()).await.unwrap_err();
    assert_eq!(error.instance_id, "codex");
}

#[tokio::test]
async fn sends_usage_limits_and_reads_the_snapshot_of_node() {
    let (node, seen) = node(|_| Value::Null);
    let snapshot_of: SnapshotOf = Arc::new(|instance_id| {
        assert_eq!(instance_id, "codex");
        let model = json!({
            "slug": "gpt-5", "name": "GPT-5", "isCustom": false, "capabilities": null,
        });
        Some(json!({ "version": "0.166.0", "models": [model] }))
    });
    let options = options(&node, &snapshot_of, "codex", false);
    assert_eq!((options.codex_version)().await.as_deref(), Some("0.166.0"));
    let models = (options.models)().await;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].slug, "gpt-5");

    let window = ServerProviderUsageWindow {
        id: "seven_day".to_owned(),
        kind: "weekly".to_owned(),
        label: "Weekly".to_owned(),
        model_ids: None,
        provider_ids: None,
        used_percent: 25.0,
        resets_at: None,
        window_duration_mins: None,
    };
    let report = ProviderUsageLimitsReport {
        windows: vec![window],
        checked_at: "2026-04-10T00:05:00.000Z".to_owned(),
        auth_label: None,
        complete: Some(true),
    };
    (options.on_usage_limits)(report).await;
    assert_eq!(
        *lock(&seen),
        [json!({
            "op": "usageLimits",
            "providerInstanceId": "codex",
            "report": {
                "windows": [{
                    "id": "seven_day", "kind": "weekly", "label": "Weekly", "usedPercent": 25.0,
                }],
                "checkedAt": "2026-04-10T00:05:00.000Z",
                "complete": true,
            },
        })]
    );
}

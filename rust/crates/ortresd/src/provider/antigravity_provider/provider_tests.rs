//! `apps/server/src/provider/AntigravityProvider.test.ts`: the cases that run on lines 1–457.
//! The rest call `onAvailableCommands`, `onSignedOut`, `onSignedIn` or `snapshotForCwd`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::future::pending;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::StreamExt;
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_managed_provider::ManagedProviderHost;
use ortres_provider::provider_core::server_snapshot::ManagedServerProvider;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::*;

const CHECKED_AT: &str = "2026-10-09T12:00:00.000Z";

fn initialize_result(version: &str) -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
            "sessionCapabilities": { "list": {}, "resume": {} },
        },
        "authMethods": [{ "id": "oauth-personal", "name": "Log in with Google" }],
        "agentInfo": {
            "name": "antigravity-acp",
            "title": "Google Antigravity",
            "version": version,
        },
    })
}

fn model_options() -> Vec<Value> {
    [
        ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
        ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)"),
        ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
        ("gemini-3.7-flash-high", "Gemini 3.7 Flash (High)"),
        ("gemini-3.7-flash-medium", "Gemini 3.7 Flash (Medium)"),
        ("gemini-3.7-flash-low", "Gemini 3.7 Flash (Low)"),
        ("gemini-3.6-flash-high", "Gemini 3.6 Flash (High)"),
        ("gemini-3.6-flash-medium", "Gemini 3.6 Flash (Medium)"),
        ("gemini-3.6-flash-low", "Gemini 3.6 Flash (Low)"),
        ("gemini-pro-agent", "Gemini 3.1 Pro (High)"),
        ("gemini-3.1-pro-low", "Gemini 3.1 Pro (Low)"),
    ]
    .into_iter()
    .map(|(value, name)| json!({ "value": value, "name": name }))
    .collect()
}

fn model_config(current_value: &str, options: Value) -> Value {
    json!({
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": current_value,
        "options": options,
    })
}

fn legacy_models() -> Value {
    let available: Vec<Value> = model_options()
        .iter()
        .map(|option| json!({ "modelId": option["value"], "name": option["name"] }))
        .collect();
    json!({ "currentModelId": "gemini-3.7-flash-high", "availableModels": available })
}

fn session_setup_result() -> Value {
    json!({
        "sessionId": "session-1",
        "models": legacy_models(),
        "configOptions": [
            model_config("gemini-3.7-flash-high", Value::Array(model_options())),
            {
                "id": "mode",
                "name": "Session Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "default",
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "yolo", "name": "YOLO" },
                ],
            },
        ],
    })
}

fn models_of(setup: &Value) -> Vec<Value> {
    build_antigravity_models_from_session(setup, &HashMap::new())
}

fn slugs(models: &[Value]) -> Vec<&str> {
    models
        .iter()
        .filter_map(|model| model["slug"].as_str())
        .collect()
}

// AntigravityProvider.test.ts:203
#[test]
fn uses_legacy_session_models_only_when_model_config_is_absent() {
    let from_legacy = models_of(&json!({ "models": legacy_models() }));
    assert_eq!(from_legacy, models_of(&session_setup_result()));
    let mut emptied = session_setup_result();
    emptied["configOptions"] = json!([model_config("gemini-3.7-flash-high", json!([]))]);
    assert_eq!(models_of(&emptied), Vec::<Value>::new());
}

// AntigravityProvider.test.ts:216
#[test]
fn flattens_native_option_groups_without_combining_distinct_model_ids() {
    let options = model_options();
    let models = models_of(&json!({
        "configOptions": [model_config("gemini-pro-agent", json!([
            { "groupId": "Flash", "name": "Flash", "options": [options[3], options[4]] },
            { "groupId": "Pro", "name": "Pro", "options": [options[9], options[3]] },
        ]))],
    }));
    assert_eq!(
        slugs(&models),
        [
            "gemini-3.7-flash-high",
            "gemini-3.7-flash-medium",
            "gemini-pro-agent"
        ]
    );
    let default = models.iter().find(|model| model["isDefault"] == true);
    assert_eq!(default.unwrap()["slug"], "gemini-pro-agent");
    let aliased = models
        .iter()
        .find(|model| model["aliases"] == json!([ANTIGRAVITY_DEFAULT_MODEL]));
    assert_eq!(aliased.unwrap()["slug"], "gemini-pro-agent");
}

// AntigravityProvider.test.ts:240
#[test]
fn labels_models_that_share_a_display_name_with_their_ids() {
    let models = models_of(&json!({
        "configOptions": [model_config("gemini-3.8-flash", json!([
            { "value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash" },
            { "value": "gemini-3.8-flash-preview", "name": "Gemini 3.8 Flash" },
        ]))],
    }));
    let names: Vec<&Value> = models.iter().map(|model| &model["name"]).collect();
    assert_eq!(
        names,
        [
            "Gemini 3.8 Flash",
            "Gemini 3.8 Flash (gemini-3.8-flash-preview)"
        ]
    );
}

fn thinking(current_value: &str, levels: &[&str]) -> Value {
    let options: Vec<Value> = levels
        .iter()
        .map(|level| json!({ "value": level, "name": level }))
        .collect();
    json!({
        "id": "thinking_level",
        "name": "Thinking Level",
        "category": "thought_level",
        "type": "select",
        "currentValue": current_value,
        "options": options,
    })
}

// AntigravityProvider.test.ts:259
#[test]
fn offers_each_model_only_the_thinking_levels_it_reported_when_selected() {
    let levels = ["low", "high"];
    let models = build_antigravity_models_from_session(
        &json!({ "configOptions": [
            model_config("gemini", json!([
                { "value": "gemini", "name": "Gemini" },
                { "value": "claude", "name": "Claude" },
                { "value": "plain", "name": "Plain" },
                { "value": "unseen", "name": "Unseen" },
            ])),
            thinking("high", &levels),
        ]}),
        &HashMap::from([
            ("claude".to_owned(), Some(thinking("low", &levels))),
            ("plain".to_owned(), None),
        ]),
    );
    let thinking_of = |slug: &str| {
        models
            .iter()
            .find(|model| model["slug"] == slug)
            .and_then(|model| model["capabilities"]["optionDescriptors"].get(0))
    };
    assert_eq!(thinking_of("gemini").unwrap()["id"], "thinking_level");
    assert_eq!(thinking_of("gemini").unwrap()["currentValue"], "high");
    assert_eq!(thinking_of("claude").unwrap()["id"], "thinking_level");
    assert_eq!(thinking_of("claude").unwrap()["currentValue"], "low");
    assert_eq!(thinking_of("plain"), None);
    assert_eq!(thinking_of("unseen"), None);
}

struct Harness {
    provider: AntigravityProvider,
    initial: watch::Sender<Option<Value>>,
    probe: Arc<Mutex<Option<Value>>>,
    probe_calls: Arc<AtomicUsize>,
    safety: Arc<Mutex<bool>>,
    safety_calls: Arc<AtomicUsize>,
}

#[derive(Default)]
struct HarnessOptions {
    auth: Option<(&'static str, &'static str)>,
    disabled: bool,
    unsafe_helper: bool,
    probe_usage:
        Option<Arc<dyn Fn() -> BoxFuture<'static, ServerProviderUsageLimits> + Send + Sync>>,
}

fn host() -> ManagedProviderHost {
    ManagedProviderHost {
        get_settings: Arc::new(|| Ok(json!({}))),
        subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
        should_run_background_work: Arc::new(|_| false),
        await_server_ready: None,
        log_error: Arc::new(|error| panic!("{error}")),
    }
}

async fn harness(options: HarnessOptions) -> Harness {
    let initial = watch::Sender::new(None::<Value>);
    let probe = Arc::new(Mutex::new(None::<Value>));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let safety = Arc::new(Mutex::new(!options.unsafe_helper));
    let safety_calls = Arc::new(AtomicUsize::new(0));
    let provider = make_antigravity_provider(
        AntigravityProviderOptions {
            enabled: !options.disabled,
            environment: HashMap::new(),
            stamp_identity: Arc::new(|mut draft| {
                draft.insert("instanceId".to_owned(), json!("antigravity-test"));
                draft.insert("driver".to_owned(), json!("antigravity"));
                serde_json::from_value(Value::Object(draft)).unwrap()
            }),
            probe: {
                let initial = initial.clone();
                let next = Arc::clone(&probe);
                let calls = Arc::clone(&probe_calls);
                Arc::new(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let mut initial = initial.subscribe();
                    let next = next.lock().unwrap().clone();
                    async move {
                        match next {
                            Some(response) => Ok(response),
                            None => Ok(initial
                                .wait_for(Option::is_some)
                                .await
                                .unwrap()
                                .clone()
                                .unwrap()),
                        }
                    }
                    .boxed()
                })
            },
            supports_text_generation: {
                let safety = Arc::clone(&safety);
                let calls = Arc::clone(&safety_calls);
                Arc::new(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let safe = *safety.lock().unwrap();
                    async move { safe }.boxed()
                })
            },
            probe_usage: options.probe_usage,
            clear_usage: None,
            auth: options.auth.map(|(auth_type, label)| AntigravityAuthLabel {
                auth_type: auth_type.to_owned(),
                label: label.to_owned(),
            }),
            remembered_runtime_modes: None,
            remember_runtime_modes: None,
            now_iso: Arc::new(|| CHECKED_AT.to_owned()),
            sleep: Arc::new(|_| pending().boxed()),
        },
        host(),
    )
    .await
    .unwrap();
    Harness {
        provider,
        initial,
        probe,
        probe_calls,
        safety,
        safety_calls,
    }
}

fn snapshot_json(provider: &AntigravityProvider) -> Value {
    json!(provider.get_snapshot())
}

async fn next_matching(
    changes: &mut BoxStream<'_, ServerProvider>,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let snapshot = json!(changes.next().await.expect("the provider still publishes"));
        if matches(&snapshot) {
            return snapshot;
        }
    }
}

impl Harness {
    async fn initialize_with(&self, response: Value) {
        let mut changes = self.provider.snapshot.stream_changes();
        self.initial.send_replace(Some(response));
        next_matching(&mut changes, |snapshot| {
            snapshot["installed"] == true || snapshot["status"] == "error"
        })
        .await;
    }

    async fn initialize(&self) {
        self.initialize_with(initialize_result("1.5.12")).await;
    }

    async fn start_session(&self, version: &str, cwd: Option<&str>) {
        self.provider
            .on_session_started(&initialize_result(version), &session_setup_result(), cwd)
            .await;
    }
}

// AntigravityProvider.test.ts:367
#[tokio::test]
async fn does_not_probe_or_run_helper_safety_checks_while_disabled() {
    let harness = harness(HarnessOptions {
        disabled: true,
        ..HarnessOptions::default()
    })
    .await;
    let snapshot = json!(harness.provider.snapshot.refresh().await);
    assert_eq!(snapshot["enabled"], false);
    assert_eq!(snapshot["installed"], false);
    assert_eq!(snapshot["status"], "disabled");
    assert_eq!(snapshot["auth"]["status"], "unknown");
    assert_eq!(snapshot["models"], json!([]));
    assert_eq!(snapshot["setup"]["canAuthenticate"], true);
    assert_eq!(snapshot["setup"]["canInstall"], true);
    assert_eq!(snapshot["showInteractionModeToggle"], false);
    assert_eq!(snapshot["supportsConversationRollback"], true);
    assert_eq!(snapshot["supportsTextGeneration"], false);
    assert_eq!(harness.probe_calls.load(Ordering::SeqCst), 0);
    assert_eq!(harness.safety_calls.load(Ordering::SeqCst), 0);
}

// AntigravityProvider.test.ts:387
#[tokio::test]
async fn treats_initialize_as_installation_proof_not_account_or_model_discovery() {
    for auth in [
        None,
        Some(("oauth-personal", "Google account")),
        Some(("oauth-business", "Gemini Enterprise")),
        Some(("gemini-api-key", "Gemini API key")),
        Some(("agent-platform", "Agent Platform")),
    ] {
        let harness = harness(HarnessOptions {
            auth,
            ..HarnessOptions::default()
        })
        .await;
        let before = snapshot_json(&harness.provider);
        assert_eq!(before["installed"], false);
        assert_eq!(before["status"], "warning");
        assert_eq!(before["auth"]["status"], "unknown");
        assert_eq!(before["models"], json!([]));
        harness.initialize().await;
        let snapshot = snapshot_json(&harness.provider);
        assert_eq!(snapshot["installed"], true);
        assert_eq!(snapshot["status"], "warning");
        assert_eq!(snapshot["version"], "1.5.12");
        assert_eq!(snapshot["auth"]["status"], "unknown");
        if let Some((auth_type, _)) = auth {
            assert_eq!(snapshot["auth"]["type"], auth_type);
        }
        let message = match auth {
            Some((kind @ ("gemini-api-key" | "agent-platform"), label)) => {
                assert!(!kind.is_empty());
                format!("Antigravity is installed. Connect with {label} to load models.")
            }
            _ => "Antigravity is installed. Google account access is not checked yet.".to_owned(),
        };
        assert_eq!(snapshot["message"], message);
        assert_eq!(snapshot["models"], json!([]));
        assert_eq!(harness.probe_calls.load(Ordering::SeqCst), 1);
    }
}

// AntigravityProvider.test.ts:592
#[tokio::test]
async fn does_not_guess_a_version_before_a_custom_launchers_first_handshake() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize_with(initialize_result("unknown")).await;
    assert_eq!(snapshot_json(&harness.provider)["version"], Value::Null);
}

// AntigravityProvider.test.ts:604
#[tokio::test]
async fn does_not_replace_a_handshake_version_with_an_unknown_custom_launcher_probe() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_session("1.5.13", None).await;
    *harness.probe.lock().unwrap() = Some(initialize_result("unknown"));
    let snapshot = json!(harness.provider.snapshot.refresh().await);
    assert_eq!(snapshot["version"], "1.5.13");
}

// AntigravityProvider.test.ts:744
#[tokio::test]
async fn exposes_helper_support_only_when_the_supplied_safety_check_allows_it() {
    let harness = harness(HarnessOptions {
        unsafe_helper: true,
        ..HarnessOptions::default()
    })
    .await;
    harness.initialize().await;
    harness.start_session("1.5.12", None).await;
    assert_eq!(
        snapshot_json(&harness.provider)["supportsTextGeneration"],
        false
    );
    *harness.safety.lock().unwrap() = true;
    *harness.probe.lock().unwrap() = Some(initialize_result("1.5.12"));
    harness.provider.snapshot.refresh().await;
    assert_eq!(
        snapshot_json(&harness.provider)["supportsTextGeneration"],
        true
    );
}

// AntigravityProvider.test.ts:889
#[tokio::test]
async fn reports_ready_and_starts_sessions_while_one_shared_quota_read_is_pending() {
    let reads = Arc::new(AtomicUsize::new(0));
    let started = watch::Sender::new(false);
    let result = watch::Sender::new(None::<ServerProviderUsageLimits>);
    let probe_usage = {
        let reads = Arc::clone(&reads);
        let started = started.clone();
        let result = result.clone();
        Arc::new(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            started.send_replace(true);
            let mut result = result.subscribe();
            async move {
                result
                    .wait_for(Option::is_some)
                    .await
                    .unwrap()
                    .clone()
                    .unwrap()
            }
            .boxed()
        })
    };
    let harness = harness(HarnessOptions {
        probe_usage: Some(probe_usage),
        ..HarnessOptions::default()
    })
    .await;
    let mut published = harness.provider.snapshot.stream_changes();
    harness.initialize().await;
    started
        .subscribe()
        .wait_for(|started| *started)
        .await
        .unwrap();
    harness.start_session("1.5.12", Some("/workspace")).await;
    harness.start_session("1.5.12", Some("/other")).await;
    let ready = snapshot_json(&harness.provider);
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["auth"]["status"], "authenticated");
    assert!(ready.get("usageLimits").is_none_or(Value::is_null));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    result.send_replace(Some(ServerProviderUsageLimits {
        checked_at: CHECKED_AT.to_owned(),
        windows: vec![
            ortres_provider::provider_core::server_usage_limits::ServerProviderUsageWindow {
                id: "gemini-5h".to_owned(),
                kind: "session".to_owned(),
                label: "Gemini · 5-hour".to_owned(),
                model_ids: None,
                provider_ids: None,
                used_percent: 10.0,
                resets_at: None,
                window_duration_mins: None,
            },
        ],
        zero_spend_cap: None,
        credential_fingerprint: None,
        reset_credits: None,
        external_usage: None,
        unavailable: None,
    }));
    let snapshot = next_matching(&mut published, |snapshot| {
        snapshot
            .get("usageLimits")
            .is_some_and(|limits| !limits.is_null())
    })
    .await;
    let limits = &snapshot["usageLimits"];
    assert_eq!(limits["checkedAt"], CHECKED_AT);
    assert_eq!(limits["windows"][0]["id"], "gemini-5h");
    assert_eq!(limits["windows"][0]["usedPercent"].as_f64(), Some(10.0));
}

// Lines 381–420 have no case of their own that runs without part 2.
#[test]
fn native_commands_are_trimmed_and_listed_once() {
    assert_eq!(
        native_commands(&[
            json!({ "name": "plan", "description": " Create a plan ", "input": { "hint": " What " } }),
            json!({ "name": "plan", "description": "again" }),
            json!({ "name": " ", "description": "" }),
            json!({ "name": "logout", "description": "", "input": { "hint": " " } }),
        ]),
        [
            json!({ "name": "plan", "description": "Create a plan", "input": { "hint": "What" } }),
            json!({ "name": "logout" }),
        ]
    );
}

#[test]
fn a_missing_installation_is_read_from_the_error() {
    let setup = |operation: &str, detail: &str| {
        AntigravityProbeError::Setup(ProviderSetupError {
            instance_id: "antigravity-test".to_owned(),
            operation: operation.to_owned(),
            detail: detail.to_owned(),
        })
    };
    assert!(is_missing_installation(&setup(
        "resolve",
        "The runtime CHANGED ON DISK."
    )));
    assert!(!is_missing_installation(&setup(
        "start",
        "Antigravity is not installed."
    )));
    assert!(is_missing_installation(&AntigravityProbeError::Spawn {
        command_missing: true
    }));
    assert!(!is_missing_installation(&AntigravityProbeError::Acp));
}

#[test]
fn only_the_latest_workspaces_are_kept() {
    let workspaces = (0..40).map(|index| json!(index)).collect();
    let kept = keep_latest_workspaces(workspaces);
    assert_eq!(kept.as_array().unwrap().len(), MAX_WORKSPACE_SNAPSHOTS);
    assert_eq!(kept[0], 8);
}

//! Every case of `apps/server/src/provider/AntigravityProvider.test.ts`.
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

type Probe =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Value, AntigravityProbeError>> + Send + Sync>;
type ProbeUsage = Arc<dyn Fn() -> BoxFuture<'static, ServerProviderUsageLimits> + Send + Sync>;

struct Harness {
    provider: AntigravityProvider,
    initial: watch::Sender<Option<Value>>,
    probe: Arc<Mutex<Option<Probe>>>,
    probe_calls: Arc<AtomicUsize>,
    safety: Arc<Mutex<bool>>,
    safety_calls: Arc<AtomicUsize>,
    saved_runtime_modes: Arc<Mutex<Vec<Vec<String>>>>,
}

#[derive(Default)]
struct HarnessOptions {
    auth: Option<(&'static str, &'static str)>,
    disabled: bool,
    unsafe_helper: bool,
    probe_usage: Option<ProbeUsage>,
    remembered_runtime_modes: Option<Vec<String>>,
}

fn commands() -> Vec<Value> {
    vec![
        json!({ "name": "plan", "description": "Create a plan", "input": { "type": "text", "hint": "What to plan" } }),
        json!({ "name": "logout", "description": "Sign out of Google" }),
    ]
}

fn expected_commands() -> Value {
    json!([
        { "name": "plan", "description": "Create a plan", "input": { "hint": "What to plan" } },
        { "name": "logout", "description": "Sign out of Google" },
    ])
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
    let probe = Arc::new(Mutex::new(None::<Probe>));
    let saved_runtime_modes: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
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
                            Some(probe) => probe().await,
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
            remembered_runtime_modes: options.remembered_runtime_modes,
            remember_runtime_modes: Some({
                let saved = Arc::clone(&saved_runtime_modes);
                Arc::new(move |modes| {
                    saved.lock().unwrap().push(modes);
                    async {}.boxed()
                })
            }),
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
        saved_runtime_modes,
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

    /// `Ref.set(harness.probe, …)` with a settled result.
    fn probe_with(&self, result: Result<Value, AntigravityProbeError>) {
        *self.probe.lock().unwrap() = Some(Arc::new(move || {
            let result = result.clone();
            async move { result }.boxed()
        }));
    }

    fn snapshot(&self) -> Value {
        snapshot_json(&self.provider)
    }

    fn snapshot_for(&self, cwd: &str) -> Value {
        json!(self.provider.snapshot_for_cwd(cwd, None))
    }

    async fn refresh(&self) -> Value {
        json!(self.provider.snapshot.refresh().await)
    }

    async fn start_workspace(&self) {
        self.start_session("1.5.12", Some("/workspace")).await;
        self.provider
            .on_available_commands(&commands(), Some("/workspace"));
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
    harness.probe_with(Ok(initialize_result("unknown")));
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
    harness.probe_with(Ok(initialize_result("1.5.12")));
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

/// `toMatchObject`: every member of `expected` is in `actual`; arrays match item by item.
fn assert_matches(actual: &Value, expected: &Value) {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, expected) in expected {
                assert_matches(actual.get(key).unwrap_or(&Value::Null), expected);
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len());
            for (actual, expected) in actual.iter().zip(expected) {
                assert_matches(actual, expected);
            }
        }
        _ => assert_eq!(actual, expected),
    }
}

fn has_usage(snapshot: &Value) -> bool {
    snapshot
        .get("usageLimits")
        .is_some_and(|limits| !limits.is_null())
}

fn usage(minute: u32, windows: Value, unavailable: Option<&str>) -> ServerProviderUsageLimits {
    use ortres_provider::provider_core::server_usage_limits::{
        ServerProviderUnavailable, ServerProviderUsageWindow,
    };
    let text = |window: &Value, key: &str| window[key].as_str().unwrap().to_owned();
    ServerProviderUsageLimits {
        checked_at: format!("2026-10-09T12:{minute:02}:00.000Z"),
        windows: windows
            .as_array()
            .unwrap()
            .iter()
            .map(|window| ServerProviderUsageWindow {
                id: text(window, "id"),
                kind: text(window, "kind"),
                label: text(window, "label"),
                model_ids: None,
                provider_ids: None,
                used_percent: window["usedPercent"].as_f64().unwrap(),
                resets_at: None,
                window_duration_mins: None,
            })
            .collect(),
        zero_spend_cap: None,
        credential_fingerprint: None,
        reset_credits: None,
        external_usage: None,
        unavailable: unavailable.map(|reason| ServerProviderUnavailable {
            reason: reason.to_owned(),
            message: None,
        }),
    }
}

fn settled(limits: ServerProviderUsageLimits) -> ProbeUsage {
    Arc::new(move || {
        let limits = limits.clone();
        async move { limits }.boxed()
    })
}

fn settable_usage(first: ServerProviderUsageLimits) -> (Arc<Mutex<ProbeUsage>>, ProbeUsage) {
    let next = Arc::new(Mutex::new(settled(first)));
    let probe: ProbeUsage = {
        let next = Arc::clone(&next);
        Arc::new(move || {
            let read = Arc::clone(&*next.lock().unwrap());
            read()
        })
    };
    (next, probe)
}

// AntigravityProvider.test.ts:302. `mergeProviderSnapshot` merges models with
// `mergeProviderModels`, which is the ported half.
#[test]
fn keeps_each_models_probed_thinking_levels_after_a_restart_observes_only_the_active_model() {
    let deep = thinking("low", &["low", "medium", "high", "xhigh"]);
    let setup = json!({ "configOptions": [
        model_config("neon", json!([
            { "value": "neon", "name": "Neon" },
            { "value": "carbon", "name": "Carbon" },
            { "value": "fixed", "name": "Fixed effort" },
        ])),
        deep,
    ]});
    let probed = build_antigravity_models_from_session(
        &setup,
        &HashMap::from([
            (
                "carbon".to_owned(),
                Some(thinking("low", &["low", "medium", "high"])),
            ),
            ("fixed".to_owned(), None),
        ]),
    );
    let restarted = build_antigravity_models_from_session(
        &setup,
        &HashMap::from([("neon".to_owned(), Some(deep.clone()))]),
    );
    let provider = json!({
        "instanceId": "antigravity-test",
        "driver": "antigravity",
        "status": "ready",
        "enabled": true,
        "installed": true,
        "version": null,
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-11-23T01:00:00.000Z",
        "slashCommands": [],
        "skills": [],
        "models": restarted,
    });
    let merged = crate::provider::provider_registry::merge_provider_models(
        &provider, &probed, &restarted, false,
    );
    let levels_of = |slug: &str| -> Vec<String> {
        merged
            .iter()
            .find(|model| model["slug"] == slug)
            .and_then(|model| model["capabilities"]["optionDescriptors"].get(0))
            .and_then(|descriptor| descriptor["options"].as_array())
            .into_iter()
            .flatten()
            .map(|option| option["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(levels_of("neon"), ["low", "medium", "high", "xhigh"]);
    assert_eq!(levels_of("carbon"), ["low", "medium", "high"]);
    assert_eq!(levels_of("fixed"), Vec::<String>::new());
}

// AntigravityProvider.test.ts:421
#[tokio::test]
async fn offers_auto_only_while_the_signed_in_session_advertises_agys_own_auto() {
    let without_auto = json!(["approval-required", "auto-accept-edits", "full-access"]);
    let with_auto = json!([
        "approval-required",
        "auto-accept-edits",
        "auto",
        "full-access"
    ]);
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    let mut setup = session_setup_result();
    setup["modes"] = json!({
        "currentModeId": "default",
        "availableModes": [
            { "id": "default", "name": "Default" },
            { "id": "auto", "name": "Auto" },
        ],
    });
    let initialized = initialize_result("1.5.12");
    let modes = || harness.snapshot()["supportedRuntimeModes"].clone();
    assert_eq!(modes(), without_auto);
    harness
        .provider
        .on_session_started(&initialized, &setup, None)
        .await;
    assert_eq!(modes(), with_auto);
    harness.start_session("1.5.12", None).await;
    assert_eq!(modes(), without_auto);
    harness
        .provider
        .on_session_started(&initialized, &setup, None)
        .await;
    harness.provider.on_signed_out().await;
    assert_eq!(modes(), without_auto);
    assert_eq!(
        json!(*harness.saved_runtime_modes.lock().unwrap()),
        json!([with_auto, without_auto, with_auto, without_auto])
    );

    // A restart offers what the last session advertised before any session starts.
    let restarted = self::harness(HarnessOptions {
        remembered_runtime_modes: serde_json::from_value(with_auto.clone()).unwrap(),
        ..HarnessOptions::default()
    })
    .await;
    restarted.initialize().await;
    assert_eq!(restarted.snapshot()["supportedRuntimeModes"], with_auto);
}

// AntigravityProvider.test.ts:477
#[tokio::test]
async fn publishes_session_metadata_and_native_commands_without_another_health_probe() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    let mut changes = harness.provider.snapshot.stream_changes();
    harness.start_workspace().await;
    let snapshot = next_matching(&mut changes, |snapshot| {
        snapshot["auth"]["status"] == "authenticated" && snapshot["slashCommands"] != json!([])
    })
    .await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["auth"]["type"], "oauth-personal");
    assert_eq!(snapshot["supportsTextGeneration"], true);
    assert_matches(
        &snapshot["models"],
        &Value::Array(models_of(&session_setup_result())),
    );
    assert_eq!(snapshot["slashCommands"], expected_commands());
    assert_eq!(
        harness.snapshot_for("/workspace")["slashCommands"],
        expected_commands()
    );
    assert_eq!(harness.probe_calls.load(Ordering::SeqCst), 1);
}

// AntigravityProvider.test.ts:506
#[tokio::test]
async fn keeps_a_workspaces_native_commands_when_the_catalog_reports_its_own() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_workspace().await;
    // The catalog probe runs in a scratch directory and reports no cwd.
    harness
        .provider
        .on_available_commands(&commands()[1..], None);
    assert_eq!(
        harness.snapshot_for("/workspace")["slashCommands"],
        expected_commands()
    );
    assert_eq!(
        harness.snapshot()["slashCommands"],
        json!([expected_commands()[1]])
    );
}

// AntigravityProvider.test.ts:523
#[tokio::test]
async fn clears_all_account_metadata_on_sign_out_and_authentication_failure() {
    const MESSAGE: &str = "Connect with Gemini API key to use Antigravity and load models.";
    let harness = harness(HarnessOptions {
        auth: Some(("gemini-api-key", "Gemini API key")),
        ..HarnessOptions::default()
    })
    .await;
    harness.initialize().await;
    let signed_out = json!({
        "status": "unauthenticated",
        "type": "gemini-api-key",
        "label": "Gemini API key",
    });
    for signs_out in [true, false] {
        harness.start_workspace().await;
        if signs_out {
            harness.provider.on_signed_out().await;
        } else {
            harness.provider.on_auth_required().await;
        }
        assert_matches(
            &harness.snapshot(),
            &json!({
                "installed": true,
                "status": "warning",
                "auth": signed_out,
                "message": MESSAGE,
                "models": [],
                "slashCommands": [],
                "skills": [],
                "workspaceSnapshots": [],
                "supportsTextGeneration": false,
            }),
        );
        harness
            .provider
            .on_available_commands(&commands(), Some("/workspace"));
        harness.provider.on_config_options_updated(&[model_config(
            "gemini-3.7-flash-high",
            Value::Array(model_options()),
        )]);
        assert_eq!(
            harness.snapshot_for("/workspace")["slashCommands"],
            json!([])
        );
        assert_eq!(harness.snapshot()["models"], json!([]));
    }
    let refreshed = harness.refresh().await;
    assert_eq!(refreshed["auth"], signed_out);
    assert_eq!(refreshed["message"], MESSAGE);
    assert_eq!(refreshed["supportsTextGeneration"], false);
}

// AntigravityProvider.test.ts:561
#[tokio::test]
async fn replaces_live_model_choices_and_accepts_an_empty_catalog() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_workspace().await;
    let before = harness.snapshot();
    let config = [model_config(
        "gemini-3.8-flash-high",
        json!(model_options()[..3]),
    )];
    let mut changes = harness.provider.snapshot.stream_changes();
    harness.provider.on_config_options_updated(&config);
    let next = next_matching(&mut changes, |snapshot| {
        snapshot["models"].as_array().unwrap().len() == 3
    })
    .await;
    assert_matches(
        &next["models"],
        &Value::Array(models_of(&json!({ "configOptions": config }))),
    );
    assert_eq!(next["auth"], before["auth"]);
    assert_eq!(next["workspaceSnapshots"], before["workspaceSnapshots"]);
    assert_eq!(next["slashCommands"], expected_commands());
    harness.provider.on_config_options_updated(&[]);
    assert_eq!(harness.snapshot()["models"], json!([]));
}

// AntigravityProvider.test.ts:626
#[tokio::test]
async fn replaces_one_accounts_catalog_instead_of_combining_accounts() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_session("1.5.12", None).await;
    harness.provider.on_signed_out().await;
    let setup = json!({
        "sessionId": "new-account-session",
        "configOptions": [model_config("gemini-pro-agent", json!([model_options()[9]]))],
    });
    harness
        .provider
        .on_session_started(&initialize_result("1.5.12"), &setup, None)
        .await;
    let snapshot = harness.snapshot();
    assert_eq!(
        slugs(snapshot["models"].as_array().unwrap()),
        ["gemini-pro-agent"]
    );
}

// AntigravityProvider.test.ts:647
#[tokio::test]
async fn retains_known_account_metadata_when_a_local_health_check_fails() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_workspace().await;
    harness.probe_with(Err(AntigravityProbeError::Acp));
    let snapshot = harness.refresh().await;
    assert_eq!(snapshot["installed"], true);
    assert_eq!(snapshot["status"], "error");
    assert_eq!(snapshot["auth"]["status"], "authenticated");
    assert_matches(
        &snapshot["models"],
        &Value::Array(models_of(&session_setup_result())),
    );
    assert_eq!(snapshot["slashCommands"], expected_commands());
    assert_eq!(snapshot["workspaceSnapshots"][0]["cwd"], "/workspace");
}

// AntigravityProvider.test.ts:669
#[tokio::test]
async fn distinguishes_missing_executables_from_a_failed_installed_executable() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    let setup = |detail: &str| {
        AntigravityProbeError::Setup(ProviderSetupError {
            instance_id: "antigravity-test".to_owned(),
            operation: "resolve".to_owned(),
            detail: detail.to_owned(),
        })
    };
    let spawn = |command_missing| AntigravityProbeError::Spawn { command_missing };
    for (error, installed) in [
        (spawn(true), false),
        (spawn(false), true),
        (setup("Antigravity is not installed."), false),
        (
            setup(
                "The managed Antigravity runtime changed on disk. Reinstall it in Antigravity setup.",
            ),
            false,
        ),
    ] {
        harness.start_workspace().await;
        harness.probe_with(Err(error));
        let snapshot = harness.refresh().await;
        assert_eq!(snapshot["installed"], installed);
        assert_eq!(snapshot["status"], "error");
        assert_eq!(snapshot["auth"]["status"], "authenticated");
        let count = |key: &str| snapshot[key].as_array().unwrap().len();
        assert_eq!(count("models"), if installed { 11 } else { 0 });
        assert_eq!(count("slashCommands"), if installed { 2 } else { 0 });
        assert_eq!(count("workspaceSnapshots"), usize::from(installed));
        assert_eq!(snapshot["supportsTextGeneration"], installed);
    }
}

// AntigravityProvider.test.ts:718
#[tokio::test]
async fn does_not_let_an_old_health_result_restore_a_signed_out_account() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_session("1.5.12", None).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *harness.probe.lock().unwrap() = Some({
        let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
        Arc::new(move || {
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            async move {
                entered.notify_one();
                release.notified().await;
                Ok(initialize_result("1.5.12"))
            }
            .boxed()
        })
    });
    let (snapshot, ()) = tokio::join!(harness.refresh(), async {
        entered.notified().await;
        harness.provider.on_signed_out().await;
        release.notify_one();
    });
    assert_eq!(snapshot["auth"]["status"], "unauthenticated");
    assert_eq!(snapshot["models"], json!([]));
    assert_eq!(snapshot["supportsTextGeneration"], false);
}

// AntigravityProvider.test.ts:756
#[tokio::test]
async fn keeps_discovered_workspace_skills_through_session_and_command_updates() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    let deploy = json!({
        "name": "deploy",
        "description": "Ship it",
        "path": "/workspace/.agent/skills/deploy",
        "enabled": true,
    });
    let review = json!({
        "name": "review",
        "path": "/workspace/.agent/skills/review",
        "enabled": true,
    });
    let skills = [deploy.clone()];
    let discovered = json!(
        harness
            .provider
            .snapshot_for_cwd("/workspace", Some(&skills))
    );
    assert_eq!(discovered["skills"], json!(skills));
    let published = || {
        harness.snapshot()["workspaceSnapshots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["cwd"] == "/workspace")
            .map(|entry| entry["skills"].clone())
    };
    harness.start_workspace().await;
    assert_eq!(published(), Some(json!(skills)));
    assert_eq!(harness.snapshot_for("/workspace")["skills"], json!(skills));

    let rescanned = [deploy, review];
    harness
        .provider
        .snapshot_for_cwd("/workspace", Some(&rescanned));
    harness.start_session("1.5.12", Some("/workspace")).await;
    assert_eq!(published(), Some(json!(rescanned)));
}

// AntigravityProvider.test.ts:792
#[tokio::test]
async fn bounds_workspace_metadata_without_starting_sessions_for_workspace_lookup() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_session("1.5.12", None).await;
    for index in 0..35 {
        harness
            .provider
            .on_available_commands(&commands(), Some(&format!("/workspace-{index}")));
    }
    let snapshot = harness.snapshot_for("/workspace-34");
    let workspaces = snapshot["workspaceSnapshots"].as_array().unwrap();
    assert_eq!(workspaces.len(), 32);
    assert_eq!(workspaces[0]["cwd"], "/workspace-3");
    assert_eq!(snapshot["slashCommands"], expected_commands());
    assert_eq!(harness.probe_calls.load(Ordering::SeqCst), 1);
}

// AntigravityProvider.test.ts:808
#[tokio::test]
async fn publishes_limits_retains_a_successful_read_on_failure_and_clears_them_on_sign_out() {
    let weekly = json!([{
        "id": "3p-weekly",
        "kind": "weekly",
        "label": "Claude & GPT (shared) · Weekly",
        "usedPercent": 75.0,
    }]);
    let (usage_ref, probe_usage) = settable_usage(usage(0, weekly.clone(), None));
    let harness = harness(HarnessOptions {
        probe_usage: Some(probe_usage),
        ..HarnessOptions::default()
    })
    .await;
    let mut published = harness.provider.snapshot.stream_changes();
    harness.initialize().await;
    let limits = json!({ "checkedAt": "2026-10-09T12:00:00.000Z", "windows": weekly });
    let first = next_matching(&mut published, has_usage).await;
    assert_matches(&first["usageLimits"], &limits);
    // The second health check is the one the failed background read triggers.
    let checks = watch::Sender::new(0);
    *harness.probe.lock().unwrap() = Some({
        let checks = checks.clone();
        Arc::new(move || {
            checks.send_modify(|count| *count += 1);
            async { Ok(initialize_result("1.5.12")) }.boxed()
        })
    });
    *usage_ref.lock().unwrap() = settled(usage(1, json!([]), Some("probeFailed")));
    harness.provider.snapshot.refresh().await;
    checks
        .subscribe()
        .wait_for(|count| *count == 2)
        .await
        .unwrap();
    assert_matches(&harness.snapshot()["usageLimits"], &limits);
    harness.provider.on_signed_out().await;
    assert!(!has_usage(&harness.snapshot()));
    *usage_ref.lock().unwrap() = settled(usage(2, json!([]), Some("unsupported")));
    let mut published = harness.provider.snapshot.stream_changes();
    harness.provider.snapshot.refresh().await;
    let unsupported = next_matching(&mut published, |snapshot| {
        snapshot["usageLimits"]["unavailable"]["reason"] == "unsupported"
    })
    .await;
    assert_eq!(unsupported["usageLimits"]["windows"], json!([]));
}

// AntigravityProvider.test.ts:863
#[tokio::test]
async fn a_quota_read_finishing_after_sign_out_cannot_restore_account_limits() {
    let (usage_ref, probe_usage) = settable_usage(usage(0, json!([]), None));
    let harness = harness(HarnessOptions {
        probe_usage: Some(probe_usage),
        ..HarnessOptions::default()
    })
    .await;
    let mut published = harness.provider.snapshot.stream_changes();
    harness.initialize().await;
    // The first read has ended once its limits are published.
    next_matching(&mut published, has_usage).await;
    harness.probe_with(Ok(initialize_result("1.5.12")));
    let started = Arc::new(tokio::sync::Notify::new());
    let result = Arc::new(tokio::sync::Notify::new());
    *usage_ref.lock().unwrap() = {
        let (started, result) = (Arc::clone(&started), Arc::clone(&result));
        Arc::new(move || {
            let (started, result) = (Arc::clone(&started), Arc::clone(&result));
            async move {
                started.notify_one();
                result.notified().await;
                usage(
                    1,
                    json!([{
                        "id": "gemini-5h",
                        "kind": "session",
                        "label": "Gemini · 5-hour",
                        "usedPercent": 10.0,
                    }]),
                    None,
                )
            }
            .boxed()
        })
    };
    tokio::join!(harness.refresh(), async {
        started.notified().await;
        harness.provider.on_signed_out().await;
        result.notify_one();
    });
    assert!(!has_usage(&harness.snapshot()));
}

// AntigravityProvider.test.ts:918
#[tokio::test]
async fn a_quota_read_for_the_previous_account_is_dropped_after_a_new_sign_in() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (usage_ref, probe_usage) = settable_usage(usage(0, json!([]), None));
    *usage_ref.lock().unwrap() = {
        let started = Arc::clone(&started);
        Arc::new(move || {
            started.notify_one();
            pending().boxed()
        })
    };
    let harness = harness(HarnessOptions {
        probe_usage: Some(probe_usage),
        ..HarnessOptions::default()
    })
    .await;
    let mut published = harness.provider.snapshot.stream_changes();
    harness.initialize().await;
    started.notified().await;
    let weekly = json!([{
        "id": "3p-weekly",
        "kind": "weekly",
        "label": "Weekly",
        "usedPercent": 40.0,
    }]);
    *usage_ref.lock().unwrap() = settled(usage(1, weekly.clone(), None));
    // TypeScript's `onSignedIn` runs the harness probe again, which has settled by then.
    harness.provider.on_signed_in().await;
    harness.start_session("1.5.12", None).await;
    let new_limits = next_matching(&mut published, has_usage).await;
    assert_matches(
        &new_limits["usageLimits"],
        &json!({ "checkedAt": "2026-10-09T12:01:00.000Z", "windows": weekly }),
    );
    // Switching again must not republish the previous account's limits, even if the read fails.
    *usage_ref.lock().unwrap() = settled(usage(2, json!([]), Some("probeFailed")));
    let mut republished = harness.provider.snapshot.stream_changes();
    harness.provider.on_signed_in().await;
    assert!(!has_usage(&harness.snapshot()));
    harness.start_session("1.5.12", None).await;
    let failed = next_matching(&mut republished, |snapshot| {
        snapshot["usageLimits"]["unavailable"]["reason"] == "probeFailed"
    })
    .await;
    assert_matches(
        &failed["usageLimits"],
        &json!({
            "checkedAt": "2026-10-09T12:02:00.000Z",
            "windows": [],
            "unavailable": { "reason": "probeFailed" },
        }),
    );
}

// AntigravityProvider.test.ts:955. The five-minute timer and the recheck 30 seconds later belong
// to `makeManagedServerProvider` and are tested there; this runs the checks they make, a
// periodic one deferring its failure and the recheck not.
#[tokio::test]
async fn rechecks_a_ready_provider_after_one_failed_periodic_check_before_publishing_it() {
    let harness = harness(HarnessOptions::default()).await;
    harness.initialize().await;
    harness.start_session("1.5.12", Some("/workspace")).await;
    assert_eq!(harness.snapshot()["status"], "ready");
    let shared = &harness.provider.shared;
    let mut changes = shared.metadata.subscribe();
    changes.mark_unchanged();
    harness.probe_with(Err(AntigravityProbeError::Acp));
    let checked = json!(shared.check_provider(true).await);
    assert_eq!(checked["status"], "error");
    assert_eq!(harness.snapshot()["status"], "ready");
    assert!(!changes.has_changed().unwrap());

    harness.probe_with(Ok(initialize_result("1.5.12")));
    shared.check_provider(false).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let fail = Arc::new(tokio::sync::Notify::new());
    *harness.probe.lock().unwrap() = Some({
        let (entered, fail) = (Arc::clone(&entered), Arc::clone(&fail));
        Arc::new(move || {
            let (entered, fail) = (Arc::clone(&entered), Arc::clone(&fail));
            async move {
                entered.notify_one();
                fail.notified().await;
                Err(AntigravityProbeError::Acp)
            }
            .boxed()
        })
    });
    let (checked, ()) = tokio::join!(shared.check_provider(true), async {
        entered.notified().await;
        harness.provider.on_signed_out().await;
        fail.notify_one();
    });
    assert_eq!(json!(checked)["auth"]["status"], "unauthenticated");
    harness.probe_with(Err(AntigravityProbeError::Acp));
    harness.refresh().await;
    assert_eq!(harness.snapshot()["auth"]["status"], "unauthenticated");
}

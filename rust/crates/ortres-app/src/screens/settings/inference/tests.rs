use std::collections::BTreeSet;
use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Task, TestAppContext};
use serde_json::{Map, Value, json};

use core::prelude::v1::test;

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::Live;
use gpui_kit::{SharedString, px, size};
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn server(id: &str) -> InferenceServer {
    InferenceServer {
        id: id.to_owned(),
        display_name: Some(format!("Server {id}")),
        base_url: format!("http://localhost:11434/{id}"),
        enabled: true,
        max_concurrency: None,
        fallback_server_id: None,
        thinking_levels: Vec::new(),
    }
}

#[test]
fn recorded_fixture_is_safe_and_ready() {
    let raw = include_str!("fixture.json");
    assert!(!raw.contains("/Users/"));
    assert!(!raw.contains("C:\\"));
    assert!(!raw.contains("sk-"));
    assert!(!raw.contains("apiKey"));
    let model = InferenceModel::recorded();
    assert_eq!(model.page_state(), ScreenState::Ready);
    assert_eq!(model.environment_label, "This machine");
    assert_eq!(model.servers.len(), 1);
    assert_eq!(model.servers[0].id, "local-engine");
    assert_eq!(model.servers[0].base_url, "http://localhost:11434/v1");
    assert_eq!(model.engines.len(), 2);
    assert_eq!(model.engines[0].kind, "ollama");
    assert!(model.engines[0].running);
    assert_eq!(model.snapshots[0].status, "ready");
    assert_eq!(
        model.hardware.as_ref().map(|hardware| hardware.cpu_cores),
        Some(8)
    );
    assert!(
        model
            .agent_choices(&DiscoveredServer {
                base_url: "http://localhost:11434/v1".into(),
                engine: Some("ollama".into()),
                status: "ready".into(),
                registered_server_id: None,
                api_protocols: Some(vec!["chat-completions".into()]),
                models: Vec::new(),
            })
            .iter()
            .any(|choice| choice.recommended)
    );
}

#[test]
fn loading_empty_failed_disconnected_and_no_permission_states() {
    let loading = InferenceModel::from_fixture(&json!({ "loading": true }));
    assert_eq!(loading.page_state(), ScreenState::Loading);
    let disconnected = InferenceModel::from_fixture(&json!({
        "environment": { "connected": false }
    }));
    assert_eq!(disconnected.page_state(), ScreenState::Disconnected);
    let lacks = InferenceModel::from_fixture(&json!({
        "environment": { "connected": true, "lacksInference": true }
    }));
    assert_eq!(lacks.page_state(), ScreenState::LacksInference);
    let empty = InferenceModel::from_fixture(&json!({
        "inferenceServers": {},
        "notice": "Failed to refresh inference servers."
    }));
    assert_eq!(empty.page_state(), ScreenState::Empty);
    assert_eq!(
        empty.notice.as_deref(),
        Some("Failed to refresh inference servers.")
    );
    let read_only = InferenceModel::from_fixture(&json!({
        "canWrite": false,
        "inferenceServers": {}
    }));
    assert!(read_only.read_only());
    let project = InferenceModel::from_fixture(&json!({ "projectScoped": true }));
    assert!(project.read_only());
}

#[test]
fn base_url_and_server_id_follow_the_web_rules() {
    assert_eq!(
        normalize_inference_server_base_url("localhost:11434"),
        Err(copy::ERROR_FULL_URL.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url(""),
        Err(copy::ERROR_ENTER_URL.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url("ftp://localhost"),
        Err(copy::ERROR_HTTP_URL.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url("http://user:pass@localhost"),
        Err(copy::ERROR_CREDENTIALS.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url("http://localhost?key=1"),
        Err(copy::ERROR_QUERY.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url("http://localhost#x"),
        Err(copy::ERROR_FRAGMENT.to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url(" http://localhost:11434/ "),
        Ok("http://localhost:11434/v1".to_owned())
    );
    assert_eq!(
        normalize_inference_server_base_url("https://example.test/api/"),
        Ok("https://example.test/api".to_owned())
    );
    assert_eq!(
        inference_server_id_from_name("My Local Server!").as_deref(),
        Some("my-local-server")
    );
    assert_eq!(
        inference_server_id_from_name("123").as_deref(),
        Some("server-123")
    );
    assert_eq!(inference_server_id_from_name("!!!"), None);
}

#[test]
fn drafts_validate_and_removal_clears_the_fallback() {
    let ids: BTreeSet<&str> = ["local-engine", "other"].into_iter().collect();
    let invalid = inference_server_from_draft(
        &InferenceServerDraft {
            name: "Local Engine".into(),
            base_url: "http://localhost:11434/v1".into(),
            max_concurrency: "0".into(),
            fallback_server_id: "local-engine".into(),
            ..InferenceServerDraft::default()
        },
        &ids,
        None,
    )
    .unwrap_err();
    assert!(invalid.base_url.is_none());
    assert!(invalid.max_concurrency.is_some());
    assert!(invalid.fallback_server_id.is_some());

    let (id, config) = inference_server_from_draft(
        &InferenceServerDraft {
            name: "New Server".into(),
            base_url: "http://localhost:11434".into(),
            max_concurrency: "4".into(),
            fallback_server_id: "local-engine".into(),
            thinking_levels: vec!["high".into(), "low".into()],
            ..InferenceServerDraft::default()
        },
        &ids,
        None,
    )
    .unwrap();
    assert_eq!(id, "new-server");
    assert_eq!(config["baseUrl"], "http://localhost:11434/v1");
    assert_eq!(config["maxConcurrency"], 4);
    assert_eq!(config["thinkingLevels"], json!(["low", "high"]));
    assert_eq!(
        ordered_thinking_levels(&["max".into(), "minimal".into()]),
        ["minimal", "max"]
    );

    let servers = vec![
        InferenceServer {
            fallback_server_id: Some("local-engine".into()),
            ..server("other")
        },
        server("local-engine"),
    ];
    let patch = inference_server_removal_patch(&servers, "local-engine");
    assert!(patch["local-engine"].is_null());
    assert!(patch["other"].get("fallbackServerId").is_none());
}

#[test]
fn one_mutation_path_updates_servers_and_respects_read_only() {
    let mut model = InferenceModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        let mut map = Map::new();
        for (key, value) in changes {
            map.insert((*key).to_owned(), value.clone());
        }
        sink.lock().unwrap().push(Value::Object(map));
    });
    model.set_server_enabled("local-engine", false, &on_mutation);
    assert!(!model.servers[0].enabled);
    model.remove_server("local-engine", &on_mutation);
    assert!(model.servers.is_empty());
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert_eq!(
        sent.lock().unwrap()[1],
        json!({ "inferenceServers": { "local-engine": null } })
    );

    let mut read_only = InferenceModel::from_fixture(&json!({ "canWrite": false }));
    read_only.set_server_enabled("local-engine", false, &on_mutation);
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[test]
fn long_lists_only_build_the_visible_rows() {
    assert_eq!(visible_range(0.0, 200.0, 50.0, 100), 0..4);
    assert_eq!(visible_range(100.0, 100.0, 50.0, 100), 2..4);
    assert_eq!(visible_range(0.0, 100.0, 50.0, 0), 0..0);
    assert_eq!(visible_range(5000.0, 100.0, 50.0, 10), 10..10);
    assert_eq!(visible_range(0.0, 0.0, 50.0, 10), 0..0);
}

#[test]
fn local_model_agent_choices_recommend_installed_agent() {
    let server = DiscoveredServer {
        base_url: "http://localhost:11434/v1".into(),
        engine: Some("ollama".into()),
        status: "ready".into(),
        registered_server_id: None,
        api_protocols: Some(vec!["chat-completions".into(), "responses".into()]),
        models: Vec::new(),
    };
    let choices = local_model_agent_choices(
        &server,
        &[
            ProviderInfo {
                driver: "pi".into(),
                installed: false,
                enabled: true,
            },
            ProviderInfo {
                driver: "opencode".into(),
                installed: true,
                enabled: true,
            },
        ],
        "This machine",
    );
    let pi = &choices[0];
    assert!(pi.unavailable_reason.is_some());
    let opencode = &choices[2];
    assert!(opencode.recommended);
    assert!(choices[3].experimental);
    let missing_api = local_model_agent_choices(
        &DiscoveredServer {
            api_protocols: Some(vec![]),
            ..server
        },
        &[],
        "This machine",
    );
    assert!(
        missing_api
            .iter()
            .all(|choice| choice.unavailable_reason.is_some())
    );
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/InferenceSettings.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/LocalEnginesSection.tsx",
        "apps/web/src/components/settings/InferenceServerDialog.tsx",
        "apps/web/src/components/settings/FindInferenceServerDialog.tsx",
        "apps/web/src/components/settings/UseLocalModelDialog.tsx",
        "apps/web/src/components/settings/InferenceSettings.logic.ts",
        "apps/web/src/components/settings/localModelSetup.logic.ts",
        "apps/web/src/components/settings/ProviderSettingsPanel.logic.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let sources = sources
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<String>();
    for text in [
        copy::EMPTY_STATE,
        copy::NO_MODEL_SERVERS,
        copy::NO_ENVIRONMENT,
        copy::NO_ENVIRONMENT_DESCRIPTION,
        copy::WITHOUT_INFERENCE,
        copy::PROJECT_SCOPED,
        copy::FIND_LOCAL_MODELS,
        copy::FIND_SERVERS,
        copy::ADD_SERVER,
        copy::REFRESH,
        copy::CHECKING,
        copy::CHECK_AGAIN,
        copy::FIND_SERVER,
        copy::CHANGE_ADDRESS,
        copy::ADD_HERE,
        copy::DISABLED,
        copy::NOT_CHECKED,
        copy::NO_MODELS_REPORTED,
        copy::READS_IMAGES,
        copy::TEXT_ONLY,
        copy::CHECK_IMAGES,
        copy::CHECK_IMAGES_AGAIN,
        copy::CHECKING_IMAGES,
        copy::LOCAL_MODEL_ENGINES,
        copy::SCANNING,
        copy::SCANNING_ENGINES,
        copy::NO_ENGINE_DATA,
        copy::ENGINE_SCAN_HINT,
        copy::RUNNING,
        copy::INSTALLED,
        copy::NOT_INSTALLED,
        copy::GATEWAY_LINKED,
        copy::RESTART_ENGINE,
        copy::STOP_ENGINE,
        copy::START_ENGINE,
        copy::RESTART,
        copy::STOP,
        copy::START,
        copy::OPTIONS,
        copy::UPDATE,
        copy::LOGS,
        copy::REFRESH_LOGS,
        copy::CLOSE,
        copy::ENGINE_LOGS_DESCRIPTION,
        copy::NO_LOG_LINES,
        copy::ENGINE_OPTIONS_DESCRIPTION,
        copy::HOST,
        copy::PORT,
        copy::DEFAULT_MODEL,
        copy::CONTEXT_LENGTH,
        copy::GPU_LAYERS,
        copy::KV_CACHE,
        copy::AUTO,
        copy::PARALLEL_SLOTS,
        copy::EXTRA_CLI_ARGUMENTS,
        copy::FLASH_ATTENTION,
        copy::FLASH_ATTENTION_DESCRIPTION,
        copy::AUTO_REGISTER,
        copy::AUTO_REGISTER_DESCRIPTION,
        copy::CANCEL,
        copy::SAVE,
        copy::SAVE_RESTART,
        copy::SAVE_START,
        copy::MODELS,
        copy::PULL,
        copy::PULLING,
        copy::LOADED,
        copy::USE_LOCAL_MODEL,
        copy::SEARCH_AGAIN,
        copy::OR_ENTER_ADDRESS,
        copy::CHECK,
        copy::AGENT,
        copy::RECOMMENDED,
        copy::EXPERIMENTAL,
        copy::USE_THIS_MODEL,
        copy::TRY_AGAIN,
        copy::DONE,
        copy::REQUEST_FAILED,
        copy::DEFAULT_MODEL_NOT_SAVED,
        copy::NOTHING_SAVED,
        copy::SAVING,
        copy::ADD_INFERENCE_SERVER,
        copy::BASE_URL,
        copy::NAME_OPTIONAL,
        copy::NAME_DEFAULT,
        copy::API_KEY_OPTIONAL,
        copy::API_KEY,
        copy::MAX_CONCURRENCY,
        copy::SERVER_DEFAULT,
        copy::THINKING_LEVELS,
        copy::FALLBACK_SERVER,
        copy::NONE,
        copy::SAVE_CHANGES,
        copy::EDIT_NAME,
        copy::ERROR_ENTER_URL,
        copy::ERROR_FULL_URL,
        copy::ERROR_HTTP_URL,
        copy::ERROR_CREDENTIALS,
        copy::ERROR_QUERY,
        copy::ERROR_FRAGMENT,
        copy::ERROR_NAME_DIGIT,
        copy::ERROR_NAME_EXISTS,
        copy::ERROR_CONCURRENCY,
        copy::ERROR_FALLBACK,
        copy::SAME_MODEL,
        copy::NO_MODELS_FOUND,
        copy::INFERENCE_SERVERS,
        copy::EDIT,
        copy::REMOVE,
        copy::REMOVE_TITLE,
        copy::REMOVE_SERVER,
        copy::REMOVE_DESCRIPTION,
        copy::URL_PLACEHOLDER,
    ] {
        assert!(
            sources.contains(&text.split_whitespace().collect::<String>()),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn running_engines_come_first_and_installed_ones_next() {
    let engines = InferenceModel::recorded().engines;
    let mut reversed = engines.clone();
    reversed.reverse();
    let names: Vec<&str> = view::sorted_engines(&reversed)
        .iter()
        .map(|engine| engine.kind.as_str())
        .collect();
    assert_eq!(names.first(), Some(&engines[0].kind.as_str()));
}

#[gpui_kit::test]
fn renders_the_recorded_screen_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening = cx.update(|cx| {
            open_screen(
                cx,
                theme,
                InferenceModel::recorded(),
                Arc::new(|_| {}),
                Arc::new(|_, _| {}),
            )
        });
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the settings window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the settings screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn a_patch_keeps_the_stored_key_and_what_the_dialog_does_not_show() {
    let stored = json!({
        "one": { "baseUrl": "http://a.test/v1", "apiKey": "held", "displayName": "One", "extra": 1 }
    });
    let patch = json!({ "one": { "baseUrl": "http://b.test/v1", "apiKey": "" }, "two": null });
    assert_eq!(
        live::merged_servers(&stored, &patch),
        json!({
            "one": { "baseUrl": "http://b.test/v1", "apiKey": "held", "extra": 1 },
            "two": null,
        })
    );
}

#[test]
fn reads_the_servers_configuration_and_engines() {
    let model = live::server_model(&json!({
        "environment": { "label": "Desk" },
        "settings": { "inferenceServers": { "one": { "baseUrl": "http://a.test/v1" } } },
        "inferenceServers": [
            { "id": "one", "status": "ready", "models": [{ "id": "m", "servedContextWindow": 4096 }] }
        ],
    }));
    assert_eq!(model.servers.len(), 1);
    assert_eq!(model.snapshots[0].models[0].context_window, Some(4096));
    let engines = live::engines_model(&json!({
        "engines": [{ "kind": "ollama", "capabilities": { "canLoadUnload": true } }],
    }));
    assert!(engines.engines[0].can_load);
    assert!(!engines.engines[0].can_delete);
}

#[test]
fn a_server_row_words_its_load_cache_and_requests() {
    let snapshot = json!({
        "load": { "running": 2, "waiting": 1 },
        "maxConcurrentRequests": 4,
        "promptCache": { "status": "none" },
    });
    assert_eq!(
        super::health::load(&snapshot).as_deref(),
        Some("2 running · 1 waiting · up to 4 at once")
    );
    assert_eq!(super::health::prompt_cache(&snapshot).len(), 2);
    let model = json!({ "servedContextWindow": 128_000, "trainedContextWindow": 200_000 });
    assert_eq!(
        super::health::model_context(&model).as_deref(),
        Some("128k context (trained 200k)")
    );
    let usage = json!({
        "generatedAt": "2026-01-01T10:00:00.000Z",
        "rows": [{ "serverId": "rtx", "promptTokensWithCacheData": 10 }],
    });
    assert_eq!(
        super::health::request_health(&usage, "rtx"),
        ["Reports cached tokens: yes"]
    );
}

#[test]
fn connecting_twice_writes_nothing_new() {
    let found = json!({ "baseUrl": "http://localhost:11434/v1" });
    let empty = json!({ "inferenceServers": {}, "providerInstances": {} });
    let first = super::setup::plan(&empty, &found, "pi", "Pi", "Desk");
    let Some(first) = first else {
        panic!("a plan for an empty setup");
    };
    assert_eq!(first.server_id, "desk");
    assert_eq!(first.instance_id, "pi-desk");
    let held = json!({
        "inferenceServers": { "desk": first.server_config },
        "providerInstances": {
            "pi-desk": { "driver": "pi", "inferenceServerId": "desk" },
        },
    });
    let again = super::setup::plan(&held, &found, "pi", "Pi", "Desk");
    let writes = again.map(|plan| (plan.server_config, plan.mutation));
    assert_eq!(writes, Some((None, None)));
}

#[test]
fn a_key_leaves_a_secret_provider_only_when_asked() {
    use super::secret::key_override;
    let read = json!({ "provider": "work", "reference": "op://v/i/f" });
    assert_eq!(
        key_override(Some("work"), " op://v/i/f ", "", false),
        Some(read)
    );
    assert_eq!(key_override(None, "", "", true), Some(json!("")));
    assert_eq!(key_override(None, "", "", false), None);
}

struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
}

type Reply<T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, RpcError>> + Send>>;

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(json!({
            "environment": { "label": "This machine" },
            "settings": { "inferenceServers": {
                "rtx": { "baseUrl": "http://example.invalid/v1", "enabled": true },
            }},
            "inferenceServers": [{
                "id": "rtx",
                "status": "ready",
                "models": [{ "id": "qwen" }],
            }],
        })))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({ "outcome": "unknown", "detail": "The server timed out." })) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn a_model_is_checked_for_images(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let (screen, cx) = cx.add_window_view(|_, cx| InferenceScreen::live(Theme::light(), cx));
    cx.simulate_resize(size(px(900.), px(2000.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click(SharedString::from("check-images-rtx-qwen"), cx);
    });
    cx.run_until_parked();
    assert!(server.calls.lock().unwrap().contains(&(
        "server.checkInferenceModelImages".to_owned(),
        json!({ "serverId": "rtx", "model": "qwen" })
    )));
    screen.read_with(cx, |screen, _| {
        assert!(screen.checking_images.is_empty());
        assert_eq!(
            screen.image_notes.values().next().map(String::as_str),
            Some("The server timed out.")
        );
    });
}

#[test]
fn an_image_check_is_offered_again_after_a_day() {
    use super::health::{image_check, image_words};
    let day = 24 * 60 * 60_000;
    let model = json!({ "capabilities": { "image": {
        "supported": false, "source": "checked", "checkedAt": "1970-01-01T00:00:00.000Z",
    }}});
    assert_eq!(image_words(&model), Some("Text only"));
    assert_eq!(image_check(&model, day), None);
    assert_eq!(image_check(&model, day + 1), Some("Check images again"));
    assert_eq!(image_check(&json!({}), 0), Some("Check images"));
}

#[test]
fn a_server_row_says_when_it_was_checked_and_that_a_check_is_overdue() {
    let held = json!({ "checkedAt": "1970-01-01T00:00:00.000Z" });
    let snapshot = ServerSnapshot {
        id: "rtx".to_owned(),
        status: "unreachable".to_owned(),
        message: None,
        checked_at: None,
        models: Vec::new(),
    };
    let minute = 60_000;
    let status = |interval, now| {
        let freshness = super::health::freshness(&held, interval, now);
        super::view::server_status(Some(&snapshot), Some(&held), None, "rtx", freshness)
    };
    assert_eq!(status(60_000.0, minute), "Checked 1m ago");
    assert_eq!(status(60_000.0, 5 * minute), "Checked 5m ago, overdue");
    assert_eq!(status(0.0, 5 * minute), "Checked 5m ago");
}

#[test]
fn the_check_interval_follows_the_background_activity_profile() {
    let interval = |settings| super::health::probe_interval(&settings);
    assert_eq!(
        interval(json!({ "providerHealthRefreshInterval": 1000 })),
        1000.0
    );
    assert_eq!(
        interval(json!({ "backgroundActivity": { "profile": "performance" } })),
        60_000.0
    );
    let custom = json!({ "backgroundActivity": {
        "profile": "custom",
        "baseProfile": "battery-saver",
        "overrides": { "providerHealthRefreshInterval": 5000 },
    }});
    assert_eq!(interval(custom), 5000.0);
}

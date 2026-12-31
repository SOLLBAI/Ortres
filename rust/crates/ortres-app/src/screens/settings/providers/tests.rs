use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::drivers::driver;
use super::models::{Group, Line, Models, with_custom_model};
use super::rules::*;
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

fn row(id: &str) -> Row {
    rows(&recorded())
        .into_iter()
        .find(|row| row.id == id)
        .unwrap()
}

#[test]
fn lists_known_harnesses_first_and_keeps_unknown_ones() {
    let rows = rows(&recorded());
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["codex", "claude_work", "cursor", "future"]);
    assert!(rows[0].is_default && rows[0].enabled());
    assert!(!rows[1].is_default);
    assert_eq!(rows[1].name(), "Claude Work");
    // A harness from a newer server is on unless it says otherwise.
    assert!(rows[3].enabled() && rows[3].definition().is_none());
}

#[test]
fn a_flag_inside_the_settings_of_an_instance_still_turns_it_off() {
    assert!(!enabled(
        &json!({ "driver": "codex", "enabled": true, "config": { "enabled": false } })
    ));
    assert!(!enabled(&json!({ "driver": "codex" })));
    assert!(enabled(&json!({ "driver": "acpRegistry" })));
}

#[test]
fn says_what_keeps_a_provider_from_working() {
    let config = recorded();
    let headline = |id: &str| status(live_provider(&config, id), row(id).enabled()).headline;
    assert_eq!(headline("codex"), "Authenticated · ChatGPT Plus");
    assert_eq!(headline("claude_work"), copy::NOT_FOUND);
    assert_eq!(headline("cursor"), copy::DISABLED);
    assert_eq!(headline("future"), copy::CHECKING_STATUS);
    let google = json!({ "driver": "antigravity", "installed": true, "status": "warning",
        "auth": { "status": "unknown" } });
    assert_eq!(status(Some(&google), true).key, StatusKey::Neutral);
}

#[test]
fn versions_read_like_the_web_app() {
    assert_eq!(version_label("0.151.0"), "v0.151.0");
    assert_eq!(version_label("nightly"), "nightly");
    assert_eq!(
        version_label("agy_acp_server_20261203_1_rc2"),
        "2026-12-03 rc2"
    );
    assert_eq!(
        version_label("agy_acp_server_latest_1"),
        "agy_acp_server_latest_1"
    );
}

#[test]
fn an_update_is_offered_unless_the_latest_version_is_broken() {
    let config = recorded();
    let mut provider = live_provider(&config, "codex").unwrap().clone();
    let offered = advice(&provider, true).unwrap();
    assert_eq!(offered.detail, "Update available: install v0.152.0.");
    assert!(offered.can_run && offered.target.is_none());
    provider["compatibilityAdvisory"] = json!({ "status": "supported",
        "latestVersionStatus": "broken" });
    assert_eq!(advice(&provider, true), None);
    provider["compatibilityAdvisory"] = json!({ "status": "broken", "message": "Fails.",
        "recommendedVersion": "0.150.0", "latestVersionStatus": "broken" });
    provider["versionAdvisory"]["canInstallVersion"] = json!(true);
    let older = advice(&provider, true).unwrap();
    assert_eq!(older.target.as_deref(), Some("0.150.0"));
    assert!(older.can_run && older.strong && older.command.is_none());
}

#[test]
fn turning_off_the_writer_of_titles_gives_that_work_back() {
    let config = recorded();
    let codex = row("codex");
    let off = with_field(&codex.instance, "enabled", Some(json!(false)));
    let request = upsert(&config, &codex, off);
    assert_eq!(
        request["patch"]["textGenerationModelSelection"]["instanceId"],
        json!("codex")
    );
    assert_eq!(
        request["providerInstanceMutation"]["instance"]["config"],
        codex.instance["config"]
    );
    let work = row("claude_work");
    let off = with_field(&work.instance, "enabled", Some(json!(false)));
    assert_eq!(upsert(&config, &work, off)["patch"], json!({}));
}

#[test]
fn an_emptied_setting_is_removed_and_a_wrong_one_refused() {
    let codex = driver("codex").unwrap();
    let home = &codex.fields[1];
    let stored = json!({ "homePath": "/x" });
    assert_eq!(with_config(&stored, home, " "), Some(None));
    assert_eq!(
        with_config(&Value::Null, home, " /y "),
        Some(Some(json!({ "homePath": "/y" })))
    );
    let window = &driver("claudeAgent").unwrap().fields[2];
    for accepted in ["", "100000", "999999", "1000000"] {
        assert!(with_config(&stored, window, accepted).is_some());
    }
    for refused in ["99999", "012345", "1000001", "many"] {
        assert!(with_config(&stored, window, refused).is_none());
    }
    let binary = &driver("antigravity").unwrap().fields[4];
    assert_eq!(
        with_config(&Value::Null, binary, ""),
        Some(Some(json!({ "binaryPath": "" })))
    );
}

#[test]
fn a_saved_secret_is_never_shown_and_stays_saved() {
    let codex = row("codex");
    let shown = variables(&codex);
    assert!(shown[0].saved_secret && shown[0].value.is_empty());
    assert_eq!(shown[1].value, "http://proxy.example:8080");
    let next = with_variable(&codex, "HTTPS_PROXY", None);
    assert_eq!(
        next["environment"],
        json!([{ "name": "OPENAI_API_KEY", "value": "", "sensitive": true, "valueRedacted": true }])
    );
    let next = with_variable(&codex, "NO_PROXY", Some(("localhost", false)));
    assert_eq!(next["environment"][2]["name"], json!("NO_PROXY"));
    // A key with a field of its own is not listed a second time.
    let mut cursor = row("cursor");
    cursor.instance = with_variable(&cursor, "CURSOR_API_KEY", Some(("test-value", true)));
    assert!(variables(&cursor).is_empty() && has_variable(&cursor, "CURSOR_API_KEY"));
}

#[test]
fn models_stand_in_groups_and_move_only_inside_them() {
    let config = recorded();
    let models = Models::read(&config, &row("codex"), &HashMap::new());
    let slugs: Vec<_> = models
        .shown
        .iter()
        .map(|model| model.slug.as_str())
        .collect();
    assert_eq!(
        slugs,
        [
            "gpt-6-luna",
            "gpt-6-codex",
            "gpt-6",
            "gpt-next",
            "gpt-6-mini"
        ]
    );
    assert_eq!(models.summary(), "5 models · 1 favorite · 1 hidden");
    assert_eq!(models.shown[2].labels, "Fast mode");
    assert_eq!(models.shown[0].labels, "No reasoning");
    assert_eq!(models.moved("gpt-6-luna", true), None);
    assert_eq!(
        models.moved("gpt-6", false).unwrap()[1..3],
        ["gpt-6", "gpt-6-codex"]
    );
    assert_eq!(
        models.lines("mini"),
        [Line::Heading(Group::Hidden), Line::Model(4)]
    );
    let held = HashMap::from([("gpt-6-mini".to_owned(), false)]);
    let models = Models::read(&config, &row("codex"), &held);
    let mini = models.shown.iter().find(|it| it.slug == "gpt-6-mini");
    assert!(mini.is_some_and(|it| it.hidden && it.group == Group::Visible));
}

#[test]
fn custom_models_are_checked_and_stored_beside_the_others() {
    let codex = row("codex");
    let models = Models::read(&recorded(), &codex, &HashMap::new());
    assert_eq!(models.add_error(" ").as_deref(), Some(copy::ENTER_SLUG));
    assert_eq!(
        models.add_error("gpt-6").as_deref(),
        Some(copy::MODEL_BUILT_IN)
    );
    assert_eq!(
        models.add_error("gpt-next").as_deref(),
        Some(copy::MODEL_SAVED)
    );
    assert!(models.add_error(&"x".repeat(257)).is_some());
    assert_eq!(models.add_error("other"), None);
    let next = with_custom_model(&codex, "other", true);
    assert_eq!(next["config"]["customModels"], json!(["gpt-next", "other"]));
    let next = with_custom_model(&codex, "gpt-next", false);
    assert_eq!(next["config"]["customModels"], json!([]));
    assert_eq!(next["config"]["homePath"], json!("~/.codex"));
}

#[test]
fn new_instances_get_a_free_name() {
    let config = recorded();
    let claude = driver("claudeAgent").unwrap();
    assert_eq!(
        add::suggested_id(claude, "Second Job", &config),
        "claudeAgent_second_job"
    );
    assert_ne!(add::suggested_id(claude, "Claude", &config), "claudeAgent");
    let taken = |id: &str| id == "claude_work";
    assert_eq!(instance_id_error("claude_work_2", taken), None);
    for wrong in ["", "2nd", "a b", "claude_work"] {
        assert!(instance_id_error(wrong, taken).is_some(), "{wrong}");
    }
}

#[test]
fn a_usage_source_keeps_its_id_and_never_replaces_another() {
    let config = recorded();
    assert_eq!(
        usage_source_id(&config, false, "https://hub.example"),
        "cliproxy-hub.example"
    );
    assert_eq!(
        usage_source_id(&config, false, "https://hub.example/v2"),
        "cliproxy-hub.example-2"
    );
    assert_eq!(
        usage_source_id(&config, true, "https://hub.example:8318/q"),
        "http-hub.example-8318"
    );
    assert!(can_add_source(true, "https://hub.example", ""));
    assert!(!can_add_source(true, "https://me:pass@hub.example", ""));
    assert!(!can_add_source(true, "hub.example", ""));
    assert!(!can_add_source(false, "https://hub.example", " "));
}

#[test]
fn the_health_interval_keeps_the_rest_of_the_profile() {
    let config = recorded();
    let settings = &config["settings"];
    assert_eq!(health_interval(settings), (600, 300));
    let patch = health_interval_patch(settings, Some(0));
    let activity = &patch["backgroundActivity"];
    assert_eq!(activity["baseProfile"], json!("balanced"));
    assert_eq!(
        activity["overrides"]["providerHealthRefreshInterval"],
        json!(0)
    );
    assert!(activity["overrides"]["automaticGitFetchInterval"].is_u64());
    let reset = health_interval_patch(settings, None);
    assert!(
        reset["backgroundActivity"]["overrides"]
            .get("providerHealthRefreshInterval")
            .is_none()
    );
}

#[test]
fn compaction_is_sent_the_way_the_server_reads_it() {
    let modern = json!({ "idleCompaction": "off" });
    assert_eq!(idle_compaction(&modern), "off");
    assert_eq!(
        idle_compaction_patch(&modern, "onReturn"),
        json!({ "idleCompaction": "onReturn" })
    );
    let old = json!({ "compactIdleThreads": true });
    assert_eq!(idle_compaction(&old), "beforeCacheExpires");
    assert!(!stores_never(&old));
    assert_eq!(
        idle_compaction_patch(&old, "onReturn"),
        json!({ "compactIdleThreads": false })
    );
}

#[test]
fn a_policy_pins_fields_and_harnesses() {
    let config = json!({ "managedPolicy": { "organization": "Example", "limits": { "providers": {
        "allowedDrivers": ["codex"],
        "lockedInstanceFields": { "codex": ["config.binaryPath"] },
    } } } });
    assert!(driver_allowed(&config, "codex") && !driver_allowed(&config, "grok"));
    assert!(locked(&config, "codex", "config.binaryPath"));
    assert!(!locked(&config, "codex", "environment"));
    assert_eq!(managed_by(&config), "Managed by Example.");
    assert!(driver_allowed(&recorded(), "grok"));
}

#[test]
fn a_sign_in_says_what_to_do_next() {
    let config = recorded();
    let codex = live_provider(&config, "codex").unwrap();
    let view = |state: Value| auth::auth_view(codex, Some(&state), false, "Studio");
    assert_eq!(
        view(json!({ "phase": "idle" })).description,
        copy::SIGNED_IN
    );
    let waiting = view(json!({ "phase": "waiting", "interaction": { "type": "browser" } }));
    assert!(waiting.active);
    assert_eq!(waiting.description, copy::FINISH_IN_BROWSER);
    let failed = view(json!({ "phase": "failed", "message": "Expired." }));
    assert_eq!(failed.failure.as_deref(), Some("Expired."));
    let agent = json!({ "driver": "acpRegistry", "installed": true,
        "auth": { "status": "unauthenticated" } });
    assert!(auth::auth_view(&agent, None, false, "Studio").discovering);
    let empty = json!({ "phase": "idle", "methods": [] });
    assert!(auth::auth_view(&agent, Some(&empty), false, "Studio").needs_docs);
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({})) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn server(cx: &mut TestAppContext, runtime: &tokio::runtime::Runtime) -> Arc<Recorded> {
    let server = Arc::new(Recorded {
        config: Arc::new(recorded()),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    server
}

#[gpui_kit::test]
fn two_quick_changes_build_on_each_other(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = server(cx, &runtime);
    let screen = cx.update(|cx| cx.new(|cx| ProvidersScreen::live(Theme::light(), cx)));
    screen.update(cx, |screen, cx| {
        for (key, value) in [("displayName", "Main"), ("inference", "local")] {
            screen.edit(
                "codex",
                |row| with_field(&row.instance, key, Some(json!(value))),
                cx,
            );
        }
    });
    cx.run_until_parked();
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "server.updateSettings");
    let sent = &calls[1].1["providerInstanceMutation"]["instance"];
    assert_eq!(sent["displayName"], json!("Main"));
    assert_eq!(sent["inference"], json!("local"));
}

#[gpui_kit::test]
fn the_page_draws_with_every_dialog_open(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = server(cx, &runtime);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| ProvidersScreen::live(Theme::light(), cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| screen.open_add(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        screen.next_step(cx);
        assert_eq!(screen.new_id(cx), "pi");
        screen.next_step(cx);
    });
    window.run_until_parked();
    screen.update(window, |screen, cx| screen.next_step(cx));
    window.run_until_parked();
    let created = server
        .calls
        .lock()
        .unwrap()
        .iter()
        .find_map(|(_, payload)| payload.get("providerInstanceMutation").cloned());
    assert_eq!(
        created,
        Some(json!({ "operation": "create", "instanceId": "pi",
            "instance": { "driver": "pi", "enabled": true, "displayName": "Pi" } }))
    );
    screen.update(window, |screen, cx| {
        assert!(screen.add.is_none());
        screen.add_source = Some(AddSource { http: false });
        cx.notify();
    });
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        screen.close_dialogs(cx);
        screen.question = Some(Question::Delete("claude_work".to_owned()));
        screen.answer(cx);
    });
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.last().unwrap().1, remove("claude_work"));
}

#[test]
fn a_detected_program_is_checked_against_the_saved_path() {
    use super::detected::{Executable, enabled_instance, executable_state};
    let found = ["C:\\tools\\codex.exe"];
    assert_eq!(executable_state(None, &found), Executable::Ok);
    assert_eq!(executable_state(Some("codex"), &found), Executable::Ok);
    assert_eq!(
        executable_state(Some("c:/tools/codex.exe"), &found),
        Executable::Ok
    );
    assert_eq!(
        executable_state(Some("/old/codex"), &found),
        Executable::Moved
    );
    assert_eq!(
        executable_state(Some("/old/codex"), &[]),
        Executable::Missing
    );
    let saved = json!({ "enabled": false, "config": { "binaryPath": "/mine" } });
    assert_eq!(
        enabled_instance(Some(&saved), "codex", Some("/found")),
        json!({ "driver": "codex", "enabled": true, "config": { "binaryPath": "/mine" } })
    );
    assert_eq!(
        enabled_instance(None, "codex", Some("/found")),
        json!({ "driver": "codex", "enabled": true, "config": { "binaryPath": "/found" } })
    );
}

#[test]
fn a_text_generator_gets_its_name_address_and_id_like_the_web() {
    use super::generators::{accepts_base_url, display_name, next_id};
    assert!(accepts_base_url("http://localhost:11434/v1"));
    for url in [
        "ftp://host",
        "https://",
        "https://me@host/v1",
        "https://host/v1?key=1",
    ] {
        assert!(!accepts_base_url(url), "{url}");
    }
    let known = json!({ "kind": "anthropic", "baseUrl": "https://api.anthropic.com/v1" });
    assert_eq!(display_name(&known), "Anthropic");
    let own = json!({ "kind": "openaiCompatible", "baseUrl": "http://localhost:11434/v1" });
    assert_eq!(display_name(&own), "localhost:11434");
    let config = json!({ "settings": { "textGenerators": { "openai": {} } } });
    assert_eq!(next_id(&config, "openai"), "openai-2");
}

#[test]
fn a_setup_waits_for_its_own_installation_and_sign_in_page() {
    use super::setup::{runtime_line, settled_install, settled_page};
    let started = json!({ "phase": "downloading", "operationId": "b", "installedVersion": null });
    let before = json!({ "phase": "succeeded", "operationId": "a", "installedVersion": "1" });
    assert_eq!(settled_install(&started, Some(&before)), None);
    let done = json!({ "phase": "succeeded", "operationId": "b", "installedVersion": "2" });
    assert_eq!(settled_install(&started, Some(&done)), Some(true));
    let failed = json!({ "phase": "failed", "operationId": "b", "installedVersion": null });
    assert_eq!(settled_install(&started, Some(&failed)), Some(false));
    let waiting = json!({
        "flowId": "f", "phase": "waiting",
        "interaction": { "type": "browser", "url": "https://example.com/in" },
    });
    assert_eq!(settled_page(Some(&waiting), Some("g")), None);
    assert_eq!(
        settled_page(Some(&waiting), Some("f")),
        Some(Some("https://example.com/in".to_owned()))
    );
    let half =
        json!({ "phase": "downloading", "downloadedBytes": 1_500_000, "totalBytes": 3_000_000 });
    assert_eq!(
        runtime_line(Some(&half), true, false, false, true),
        "Downloading 1.5 of 3.0 MB."
    );
}

#[test]
fn a_project_keeps_only_what_differs_from_the_machine() {
    use super::project::{override_entry, override_of};
    let settings = json!({ "projectSettingsOverrides": { "p": {
        "providerInstances": { "codex": { "enabled": false } },
    } } });
    assert_eq!(override_of(&settings, "p", "codex"), Some(false));
    assert_eq!(override_of(&settings, "p", "cursor"), None);
    assert_eq!(override_entry(&settings, "p", "codex", None), json!(null));
    assert_eq!(
        override_entry(&settings, "p", "cursor", Some(true)),
        json!({ "providerInstances": {
            "codex": { "enabled": false }, "cursor": { "enabled": true },
        } })
    );
}

#[test]
fn a_generator_shows_the_mark_of_its_service() {
    use super::generators::{brand, matches_model};
    let of = |url| brand("openaiCompatible", url);
    assert_eq!(of("https://openrouter.ai/api/v1"), "openrouter");
    assert_eq!(of("https://api.llmgateway.io/v1"), "llmgateway");
    assert_eq!(of("https://api.openai.com/v1"), "openai");
    assert_eq!(of("http://localhost:11434/v1"), "ollama");
    assert_eq!(of("https://notopenrouter.ai/v1"), "openaiCompatible");
    assert_eq!(brand("anthropic", ""), "anthropic");
    assert!(matches_model("meta/llama-3", "Llama 3", "llama"));
    assert!(!matches_model("meta/llama-3", "Llama 3", "qwen"));
}

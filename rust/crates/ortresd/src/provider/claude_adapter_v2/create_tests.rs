//! The adapter as `createClaudeAdapterV2` makes it, and what ortresd gives it in place of the
//! Agent SDK.

use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use ortres_provider::claude_model_catalog::ClaudeModelCatalog;
use ortres_provider::claude_query_runner_layer::ClaudeHistoryWorkerHost;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::create::*;
use super::test_harness::*;
use super::{DRIVER, lock};
use crate::claude_model_options::bundled_claude_model_catalog;
use crate::provider::claude_code_model_routes::ResolveSettingsOptions;
use crate::provider::claude_usage_limits::make_claude_scoped_limit_names;
use crate::provider::drivers::claude_driver::{
    ClaudeAdapterV2Options, ClaudeDriverSettings, always_routed,
};

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `captureSdkExecutablePaths`: the first turn of a created adapter.
async fn first_turn(
    config: ClaudeDriverSettings,
    environment: Vec<Value>,
    change: impl FnOnce(&mut ClaudeAdapterV2DriverEnv),
) -> Harness {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let attachments = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let options = Options::default();
    let hooks = ClaudeAdapterV2Options {
        scoped_limit_names: Arc::new(Mutex::new(make_claude_scoped_limit_names())),
        on_usage_limits: Arc::new(|_| async {}.boxed()),
        on_session_init: Arc::new(|_| {}),
        model_catalog: Arc::new(|| {
            let bundled: ClaudeModelCatalog = decode(bundled_claude_model_catalog());
            std::future::ready(Ok(bundled)).boxed()
        }),
        route_model_catalog: always_routed(Arc::clone(&options.route_model_catalog)),
    };
    let mut env = driver_env(&seen, options, text(attachments.path()), text(home.path()));
    change(&mut env);
    let input = ProviderDriverCreateInput {
        instance_id: "claude_work".to_owned(),
        display_name: None,
        accent_color: None,
        environment,
        enabled: true,
        config,
        inference_server_id: None,
    };
    let adapter = create_claude_adapter_v2(env)(input, hooks).await.unwrap();
    assert_eq!(
        (adapter.instance_id(), adapter.driver()),
        ("claude_work", DRIVER)
    );
    let harness = Harness::over(seen, adapter, attachments, home).await;
    let turn = harness.turn("created", 1, "hello");
    harness.start(turn).await.unwrap();
    harness.settle().await;
    harness
}

// 2055 "follows a bare claude on Windows to the npm package executable"
#[tokio::test(start_paused = true)]
async fn follows_a_bare_claude_on_windows_to_the_npm_package_executable() {
    const NPM: &str = r"C:\Users\dev\AppData\Roaming\npm";
    let package = format!(r"{NPM}\node_modules\@anthropic-ai\claude-code\bin\claude.exe");
    let expected = package.clone();
    let harness = first_turn(ClaudeDriverSettings::default(), Vec::new(), |env| {
        env.platform = "win32".to_owned();
        env.resolve_executable = Arc::new(|_, _, _| Some(format!(r"{NPM}\claude.cmd")));
        env.is_executable_file = Arc::new(Box::new(move |path| path == package));
    })
    .await;
    assert_eq!(harness.processes(), 1);
    assert_eq!(harness.options()["pathToClaudeCodeExecutable"], expected);
}

#[tokio::test(start_paused = true)]
async fn gives_the_cli_the_instances_home_and_variables() {
    let home = tempfile::tempdir().unwrap();
    let config = ClaudeDriverSettings {
        home_path: text(home.path()),
        ..ClaudeDriverSettings::default()
    };
    let variable = json!({ "name": "CLAUDE_WORK_NAME", "value": "work", "sensitive": false });
    let harness = first_turn(config, vec![variable], |_| {}).await;
    let environment = &harness.options()["env"];
    assert_eq!(environment["CLAUDE_CONFIG_DIR"], text(home.path()));
    assert_eq!(environment["CLAUDE_WORK_NAME"], "work");
}

// packages/contracts/src/settings.test.ts:277 "lets a Claude instance override the global default"
// and "reads the mode from the legacy switch, in either form servers saved it"
#[test]
fn resolves_the_idle_compaction_of_an_instance() {
    let settings = json!({
        "idleCompaction": "off",
        "providerInstances": {
            "claude_work": { "driver": "claudeAgent", "config": { "idleCompaction": "onReturn" } },
            "claude_personal": { "driver": "claudeAgent" },
            "claude_broken": { "driver": "claudeAgent", "config": { "idleCompaction": "x" } },
        },
    });
    for (instance, mode) in [
        ("claude_work", "onReturn"),
        ("claude_personal", "off"),
        ("claude_broken", "off"),
        ("claudeAgent", "off"),
    ] {
        assert_eq!(resolve_idle_compaction(&settings, instance), mode);
    }
    for (settings, mode) in [
        (json!({ "compactIdleThreads": true }), "beforeCacheExpires"),
        (json!({ "compactIdleThreads": false }), "onReturn"),
        (json!({ "compactIdleThreads": "off" }), "off"),
        (json!({}), "onReturn"),
    ] {
        assert_eq!(resolve_idle_compaction(&settings, "claudeAgent"), mode);
    }
}

#[tokio::test]
async fn logs_the_protocol_of_a_session() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&written);
    let logger_for = claude_protocol_logger(Arc::new(move |event, thread_id| {
        lock(&record).push((event, thread_id));
        std::future::ready(Err("disk full".to_owned())).boxed()
    }));
    let event = json!({ "direction": "outgoing", "stage": "decoded", "payload": { "a": 1 } });
    logger_for("thread-1", "session-1")(event.clone()).await;
    let record = json!({
        "provider": "claudeAgent",
        "protocol": "claude-agent-sdk.query",
        "kind": "protocol",
        "providerSessionId": "session-1",
        "event": event,
    });
    assert_eq!(*lock(&written), [(record, "thread-1".to_owned())]);
}

#[tokio::test]
async fn a_worker_that_does_not_start_leaves_the_settings_unread() {
    let resolve = resolve_claude_settings(
        Arc::new(ClaudeHistoryWorkerHost {
            executable_path: "/nowhere/ortres-node".to_owned(),
            is_executable: true,
            entry: String::new(),
        }),
        Vec::new(),
    );
    let asked = ResolveSettingsOptions {
        cwd: Some("/repo".to_owned()),
        setting_sources: vec!["project".to_owned()],
        server_managed_settings: None,
    };
    let error = resolve(asked).await.unwrap_err();
    assert!(error.cause.contains("ortres-node"), "{}", error.cause);
}

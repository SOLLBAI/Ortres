#![allow(dead_code)]
#![allow(clippy::expect_used)]

//! The status, attachment, spawn, resume and context window cases of `adapter.test.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ortres_shared::agent_scope::{AgentScopeCommand, AgentScopeShape};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::fake_pi::{
    FAKE_SESSION_FILE, FakePi, OpenRuntime, PI_INSTANCE_ID, SESSION_ID, THREAD_ID, TestRuntime,
    Turn, model_selection, open_runtime, open_runtime_with, recorded_idle_state,
};
use super::{PiAdapterServices, lock};
use crate::server_mcp_session::McpProviderSessionConfig;
use crate::server_rpc::ResolvedSpawnCommand;

/// A runtime with its provider thread.
async fn with_thread() -> (Arc<FakePi>, TestRuntime, Value) {
    let fake = FakePi::start().await;
    let runtime = open_runtime(&fake).await;
    let thread = runtime.ensure_thread().await;
    (fake, runtime, thread)
}

fn set_status(fake: &FakePi, key: &str, text: Option<&str>) {
    let mut record = json!({
        "type": "extension_ui_request", "method": "setStatus", "statusKey": key,
    });
    if let Some(text) = text {
        record["statusText"] = json!(text);
    }
    fake.emit(record);
}

fn status_dialog(fake: &FakePi, id: &str) {
    fake.emit(json!({
        "type": "extension_ui_request", "id": id, "method": "input", "title": "Continue?",
    }));
}

/// The dialog is a milestone after the notifications before it.
async fn barrier(fake: &FakePi, runtime: &mut TestRuntime, id: &str) {
    status_dialog(fake, id);
    runtime.take_type("runtime_request.updated").await;
}

fn statuses(runtime: &TestRuntime) -> Value {
    runtime.provider_session()["extensionStatuses"].clone()
}

#[tokio::test]
async fn replaces_keyed_extension_statuses_while_idle() {
    let fake = FakePi::start().await;
    let mut runtime = open_runtime(&fake).await;
    set_status(
        &fake,
        "watch",
        Some("\u{1b}[32mWatching 3 files\u{1b}[0m\u{7}"),
    );
    set_status(&fake, "lint", Some("Lint clean"));
    set_status(&fake, "watch", Some("Watching 4 files"));
    set_status(&fake, "watch", Some("Watching 4 files"));
    set_status(&fake, "watch", Some("\u{1b}[32mWatching 4 files\u{1b}[0m"));
    set_status(&fake, "lint", Some(""));
    set_status(&fake, "missing", None);
    set_status(&fake, "watch", None);
    set_status(&fake, "watch", Some("Watching 4 files"));
    status_dialog(&fake, "status-barrier");
    let mut observed = Vec::new();
    runtime
        .take_event(|event| {
            observed.push(event.clone());
            event["type"] == "runtime_request.updated"
        })
        .await;
    assert_eq!(
        statuses(&runtime),
        json!([{ "key": "watch", "text": "Watching 4 files" }])
    );
    let snapshots: Vec<&Value> = observed
        .iter()
        .filter(|event| event["type"] == "provider_session.updated")
        .map(|event| &event["providerSession"]["extensionStatuses"])
        .collect();
    assert_eq!(snapshots.len(), 6);
    assert_eq!(
        *snapshots[0],
        json!([{ "key": "watch", "text": "Watching 3 files" }])
    );
    assert_eq!(
        *snapshots[2],
        json!([
            { "key": "watch", "text": "Watching 4 files" },
            { "key": "lint", "text": "Lint clean" },
        ])
    );
    assert!(!observed.iter().any(|event| {
        event["type"] == "message.updated"
            || (event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] != "user_input_request")
    }));
    assert_eq!(fake.count_requests("extension_ui_response"), 0);
}

#[tokio::test]
async fn bounds_extension_statuses_and_lets_cleared_keys_free_capacity() {
    let fake = FakePi::start().await;
    let mut runtime = open_runtime(&fake).await;
    let long = "w".repeat(20_000);
    for index in 0..35 {
        let text = if index == 1 {
            long.as_str()
        } else {
            "Watching"
        };
        set_status(&fake, &format!("key-{index}"), Some(text));
    }
    set_status(&fake, "", Some("Invalid"));
    set_status(&fake, &"x".repeat(257), Some("Invalid"));
    fake.emit(json!({
        "type": "extension_ui_request", "method": "setStatus",
        "statusKey": "malformed", "statusText": null,
    }));
    set_status(&fake, "key-0", None);
    set_status(&fake, "replacement", Some("New status"));
    barrier(&fake, &mut runtime, "status-barrier").await;
    let statuses = statuses(&runtime);
    let statuses = statuses.as_array().expect("statuses");
    assert_eq!(statuses.len(), 32);
    assert_eq!(statuses[0]["key"], "key-1");
    assert_eq!(statuses[0]["text"].as_str().expect("text").len(), 4096);
    assert_eq!(
        statuses.last(),
        Some(&json!({ "key": "replacement", "text": "New status" }))
    );
}

#[tokio::test]
async fn publishes_extension_status_while_native_work_awaits_adoption() {
    let fake = FakePi::start().await;
    let offers = crate::provider_core::server_provider_continuation_requests::layer();
    let mut runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            continuation_requests: Some(offers.clone()),
            ..OpenRuntime::default()
        },
    )
    .await;
    runtime.ensure_thread().await;
    fake.emit(json!({ "type": "agent_start" }));
    offers.take().await;
    set_status(&fake, "watch", Some("Native wake"));
    barrier(&fake, &mut runtime, "status-barrier").await;
    assert_eq!(
        statuses(&runtime),
        json!([{ "key": "watch", "text": "Native wake" }])
    );
    assert!(runtime.has_background_work().await);
}

#[tokio::test]
async fn keeps_extension_status_through_settlement_and_clears_it_on_replacement() {
    let (fake, mut runtime, thread) = with_thread().await;
    let watching = json!([{ "key": "watch", "text": "Watching" }]);
    runtime.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    set_status(&fake, "watch", Some("Watching"));
    fake.emit(json!({ "type": "agent_settled" }));
    runtime.take_type("turn.terminal").await;
    assert_eq!(runtime.provider_session()["status"], "ready");
    assert_eq!(statuses(&runtime), watching);
    let next = Turn {
        selection: model_selection("anthropic/other-model"),
        text: "Hello again".to_owned(),
        ..Turn::ordinal(2)
    };
    runtime.start_turn(&thread, next).await;
    assert_eq!(statuses(&runtime), watching);
    fake.emit(json!({ "type": "agent_settled" }));
    runtime.take_type("turn.terminal").await;
    runtime.ensure_thread().await;
    runtime
        .take_event(|event| {
            event["type"] == "provider_session.updated"
                && event["providerSession"]["extensionStatuses"] == json!([])
        })
        .await;
}

#[tokio::test]
async fn keeps_extension_status_through_a_reusable_failure_and_the_next_turn() {
    for failure in ["model error", "rejected prompt", "failed compact"] {
        let (fake, mut runtime, thread) = with_thread().await;
        set_status(&fake, "watch", Some("Watching 3 files"));
        let (command, text) = if failure == "failed compact" {
            ("compact", "/compact")
        } else {
            ("prompt", "Hello pi")
        };
        if failure == "rejected prompt" {
            fake.defer_next_lifecycle("prompt");
        }
        runtime.start_turn(&thread, Turn::text(text)).await;
        fake.take_request(command).await;
        if failure == "model error" {
            fake.emit(json!({
                "type": "message_end",
                "message": {
                    "role": "assistant", "stopReason": "error", "errorMessage": "Rate limited",
                },
            }));
            fake.emit(json!({ "type": "agent_settled" }));
        } else {
            fake.emit(json!({
                "type": "response", "command": command, "success": false,
                "error": "Request rejected",
            }));
        }
        assert_eq!(runtime.terminal_status().await, "failed", "{failure}");
        assert_eq!(runtime.provider_session()["status"], "error");
        set_status(&fake, "watch", Some("Watching 4 files"));
        barrier(&fake, &mut runtime, "failed-turn-status-barrier").await;
        let updated = json!([{ "key": "watch", "text": "Watching 4 files" }]);
        assert_eq!(runtime.provider_session()["status"], "error");
        assert_eq!(statuses(&runtime), updated);
        let next = Turn {
            text: "Hello again".to_owned(),
            ..Turn::ordinal(2)
        };
        runtime.start_turn(&thread, next).await;
        fake.take_request("prompt").await;
        fake.emit(json!({ "type": "agent_settled" }));
        assert_eq!(runtime.terminal_status().await, "completed", "{failure}");
        assert_eq!(runtime.provider_session()["id"], SESSION_ID);
        assert_eq!(runtime.provider_session()["status"], "ready");
        assert_eq!(statuses(&runtime), updated);
    }
}

#[tokio::test]
async fn preserves_extension_statuses_when_a_session_switch_is_vetoed() {
    let (fake, mut runtime, thread) = with_thread().await;
    set_status(&fake, "watch", Some("Watching"));
    barrier(&fake, &mut runtime, "status-barrier").await;
    fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
    fake.veto_next_switch();
    assert!(runtime.resume(&thread).await.is_err());
    assert_eq!(
        statuses(&runtime),
        json!([{ "key": "watch", "text": "Watching" }])
    );
}

#[tokio::test]
async fn handles_status_publications_during_session_switch_hooks() {
    for outcome in ["success", "cancelled", "error"] {
        let (fake, mut runtime, thread) = with_thread().await;
        set_status(&fake, "watch", Some("Watching"));
        set_status(&fake, "lint", Some("Lint clean"));
        fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
        fake.defer_next_lifecycle("switch_session");
        let switching = {
            let input =
                crate::provider_core::server_provider_adapter::ProviderAdapterV2ResumeThreadInput {
                    provider_thread: thread.clone(),
                    thread_id: None,
                    model_selection: None,
                    runtime_policy: None,
                    imported_native_session: None,
                };
            let adapter = Arc::clone(&runtime.runtime);
            tokio::spawn(async move { adapter.resume_thread(input).await })
        };
        let request = fake.take_request("switch_session").await;
        set_status(&fake, "watch", None);
        set_status(&fake, "startup", Some("Fresh status"));
        barrier(&fake, &mut runtime, "switch-hook").await;
        let mut response = json!({
            "type": "response", "id": request["id"], "command": "switch_session",
            "success": outcome != "error", "data": { "cancelled": outcome == "cancelled" },
        });
        if outcome == "error" {
            response["error"] = json!("Session replacement failed");
        }
        fake.emit(response);
        let switched = switching.await.expect("switch");
        assert_eq!(switched.is_err(), outcome != "success", "{outcome}");
        if outcome == "error" {
            assert!(runtime.resume(&thread).await.is_err());
            runtime.take_session_status("error").await;
            assert_eq!(statuses(&runtime), json!([]));
            continue;
        }
        let mut expected = Vec::new();
        if outcome == "cancelled" {
            expected.push(json!({ "key": "lint", "text": "Lint clean" }));
        }
        expected.push(json!({ "key": "startup", "text": "Fresh status" }));
        barrier(&fake, &mut runtime, "after-switch").await;
        assert_eq!(statuses(&runtime), Value::Array(expected), "{outcome}");
    }
}

#[tokio::test]
async fn clears_extension_statuses_on_stop_and_transport_death() {
    for retirement in ["stop", "transport death"] {
        let (fake, mut runtime, thread) = with_thread().await;
        runtime.start_turn(&thread, Turn::default()).await;
        let turn_id = runtime.running_turn_id().await;
        set_status(&fake, "watch", Some("Watching"));
        barrier(&fake, &mut runtime, "status-barrier").await;
        assert_eq!(
            statuses(&runtime),
            json!([{ "key": "watch", "text": "Watching" }])
        );
        let status = if retirement == "stop" {
            runtime.interrupt(&thread, &turn_id, true).await;
            "stopped"
        } else {
            fake.close_stdout();
            "error"
        };
        runtime.take_session_status(status).await;
        assert_eq!(statuses(&runtime), json!([]), "{retirement}");
    }
}

#[tokio::test]
async fn declares_that_its_tool_calls_end_with_its_process() {
    let fake = FakePi::start().await;
    let runtime = open_runtime(&fake).await;
    assert_eq!(
        runtime.runtime.background_tasks_end_with_process(),
        Some(true)
    );
}

#[tokio::test]
async fn keeps_image_bytes_and_the_saved_path_in_the_prompt() {
    let folder = tempfile::tempdir().expect("folder");
    let path = folder.path().join("image");
    std::fs::write(&path, [1, 2, 3]).expect("image");
    let path = path.to_string_lossy().into_owned();
    let saved = path.clone();
    let fake = FakePi::start().await;
    let runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            adjust: Some(Box::new(move |services: &mut PiAdapterServices| {
                services.host.resolve_attachment_path = Arc::new(move |_| Some(saved.clone()));
            })),
            ..OpenRuntime::default()
        },
    )
    .await;
    let thread = runtime.ensure_thread().await;
    let turn = Turn {
        attachments: vec![json!({
            "id": "image", "type": "image", "name": "image.png",
            "mimeType": "image/png", "sizeBytes": 3,
        })],
        ..Turn::default()
    };
    runtime.start_turn(&thread, turn).await;
    let prompt = fake.take_request("prompt").await;
    assert!(prompt["message"].as_str().expect("message").contains(&path));
    assert_eq!(
        prompt["images"],
        json!([{ "type": "image", "data": "AQID", "mimeType": "image/png" }])
    );
}

#[tokio::test]
async fn lists_unavailable_attachments_alongside_resolvable_files_in_the_native_prompt() {
    let folder = tempfile::tempdir().expect("folder");
    let path = folder.path().join("notes");
    std::fs::write(&path, "n").expect("notes");
    let path = path.to_string_lossy().into_owned();
    let saved = path.clone();
    let fake = FakePi::start().await;
    let runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            adjust: Some(Box::new(move |services: &mut PiAdapterServices| {
                services.host.resolve_attachment_path = Arc::new(move |attachment| {
                    (attachment["id"] == "available").then(|| saved.clone())
                });
            })),
            ..OpenRuntime::default()
        },
    )
    .await;
    let thread = runtime.ensure_thread().await;
    let attachment = |id: &str, kind: &str, name: &str, mime_type: &str| {
        json!({
            "id": id, "type": kind, "name": name, "mimeType": mime_type, "sizeBytes": 1,
        })
    };
    let turn = Turn {
        attachments: vec![
            attachment("available", "file", "notes.txt", "text/plain"),
            attachment("missing-file", "file", "missing.txt", "text/plain"),
            attachment("missing-image", "image", "missing.png", "image/png"),
            attachment(
                "missing-future",
                "future",
                "future.bin",
                "application/octet-stream",
            ),
        ],
        ..Turn::default()
    };
    runtime.start_turn(&thread, turn).await;
    let prompt = fake.take_request("prompt").await;
    let message = prompt["message"].as_str().expect("message");
    assert!(message.contains(&path));
    for missing in [
        "missing.txt",
        "missing-file",
        "missing.png",
        "missing-image",
        "future.bin",
        "missing-future",
    ] {
        assert!(message.contains(missing), "{missing}");
    }
    assert_eq!(message.matches("unavailable").count(), 3);
}

/// Counts the stops of the detached work's scope.
struct TestScope {
    stopped: Arc<Mutex<Vec<String>>>,
    stop: Arc<tokio::sync::Notify>,
}

impl AgentScopeShape for TestScope {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        Box::pin(async move {
            AgentScopeCommand {
                command,
                args,
                unit: Some("t3code-pi-test.scope".to_owned()),
            }
        })
    }

    fn oom_killed(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn stop(&self, unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        lock(&self.stopped).push(unit);
        self.stop.notify_one();
        Box::pin(async {})
    }

    fn kill(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn clear(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }
}

/// The `session` row.
#[tokio::test]
async fn cleans_up_detached_work_when_the_session_closes() {
    let stopped: Arc<Mutex<Vec<String>>> = Arc::default();
    let stop = Arc::new(tokio::sync::Notify::new());
    let scope = Arc::new(TestScope {
        stopped: Arc::clone(&stopped),
        stop: Arc::clone(&stop),
    });
    let running = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&running);
    let ended = Arc::new(tokio::sync::Notify::new());
    let end = Arc::clone(&ended);
    let fake = FakePi::start().await;
    let runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            adjust: Some(Box::new(move |services: &mut PiAdapterServices| {
                services.agent_scope = scope;
                // Counts a running Pi for port discovery until its session closes.
                services.host.track_agent = Some(Arc::new(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let (counted, end) = (Arc::clone(&counted), Arc::clone(&end));
                    Box::new(move || {
                        counted.fetch_sub(1, Ordering::SeqCst);
                        end.notify_one();
                    })
                }));
            })),
            ..OpenRuntime::default()
        },
    )
    .await;
    assert_eq!(running.load(Ordering::SeqCst), 1);
    assert!(lock(&stopped).is_empty());
    drop(runtime);
    tokio::time::timeout(std::time::Duration::from_secs(20), ended.notified())
        .await
        .expect("released");
    assert_eq!(running.load(Ordering::SeqCst), 0);
    tokio::time::timeout(std::time::Duration::from_secs(20), stop.notified())
        .await
        .expect("stopped");
    assert_eq!(*lock(&stopped), ["t3code-pi-test.scope"]);
}

/// Starts the given command on its own streams and exits 19 once the flag file is there, so the
/// relay keeps stdout open past the exit of the process the adapter started.
const LEAVES_ITS_CHILD: &str = r#"
const fs = require("node:fs");
const path = require("node:path");
const [flag, command, ...args] = process.argv.slice(1);
require("node:child_process").spawn(command, args, { stdio: "inherit", detached: true }).unref();
const leave = () => { if (fs.existsSync(flag)) process.exit(19); };
fs.watch(path.dirname(flag), leave);
leave();
"#;

/// The `process` row.
#[tokio::test]
async fn cleans_up_detached_work_when_pi_exits_with_its_stdout_open() {
    let folder = tempfile::tempdir().expect("folder");
    let flag = folder.path().join("exit");
    let flag_argument = flag.to_string_lossy().into_owned();
    let stopped: Arc<Mutex<Vec<String>>> = Arc::default();
    let stop = Arc::new(tokio::sync::Notify::new());
    let scope = Arc::new(TestScope {
        stopped: Arc::clone(&stopped),
        stop: Arc::clone(&stop),
    });
    let fake = FakePi::start().await;
    let _runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            adjust: Some(Box::new(move |services: &mut PiAdapterServices| {
                services.agent_scope = scope;
                let relay = Arc::clone(&services.resolve_spawn);
                services.resolve_spawn = Arc::new(move |command, args, env| {
                    let relayed = relay(command, args, env)?;
                    let mut args = vec![
                        "-e".to_owned(),
                        LEAVES_ITS_CHILD.to_owned(),
                        flag_argument.clone(),
                        relayed.command,
                    ];
                    args.extend(relayed.args);
                    Ok(ResolvedSpawnCommand {
                        command: "node".to_owned(),
                        args,
                        shell: false,
                    })
                });
            })),
            ..OpenRuntime::default()
        },
    )
    .await;
    assert!(lock(&stopped).is_empty());
    std::fs::write(&flag, "").expect("flag");
    tokio::time::timeout(std::time::Duration::from_secs(20), stop.notified())
        .await
        .expect("stopped");
    assert_eq!(*lock(&stopped), ["t3code-pi-test.scope"]);
    fake.close_stdout();
}

#[tokio::test]
async fn ends_the_session_as_stopped_when_pi_exits_while_no_turn_runs() {
    let (fake, mut runtime, _thread) = with_thread().await;
    fake.close_stdout();
    let mut last = Value::Null;
    while let Some(event) = runtime.next_event().await {
        let event = event.expect("the events end without a failure");
        if event["type"] == "provider_session.updated" {
            last = event["providerSession"].clone();
        }
    }
    assert_eq!(last["status"], "stopped");
    assert_eq!(last["lastError"], Value::Null);
}

#[tokio::test]
async fn injects_the_t3_mcp_extension_and_bearer_when_a_session_exists() {
    let mcp_sessions = crate::server_mcp_provider_sessions::layer();
    mcp_sessions.set(McpProviderSessionConfig {
        environment_id: "environment-pi-mcp".to_owned(),
        thread_id: THREAD_ID.to_owned(),
        provider_session_id: "mcp-session-pi".to_owned(),
        provider_instance_id: PI_INSTANCE_ID.to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: "Bearer secret-pi-token".to_owned(),
        browser_tools_available: true,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    });
    let fake = FakePi::start().await;
    let _runtime = open_runtime_with(
        &fake,
        OpenRuntime {
            mcp_sessions,
            ..OpenRuntime::default()
        },
    )
    .await;
    let spawn = fake.last_spawn();
    let has = |arg: &str| spawn.args.iter().any(|one| one == arg);
    assert!(has("--extension"));
    assert!(!has("--no-extensions"));
    // A thread's process keeps Pi's startup model refresh unless the user opts out.
    assert!(!has("--offline"));
    assert_eq!(spawn.env.get("PI_OFFLINE"), None);
    assert!(
        spawn
            .args
            .windows(2)
            .any(|pair| pair[0] == "--extension" && pair[1].ends_with("pi-t3-mcp-extension.ts"))
    );
    let env = |key: &str| spawn.env.get(key).map(String::as_str);
    assert_eq!(env("T3_MCP_URL"), Some("http://127.0.0.1:43123/mcp"));
    assert_eq!(env("T3_MCP_BEARER_TOKEN"), Some("secret-pi-token"));
    assert_eq!(env("T3_PI_RUNTIME_MODE"), Some("full-access"));
    assert_eq!(env("ORTRES_THREAD_ID"), Some(THREAD_ID));
}

/// The provider thread an earlier session left.
async fn persisted_thread() -> Value {
    let (_fake, _runtime, thread) = with_thread().await;
    thread
}

async fn open_resuming(fake: &Arc<FakePi>) -> TestRuntime {
    open_runtime_with(
        fake,
        OpenRuntime {
            initial_native_thread_id: Some(FAKE_SESSION_FILE.to_owned()),
            ..OpenRuntime::default()
        },
    )
    .await
}

fn ensure_existing(
    runtime: &TestRuntime,
    existing: &Value,
) -> crate::provider_adapter_input::ProviderAdapterV2EnsureThreadInput {
    let mut input = runtime.ensure_input();
    input.existing_provider_thread = Some(existing.clone());
    input
}

#[tokio::test]
async fn resumes_a_persisted_session_at_spawn_without_replacing_it() {
    let persisted = persisted_thread().await;
    let fake = FakePi::start().await;
    let runtime = open_resuming(&fake).await;
    let resumed = runtime
        .runtime
        .ensure_thread(ensure_existing(&runtime, &persisted))
        .await
        .expect("thread");
    assert_eq!(resumed["id"], persisted["id"]);
    assert!(fake.last_spawn().args.iter().any(|arg| arg == "--session"));
    assert_eq!(fake.count_requests("new_session"), 0);
    assert_eq!(fake.count_requests("switch_session"), 0);
    assert_eq!(fake.count_requests("set_model"), 0);
}

#[tokio::test]
async fn creates_a_fresh_session_when_cold_resume_is_bypassed_before_registration() {
    let persisted = persisted_thread().await;
    let fake = FakePi::start().await;
    let runtime = open_resuming(&fake).await;
    let mut cleared = persisted.clone();
    cleared["nativeThreadRef"] = Value::Null;
    let fresh = runtime
        .runtime
        .ensure_thread(ensure_existing(&runtime, &cleared))
        .await
        .expect("thread");
    assert_eq!(fresh["id"], persisted["id"]);
    assert_eq!(fake.count_requests("new_session"), 1);
    assert_eq!(fake.count_requests("switch_session"), 0);
}

fn spawn_resume(
    runtime: &TestRuntime,
    provider_thread: &Value,
) -> tokio::task::JoinHandle<Result<Value, crate::provider_adapter_error::ProviderAdapterV2Error>> {
    let input = crate::provider_core::server_provider_adapter::ProviderAdapterV2ResumeThreadInput {
        provider_thread: provider_thread.clone(),
        thread_id: None,
        model_selection: None,
        runtime_policy: None,
        imported_native_session: None,
    };
    let adapter = Arc::clone(&runtime.runtime);
    tokio::spawn(async move { adapter.resume_thread(input).await })
}

#[tokio::test]
async fn reserves_registration_during_its_state_read_and_releases_it_on_interruption() {
    let (fake, mut runtime, thread) = with_thread().await;
    runtime
        .start_turn(&thread, Turn::model("anthropic/claude-sonnet"))
        .await;
    fake.take_request("prompt").await;
    fake.work_and_settle();
    runtime.take_type("turn.terminal").await;

    let reading = fake.defer_next_state();
    let registering = spawn_resume(&runtime, &thread);
    reading.await.expect("reading");
    assert!(
        runtime
            .try_start_turn(&thread, Turn::default())
            .await
            .is_err(),
        "A turn was accepted during registration"
    );
    assert!(runtime.resume(&thread).await.is_err());
    fake.resolve_deferred_state(recorded_idle_state(FAKE_SESSION_FILE));
    let resumed = registering.await.expect("join").expect("resume");

    let reading = fake.defer_next_state();
    let interrupted = spawn_resume(&runtime, &resumed);
    reading.await.expect("reading");
    interrupted.abort();
    assert!(interrupted.await.is_err());
    fake.resolve_deferred_state(recorded_idle_state(FAKE_SESSION_FILE));
    fake.fail_next_state(0);
    assert!(runtime.resume(&resumed).await.is_err());

    let next = Turn {
        text: "Continue".to_owned(),
        selection: model_selection("anthropic/claude-sonnet"),
        ..Turn::ordinal(2)
    };
    runtime.start_turn(&resumed, next).await;
    assert_eq!(fake.take_request("prompt").await["message"], "Continue");
    fake.work_and_settle();
    assert_eq!(runtime.terminal_status().await, "completed");
    assert_eq!(fake.count_requests("switch_session"), 0);
    assert_eq!(fake.count_requests("set_model"), 1);
}

#[tokio::test]
async fn respawns_without_the_session_when_pi_exits_on_an_unusable_spawn_session() {
    let persisted = persisted_thread().await;
    let mut cleared = persisted.clone();
    cleared["nativeThreadRef"] = Value::Null;
    // A cleared ref takes the `new_session` path, which must also run the recovery.
    for existing in [persisted, cleared] {
        let fake = FakePi::start().await;
        let spawned = Arc::new(AtomicUsize::new(0));
        let first_had_session = Arc::new(AtomicBool::new(false));
        let (counted, had_session) = (Arc::clone(&spawned), Arc::clone(&first_had_session));
        let runtime = open_runtime_with(
            &fake,
            OpenRuntime {
                initial_native_thread_id: Some(FAKE_SESSION_FILE.to_owned()),
                adjust: Some(Box::new(move |services: &mut PiAdapterServices| {
                    let working = Arc::clone(&services.resolve_spawn);
                    services.resolve_spawn = Arc::new(move |command, args, env| {
                        if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                            return working(command, args, env);
                        }
                        had_session
                            .store(args.iter().any(|arg| arg == "--session"), Ordering::SeqCst);
                        Ok(ResolvedSpawnCommand {
                            command: "node".to_owned(),
                            args: vec!["-e".to_owned(), "process.exit(1)".to_owned()],
                            shell: false,
                        })
                    });
                })),
                ..OpenRuntime::default()
            },
        )
        .await;
        runtime
            .runtime
            .ensure_thread(ensure_existing(&runtime, &existing))
            .await
            .expect("thread");
        assert!(first_had_session.load(Ordering::SeqCst));
        assert_eq!(spawned.load(Ordering::SeqCst), 2);
        assert!(!fake.last_spawn().args.iter().any(|arg| arg == "--session"));
    }
}

#[tokio::test]
async fn reports_resuming_while_pi_switches_to_the_threads_session() {
    let (fake, mut runtime, thread) = with_thread().await;
    fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
    runtime.resume(&thread).await.expect("resume");
    fake.take_request("switch_session").await;
    let mut phases = Vec::new();
    for _ in 0..2 {
        let event = runtime.take_type("provider_session.updated").await;
        phases.push(event["providerSession"]["startupPhase"].clone());
    }
    assert_eq!(phases, vec![json!("resume"), Value::Null]);
}

#[tokio::test]
async fn retires_an_interrupted_switch_before_accepting_further_requests() {
    let (fake, mut runtime, thread) = with_thread().await;
    fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
    fake.defer_next_lifecycle("switch_session");
    let resumed = spawn_resume(&runtime, &thread);
    fake.take_request("switch_session").await;
    resumed.abort();
    assert!(resumed.await.is_err());
    runtime.take_session_status("error").await;
    let mut cleared = thread.clone();
    cleared["nativeThreadRef"] = Value::Null;
    assert!(
        runtime
            .runtime
            .ensure_thread(ensure_existing(&runtime, &cleared))
            .await
            .is_err()
    );
    assert_eq!(fake.count_requests("new_session"), 0);
}

#[tokio::test]
async fn takes_the_context_window_of_pis_selected_model() {
    let fake = FakePi::start().await;
    fake.queue_state(json!({
        "sessionFile": FAKE_SESSION_FILE,
        "model": { "provider": "anthropic", "id": "large", "contextWindow": 1_000_000 },
    }));
    fake.queue_models(vec![
        json!({ "provider": "anthropic", "id": "small", "contextWindow": 32_000 }),
    ]);
    let runtime = open_runtime(&fake).await;
    let thread = runtime.ensure_thread().await;
    let window = |runtime: &TestRuntime, model: &str| {
        runtime
            .runtime
            .get_model_context_window(&model_selection(model), None)
    };
    assert_eq!(window(&runtime, "default"), Some(1_000_000));
    assert_eq!(window(&runtime, "anthropic/large"), Some(1_000_000));
    assert_eq!(window(&runtime, "anthropic/small"), Some(32_000));
    assert_eq!(window(&runtime, "anthropic/unknown"), None);
    let mut other = model_selection("anthropic/large");
    other.instance_id = "other-pi".to_owned();
    assert_eq!(runtime.runtime.get_model_context_window(&other, None), None);
    fake.queue_state(json!({
        "sessionFile": "/fake/replacement.jsonl",
        "model": { "provider": "anthropic", "id": "small", "contextWindow": 32_000 },
    }));
    let mut cleared = thread.clone();
    cleared["nativeThreadRef"] = Value::Null;
    runtime
        .runtime
        .ensure_thread(ensure_existing(&runtime, &cleared))
        .await
        .expect("thread");
    assert_eq!(window(&runtime, "default"), Some(32_000));
}

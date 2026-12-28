//! How a process ends, what it thinks aloud and which model id it is sent: the cases of
//! `ClaudeAdapterV2.test.ts` named in each comment.

use std::path::Path;

use ortres_provider::claude_model_catalog::{ClaudeModelInfo, with_claude_code_model_routes};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::test_harness::*;
use super::*;
use crate::provider::claude_code_model_routes::{
    ResolveSettingsOptions, ResolvedSettings, ResolvedSettingsSource,
    make_claude_code_model_routes, resolve_claude_model_settings_key,
};
use crate::provider::drivers::claude_driver::ClaudeDriverSettings;
use crate::text_generation::claude_text_generation::RouteClaudeModelCatalog;

fn write(path: std::path::PathBuf, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

// 16090 "shows Claude's root refusal when its query exits before the turn starts"
#[tokio::test(start_paused = true)]
async fn shows_that_claude_code_refuses_to_run_as_root() {
    let harness = Harness::with(Options {
        answer: Arc::new(|request| match request["subtype"].as_str() {
            // The process ends in place of answering the title's rename.
            Some("rename_session") => Reply::After(Value::Null),
            _ => Reply::Success(json!({})),
        }),
        ..Options::default()
    })
    .await;
    let refusal = "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons";
    lock(&harness.seen).stderr = format!("{refusal}\n");
    let failed = harness
        .start(harness.turn("root", 2, "Hi"))
        .await
        .unwrap_err();
    assert_eq!(
        shown_failure(&failed),
        format!("Claude Code exited before it started: {refusal}")
    );
}

// 24073 "names the signal that killed the Claude process on the failed turn"
#[tokio::test(start_paused = true)]
async fn names_the_signal_that_killed_the_process() {
    let harness = start_with(Options::default(), "Write a long reply.").await;
    harness
        .offer(assistant_frame("first", "Here is the first part"))
        .await;
    {
        let mut seen = lock(&harness.seen);
        seen.exit_signal = Some("SIGABRT");
        seen.stderr = "fork failed: Resource temporarily unavailable".to_owned();
    }
    harness.offer(Value::Null).await;
    let terminal = harness.terminals().pop().unwrap();
    assert_eq!(terminal["status"], "failed");
    let message = terminal["failure"]["message"].as_str().unwrap();
    assert!(message.contains("Claude Code process terminated by signal SIGABRT"));
    assert!(!message.contains("stderr"));
    assert_eq!(terminal["failure"]["code"], "process_killed_by_signal");
}

// 17625 "keeps a started prompt running until its result"
#[tokio::test(start_paused = true)]
async fn a_completed_prompt_waits_for_its_result() {
    let harness = start_with(Options::default(), "Bump this PR to the latest main.").await;
    let prompt = harness.offered()[0]["uuid"].clone();
    for state in ["queued", "started", "completed"] {
        harness
            .offer(json!({
                "type": "command_lifecycle",
                "command_uuid": prompt,
                "state": state,
                "uuid": state,
                "session_id": NATIVE_SESSION,
            }))
            .await;
    }
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    let result = with(
        result_frame("started-prompt", "Done."),
        json!({ "user_message_uuid": prompt }),
    );
    harness.offer(result).await;
    assert_eq!(harness.terminals().pop().unwrap()["status"], "completed");
}

// 8640 "projects Claude thinking blocks when %s" (2 cases)
#[tokio::test(start_paused = true)]
async fn shows_every_thinking_block_once() {
    for status in ["completed", "interrupted"] {
        let harness = start_with(Options::default(), "Check the plan").await;
        let stream = |event: Value, parent: Option<&str>| {
            json!({
                "type": "stream_event",
                "event": event,
                "parent_tool_use_id": parent,
                "session_id": NATIVE_SESSION,
                "uuid": "stream-frame",
            })
        };
        let message = |id: &str| json!({ "type": "message_start", "message": { "id": id } });
        let begin = |index: u64, thinking: &str| {
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "thinking", "thinking": thinking },
            })
        };
        let delta =
            |delta: Value| json!({ "type": "content_block_delta", "index": 2, "delta": delta });
        let stop = |index: u64| json!({ "type": "content_block_stop", "index": index });
        let snapshot = |id: &str, uuid: &str, thinking: &str| {
            json!({
                "type": "assistant",
                "uuid": uuid,
                "session_id": NATIVE_SESSION,
                "parent_tool_use_id": null,
                "message": {
                    "id": id,
                    "model": "claude-sonnet-4-6",
                    "content": [{
                        "type": "thinking", "thinking": thinking, "signature": "secret-signature",
                    }],
                },
            })
        };
        let first = || {
            snapshot(
                "thought-message",
                "first-snapshot",
                "Authoritative first thought",
            )
        };
        let child = Some("child-tool");
        let mut result = result_frame("reasoning-result", "");
        if status == "interrupted" {
            result["terminal_reason"] = json!("aborted_streaming");
        }
        for frame in [
            stream(message("thought-message"), None),
            stream(begin(2, ""), None),
            stream(
                delta(json!({ "type": "thinking_delta", "thinking": "First " })),
                None,
            ),
            stream(
                delta(json!({ "type": "thinking_delta", "thinking": "thought" })),
                None,
            ),
            stream(
                delta(json!({ "type": "signature_delta", "signature": "secret-signature" })),
                None,
            ),
            stream(stop(2), None),
            first(),
            first(),
            stream(begin(4, "Second thought"), None),
            stream(stop(4), None),
            snapshot("thought-message", "second-snapshot", ""),
            snapshot("completion-only", "third-snapshot", "Completion only"),
            snapshot("redacted", "empty-snapshot", ""),
            stream(message("child-message"), child),
            stream(begin(0, "Child thought"), child),
            stream(message("partial-message"), None),
            stream(begin(0, "Partial thought"), None),
            result,
        ] {
            harness.offer(frame).await;
        }
        assert_eq!(harness.terminals().pop().unwrap()["status"], status);
        let items = latest(harness.items("reasoning"));
        let texts: Vec<&Value> = items.iter().map(|item| &item["text"]).collect();
        assert_eq!(
            texts,
            [
                "Authoritative first thought",
                "Second thought",
                "Completion only",
                "Partial thought",
            ]
        );
        let ordinals: std::collections::HashSet<u64> = items
            .iter()
            .map(|item| item["ordinal"].as_u64().unwrap())
            .collect();
        assert_eq!(ordinals.len(), 4);
        for item in &items {
            assert_eq!(item["streaming"], false);
            assert_ne!(item["completedAt"], Value::Null);
        }
        assert!(
            harness
                .events_of("message.updated")
                .iter()
                .all(|event| event["message"]["role"] != "assistant")
        );
    }
}

fn model_turn(harness: &Harness, ordinal: u64, model: &str, cwd: &str, mode: &str) -> Value {
    let mut turn = harness.turn(&format!("model-{ordinal}"), ordinal, "Request");
    turn["modelSelection"] = json!({ "instanceId": DRIVER, "model": model });
    turn["runtimePolicy"] = with(runtime_policy(cwd), json!({ "runtimeMode": mode }));
    turn
}

fn model_changes(harness: &Harness) -> Vec<Value> {
    harness
        .requested("set_model")
        .into_iter()
        .map(|request| request["model"].clone())
        .collect()
}

// 12693 "renegotiates auto only when switching API models after fallback to default: %s" (2 cases)
#[tokio::test(start_paused = true)]
async fn asks_for_auto_again_only_for_another_model() {
    let haiku = "claude-haiku-4-5-20251001";
    for next in [haiku, "claude-sonnet-4-6"] {
        let harness = Harness::new().await;
        harness
            .start(model_turn(&harness, 1, haiku, CWD, "auto"))
            .await
            .unwrap();
        assert_eq!(harness.options()["permissionMode"], "auto");
        let fallback = json!({ "permissionMode": "default" });
        harness
            .offer(system_frame("init", "fallback", fallback))
            .await;
        assert_eq!(harness.finish("auto-one").await, "completed");
        harness
            .start(model_turn(&harness, 2, next, CWD, "auto"))
            .await
            .unwrap();
        if next == haiku {
            assert_eq!(harness.processes(), 1);
        } else {
            assert_eq!(harness.processes(), 2);
            let options = harness.options();
            assert_eq!(options["model"], next);
            assert_eq!(options["resume"], NATIVE_SESSION);
            assert_eq!(options.get("sessionId"), None);
            assert_eq!(options["permissionMode"], "auto");
        }
        assert_eq!(harness.offered().len(), 2);
        assert_eq!(
            harness.requested("set_permission_mode"),
            Vec::<Value>::new()
        );
        assert_eq!(
            harness.requested("apply_flag_settings"),
            Vec::<Value>::new()
        );
        assert_eq!(model_changes(&harness), Vec::<Value>::new());
    }
}

fn reported(value: &str, resolved: &str) -> ClaudeModelInfo {
    ClaudeModelInfo {
        value: value.to_owned(),
        resolved_model: Some(resolved.to_owned()),
        ..ClaudeModelInfo::default()
    }
}

/// Bedrock with `ANTHROPIC_DEFAULT_*_MODEL` set, as the probe reports it.
fn routed(models: Vec<ClaudeModelInfo>) -> RouteClaudeModelCatalog {
    Arc::new(move |catalog, _, _| {
        std::future::ready(with_claude_code_model_routes(&catalog, &models)).boxed()
    })
}

// 7806 "sends the model id Claude Code reported for the selected catalog model"
#[tokio::test(start_paused = true)]
async fn sends_the_model_id_claude_code_reported() {
    let model = |slug: &str, name: &str| {
        json!({
            "model": {
                "slug": slug, "name": name, "isCustom": false,
                "capabilities": { "optionDescriptors": [] },
            },
            "runtime": {},
            "compatibility": {},
        })
    };
    let catalog = json!({ "models": [
        model("claude-haiku-6", "Claude Haiku 6"),
        model("claude-sonnet-6", "Claude Sonnet 6"),
    ] });
    let harness = Harness::with(Options {
        settings: ClaudeDriverSettings {
            custom_models: json!(["haiku", "sonnet"]),
            ..ClaudeDriverSettings::default()
        },
        model_catalog: Some(decode(catalog)),
        route_model_catalog: routed(vec![
            reported("default", "global.anthropic.claude-sonnet-6"),
            reported("sonnet", "global.anthropic.claude-sonnet-6"),
            reported("haiku", "global.anthropic.claude-haiku-6"),
        ]),
        ..Options::default()
    })
    .await;
    let pins = || {
        let environment = harness.options()["settings"]["env"].clone();
        [
            environment["ANTHROPIC_DEFAULT_HAIKU_MODEL"].clone(),
            environment["ANTHROPIC_DEFAULT_SONNET_MODEL"].clone(),
        ]
    };
    let none = Value::Null;
    // Custom models named like an alias pin it, so a change of pin reopens Claude Code.
    for (ordinal, model, expected) in [
        (1, "claude-haiku-6", [none.clone(), none.clone()]),
        (2, "claude-sonnet-6", [none.clone(), none.clone()]),
        (3, "haiku", [json!("haiku"), none.clone()]),
        (4, "sonnet", [none.clone(), json!("sonnet")]),
        (5, "claude-haiku-6", [none.clone(), none.clone()]),
    ] {
        harness
            .start(model_turn(&harness, ordinal, model, CWD, "full-access"))
            .await
            .unwrap();
        assert_eq!(pins(), expected, "{model}");
        match ordinal {
            1 => assert_eq!(harness.options()["model"], "haiku"),
            2 => assert_eq!(model_changes(&harness), ["sonnet"]),
            _ => {}
        }
        harness.finish(&format!("reported-{ordinal}")).await;
    }
}

// 7906 "keeps the reported model id when a running turn is steered or changes effort"
#[tokio::test(start_paused = true)]
async fn a_steer_keeps_the_reported_model_id() {
    let harness = Harness::with(Options {
        route_model_catalog: routed(vec![reported("haiku", "global.anthropic.claude-haiku-5-5")]),
        ..Options::default()
    })
    .await;
    let haiku = json!({ "instanceId": DRIVER, "model": "claude-haiku-5-5" });
    harness
        .start(model_turn(
            &harness,
            1,
            "claude-haiku-5-5",
            CWD,
            "full-access",
        ))
        .await
        .unwrap();
    assert_eq!(harness.options()["model"], "haiku");
    harness
        .steer("model-1", json!({ "modelSelection": haiku }))
        .await
        .unwrap();
    assert_eq!(model_changes(&harness), Vec::<Value>::new());
    assert_eq!(harness.offered().len(), 2);
    let effort = with(
        haiku,
        json!({ "options": [{ "id": "effort", "value": "high" }] }),
    );
    let change = json!({ "providerThread": harness.latest_thread(), "modelSelection": effort });
    harness
        .session
        .apply_model_selection(decode(change))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(model_changes(&harness), Vec::<Value>::new());
    let flags: Vec<Value> = harness
        .requested("apply_flag_settings")
        .into_iter()
        .map(|request| request["settings"].clone())
        .collect();
    assert_eq!(
        flags,
        [json!({ "effortLevel": "high", "fastMode": null, "ultracode": null })]
    );
}

/// The Agent SDK's `resolveSettings` over the project and local files of a folder.
fn read_settings(asked: &ResolveSettingsOptions) -> ResolvedSettings {
    let mut effective = json!({});
    let mut sources = Vec::new();
    for (source, file) in [
        ("project", "settings.json"),
        ("local", "settings.local.json"),
    ] {
        let Some(cwd) = asked.cwd.as_ref() else {
            continue;
        };
        if !asked.setting_sources.iter().any(|known| known == source) {
            continue;
        }
        let path = Path::new(cwd).join(".claude").join(file);
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let settings: Value = serde_json::from_str(&contents).unwrap();
        merge(&mut effective, settings.clone());
        sources.push(ResolvedSettingsSource {
            source: source.to_owned(),
            settings,
        });
    }
    ResolvedSettings { effective, sources }
}

// 8039 "sends Claude Code's reported model id only where the cwd resolves it as the probe did"
#[tokio::test(start_paused = true)]
async fn uses_the_reported_id_only_where_the_folder_resolves_it_alike() {
    const SONNET: &str =
        r#"{"env":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"global.anthropic.claude-sonnet-4-6"}}"#;
    let probe = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let overridden = tempfile::tempdir().unwrap();
    let local = |folder: &Path| folder.join(".claude").join("settings.local.json");
    write(local(overridden.path()), SONNET);
    let routes = Arc::new(make_claude_code_model_routes(
        Arc::new(|cwd| {
            async move {
                let sources = ["project".to_owned(), "local".to_owned()];
                resolve_claude_model_settings_key(
                    |asked| std::future::ready(Ok(read_settings(&asked))),
                    &sources,
                    cwd.as_deref(),
                )
                .await
            }
            .boxed()
        }),
        text(probe.path()),
    ));
    routes
        .record(vec![reported(
            "haiku",
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        )])
        .await;
    routes.settle();
    let opened = |cwd: String, launch: Option<&'static str>| {
        let routes = Arc::clone(&routes);
        async move {
            let harness = Harness::with(Options {
                settings: ClaudeDriverSettings {
                    launch_args: launch
                        .map(|settings| format!("--settings '{settings}'"))
                        .unwrap_or_default(),
                    ..ClaudeDriverSettings::default()
                },
                route_model_catalog: Arc::new(move |catalog, cwd, launch| {
                    let routes = Arc::clone(&routes);
                    async move {
                        let base = Arc::new(catalog);
                        let routed = routes.route(base, cwd.as_deref(), launch.as_ref()).await;
                        Arc::unwrap_or_clone(routed)
                    }
                    .boxed()
                }),
                ..Options::default()
            })
            .await;
            harness
                .start(model_turn(
                    &harness,
                    1,
                    "claude-haiku-4-5",
                    &cwd,
                    "full-access",
                ))
                .await
                .unwrap();
            harness.options()["model"].clone()
        }
    };
    let kept = "claude-haiku-4-5";
    assert_eq!(opened(text(project.path()), None).await, "haiku");
    assert_eq!(opened(text(project.path()), Some(SONNET)).await, kept);
    let unrelated = Some(r#"{"env":{"FOO":"1"}}"#);
    assert_eq!(opened(text(project.path()), unrelated).await, "haiku");
    // Claude Code resolves `haiku` to Sonnet there, so the slug is the only safe id.
    assert_eq!(opened(text(overridden.path()), None).await, kept);

    // A linked worktree and a repository subdirectory read the main checkout's local file.
    let repo = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let git_directory = repo.path().join(".git").join("worktrees").join("wt");
    write(git_directory.join("commondir"), "../..\n");
    write(
        worktree.path().join(".git"),
        &format!("gitdir: {}\n", git_directory.display()),
    );
    let nested = repo.path().join("packages").join("app");
    std::fs::create_dir_all(&nested).unwrap();
    write(local(repo.path()), SONNET);
    let expected = if cfg!(windows) { "haiku" } else { kept };
    for cwd in [worktree.path(), nested.as_path()] {
        assert_eq!(opened(text(cwd), None).await, expected);
    }
    write(local(repo.path()), r#"{"env":{"FOO":"1"}}"#);
    assert_eq!(opened(text(worktree.path()), None).await, "haiku");
}

// 5080 "resolves cached managed policy from the configured home through the real SDK", with a
// resolver that returns the managed settings it is given in place of the SDK's
#[tokio::test(start_paused = true)]
async fn follows_the_cached_managed_policy() {
    let home = tempfile::tempdir().unwrap();
    let remote = home.path().join("remote-settings.json");
    let open = |launch_args: &'static str| {
        let settings = ClaudeDriverSettings {
            home_path: text(home.path()),
            launch_args: launch_args.to_owned(),
            ..ClaudeDriverSettings::default()
        };
        async move {
            let harness = Harness::with(Options {
                settings,
                resolve: Arc::new(|asked| {
                    Ok(asked
                        .server_managed_settings
                        .clone()
                        .unwrap_or_else(|| json!({})))
                }),
                ..Options::default()
            })
            .await;
            harness.start(harness.turn("one", 1, "Hi")).await.unwrap();
            let options = harness.options();
            let skips = options.get("allowDangerouslySkipPermissions") == Some(&json!(true));
            assert_eq!(skips, options["permissionMode"] == "bypassPermissions");
            options["permissionMode"].clone()
        }
    };
    for (policy, mode) in [
        (
            r#"{"permissions":{"disableBypassPermissionsMode":"disable"},"disableAutoMode":"disable","managedSourcesBehavior":"merge"}"#,
            "default",
        ),
        (
            r#"{"permissions":{"disableBypassPermissionsMode":false,"disableAutoMode":false},"disableAutoMode":false,"managedSourcesBehavior":"merge"}"#,
            "bypassPermissions",
        ),
        (
            r#"{"permissions":{"disableBypassPermissionsMode":"disable","disableAutoMode":"disable"},"disableAutoMode":false}"#,
            "default",
        ),
        (
            r#"{"permissions":{"disableBypassPermissionsMode":true}}"#,
            "auto",
        ),
        ("{ invalid json", "auto"),
    ] {
        write(remote.clone(), policy);
        assert_eq!(open("").await, mode, "{policy}");
    }
    std::fs::remove_file(&remote).unwrap();
    assert_eq!(open("").await, "bypassPermissions");
    let launch = r#"--settings '{"permissions":{"disableBypassPermissionsMode":"disable"}}'"#;
    assert_eq!(open(launch).await, "auto");
    std::fs::create_dir(&remote).unwrap();
    assert_eq!(open("").await, "auto");
}

//! The session, turn, resume and process cases of `ClaudeAdapterV2.test.ts`, each named after the
//! case it ports.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::background_tests::{build_started, init, roster_frame, schedule_wakeup};
use super::test_harness::*;
use super::{DRIVER, claude_provider_capabilities_v2, lock};
use crate::provider::drivers::claude_driver::ClaudeDriverSettings;

fn launch_args(launch_args: &str) -> ClaudeDriverSettings {
    ClaudeDriverSettings {
        launch_args: launch_args.to_owned(),
        ..ClaudeDriverSettings::default()
    }
}

fn appended_prompt(harness: &Harness) -> String {
    harness.options()["systemPrompt"]["append"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Starts one turn in `cwd` with these launch arguments.
async fn start_with(arguments: &str, cwd: &Path) -> (Harness, Result<(), ProviderAdapterV2Error>) {
    let harness = Harness::with(Options {
        settings: launch_args(arguments),
        ..Options::default()
    })
    .await;
    let turn = with(
        harness.turn("append-file", 1, "What is the sentinel?"),
        json!({ "runtimePolicy": runtime_policy(&text(cwd)) }),
    );
    let started = harness.start(turn).await;
    (harness, started)
}

#[tokio::test(start_paused = true)]
async fn a_session_describes_itself_and_its_first_thread() {
    let harness = Harness::new().await;
    let session = harness.session.provider_session();
    assert_eq!(harness.session.driver(), DRIVER);
    assert_eq!(harness.session.provider_session_id(), "provider-session-1");
    assert_eq!(session["status"], "ready");
    assert_eq!(session["cwd"], CWD);
    assert_eq!(session["model"], "claude-sonnet-4-6");
    assert_eq!(session["capabilities"], claude_provider_capabilities_v2());
    assert_eq!(
        harness.thread["nativeThreadRef"],
        json!({ "driver": DRIVER, "nativeId": NATIVE_SESSION, "strength": "strong" })
    );
    assert_eq!(harness.thread["status"], "idle");
    assert_eq!(harness.processes(), 0, "no process before a turn needs one");
}

// 1563 "sends append launch text that starts with two hyphens to Claude"
#[tokio::test(start_paused = true)]
async fn sends_append_launch_text_that_starts_with_two_hyphens() {
    let cwd = tempfile::tempdir().unwrap();
    let (plain, _) = start_with("", cwd.path()).await;
    let (harness, started) = start_with(
        "--append-system-prompt \"-- Always answer in English\"",
        cwd.path(),
    )
    .await;
    started.unwrap();
    assert_eq!(harness.processes(), 1);
    assert_eq!(
        appended_prompt(&harness),
        format!("{}\n\n-- Always answer in English", appended_prompt(&plain))
    );
}

// 1592 "sends append launch arguments to Claude after the T3 instructions"
#[tokio::test(start_paused = true)]
async fn sends_append_launch_arguments_after_our_instructions() {
    let cwd = tempfile::tempdir().unwrap();
    write(cwd.path().join("rules.md"), "File sentinel\n");
    let (plain, _) = start_with("", cwd.path()).await;
    let (harness, started) = start_with(
        "--append-system-prompt \"Inline sentinel\" --append-system-prompt-file rules.md --system-prompt Replacement",
        cwd.path(),
    )
    .await;
    started.unwrap();
    assert_eq!(
        appended_prompt(&harness),
        format!(
            "{}\n\nFile sentinel\n\nInline sentinel",
            appended_prompt(&plain)
        )
    );
    let options = harness.options();
    let extra = options["extraArgs"].as_object().unwrap();
    assert!(!extra.contains_key("append-system-prompt"));
    assert!(!extra.contains_key("append-system-prompt-file"));
    assert_eq!(extra["system-prompt"], "Replacement");
}

// 1624 "merges %s beneath T3's settings" (2 cases)
#[tokio::test(start_paused = true)]
async fn merges_the_settings_launch_argument_beneath_our_settings() {
    let user = r#"{"skillOverrides":{"lint":"off"},"showThinkingSummaries":false}"#;
    for arguments in [
        format!("--settings '{user}'"),
        "--settings user-settings.json".to_owned(),
    ] {
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path().join("user-settings.json"), user);
        let (harness, started) = start_with(&arguments, cwd.path()).await;
        started.unwrap();
        let options = harness.options();
        assert_eq!(
            options["settings"]["skillOverrides"],
            json!({ "lint": "off" })
        );
        assert_eq!(options["settings"]["showThinkingSummaries"], true);
        let extra = options
            .get("extraArgs")
            .and_then(|extra| extra.get("settings"));
        assert_eq!(extra, None, "{arguments}");
    }
}

// 1655 "reads %s from the home directory" (2 cases)
#[tokio::test(start_paused = true)]
async fn reads_launch_argument_files_from_the_home_directory() {
    for argument in ["--settings", "--append-system-prompt-file"] {
        let harness = Harness::with(Options {
            settings: launch_args(&format!("{argument} ~/.claude/settings.json")),
            ..Options::default()
        })
        .await;
        write(
            harness.home.path().join(".claude").join("settings.json"),
            r#"{"skillOverrides":{"lint":"off"}}"#,
        );
        harness.start(harness.turn("home", 1, "Hi")).await.unwrap();
        if argument == "--settings" {
            assert_eq!(
                harness.options()["settings"]["skillOverrides"],
                json!({ "lint": "off" })
            );
        } else {
            assert!(appended_prompt(&harness).contains(r#"{"skillOverrides":{"lint":"off"}}"#));
        }
    }
}

// 1697 "fails the turn before opening Claude for %s" (7 cases)
#[tokio::test(start_paused = true)]
async fn fails_the_turn_before_opening_claude_for_bad_launch_arguments() {
    let cwd = tempfile::tempdir().unwrap();
    let missing = text(&cwd.path().join("missing.md"));
    let missing_settings = text(&cwd.path().join("missing.json"));
    let no_value = |flag: &str, value: &str| {
        format!(
            "The {flag} launch argument has no {value}. Add it after the flag in the Claude launch arguments, then send the message again."
        )
    };
    let bad_settings = |at: &str| {
        format!(
            "Claude could not read the --settings launch argument{at} as a JSON object. Fix it in the Claude launch arguments, then send the message again."
        )
    };
    let no_file = no_value("--append-system-prompt-file", "file path");
    for (arguments, message) in [
        (
            "--append-system-prompt-file missing.md",
            format!(
                "Claude could not read the --append-system-prompt-file launch argument at {missing}. Fix the path in the Claude launch arguments, then send the message again."
            ),
        ),
        ("--append-system-prompt-file", no_file.clone()),
        ("--append-system-prompt-file=", no_file),
        (
            "--append-system-prompt",
            no_value("--append-system-prompt", "text"),
        ),
        (
            "--settings missing.json",
            bad_settings(&format!(" at {missing_settings}")),
        ),
        ("--settings '{not json}'", bad_settings("")),
        (
            r#"--settings '{"env":{"ANTHROPIC_API_KEY":"secret-settings-key"},'"#,
            bad_settings(""),
        ),
    ] {
        let (harness, started) = start_with(arguments, cwd.path()).await;
        assert_eq!(harness.processes(), 0, "{arguments}");
        assert_eq!(shown_failure(&started.unwrap_err()), message, "{arguments}");
    }
}

// 1765 "opens each turn's Claude process inside the installation gate"
#[tokio::test(start_paused = true)]
async fn opens_each_turns_process_inside_the_installation_gate() {
    let gate = Arc::new(crate::provider_installation_gate::layer());
    let harness = Harness::with(Options {
        installation_gate: Some(Arc::clone(&gate)),
        ..Options::default()
    })
    .await;
    let turn = harness.start(harness.turn("gate", 1, "Hello"));
    let update = gate.update(&[DRIVER], async {
        harness.settle().await;
        Ok::<_, ()>(harness.processes())
    });
    let (opened_during_update, started) = futures::join!(update, turn);
    assert_eq!(opened_during_update, Ok(0));
    started.unwrap();
    assert_eq!(harness.processes(), 1);
    // The turn runs on; only the open held the gate.
    let update = gate.update(&[DRIVER], async { Ok::<_, ()>(()) });
    assert_eq!(update.await, Ok(()));
}

// 2083 "fails for a transcript without messages so a fresh session replaces it"
#[tokio::test(start_paused = true)]
async fn refuses_to_resume_a_transcript_without_messages() {
    let config = tempfile::tempdir().unwrap();
    let project = config.path().join("projects").join("-workspace");
    write(
        project.join("native-thread-empty.jsonl"),
        concat!(
            r#"{"type":"last-prompt","lastPrompt":"hello","sessionId":"native-thread-empty"}"#,
            "\n",
            r#"{"type":"cost-state","sessionId":"native-thread-empty","totalCostUSD":0}"#,
            "\n",
        ),
    );
    write(
        project.join("native-thread-saved.jsonl"),
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"hello"},"sessionId":"native-thread-saved"}"#,
            "\n"
        ),
    );
    let harness = Harness::with(Options {
        environment: claude_home(config.path()),
        ..Options::default()
    })
    .await;
    let resume = |native_id: &str, imported: bool| {
        let thread = with(
            harness.thread.clone(),
            json!({ "nativeThreadRef": { "nativeId": native_id } }),
        );
        let mut input = json!({ "providerThread": thread });
        if imported {
            input["importedNativeSession"] = json!(true);
        }
        harness.session.resume_thread(decode(input))
    };
    let refused = |result: Result<Value, ProviderAdapterV2Error>| match result.unwrap_err() {
        ProviderAdapterV2Error::ResumeThread { cause, .. } => {
            cause.unwrap()["detail"].as_str().unwrap().to_owned()
        }
        other => panic!("unexpected error {other:?}"),
    };
    assert_eq!(
        refused(resume("native-thread-empty", false).await),
        "Claude session native-thread-empty has no conversation to resume."
    );
    let saved = resume("native-thread-saved", false).await.unwrap();
    assert_eq!(saved["nativeThreadRef"]["nativeId"], "native-thread-saved");
    let missing = resume("native-thread-missing", false).await.unwrap();
    assert_eq!(
        missing["nativeThreadRef"]["nativeId"],
        "native-thread-missing"
    );
    // An imported session's history lives only in its transcript.
    refused(resume("native-thread-missing", true).await);
}

// 3601 "resumes the native session on a fresh session instance when prior provider turns exist"
// 3613 "creates a fresh native session despite earlier provider-thread turns"
#[tokio::test(start_paused = true)]
async fn resumes_the_native_session_only_when_it_has_turns() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("resume", 2, "Hi"))
        .await
        .unwrap();
    let options = harness.options();
    assert_eq!(harness.processes(), 1);
    assert_eq!(options["resume"], NATIVE_SESSION);
    assert_eq!(options.get("sessionId"), None);
    assert_eq!(options["title"], "Claude attachment test");

    let harness = Harness::new().await;
    let turn = with(
        harness.turn("fresh", 4, "Hi"),
        json!({ "nativeThreadHasTurns": false }),
    );
    harness.start(turn).await.unwrap();
    let options = harness.options();
    assert_eq!(options["sessionId"], NATIVE_SESSION);
    assert_eq!(options.get("resume"), None);
    assert_eq!(options["title"], "Claude attachment test");
}

// 3622 "resumes an imported native session on its first T3 turn"
#[tokio::test(start_paused = true)]
async fn resumes_an_imported_session_on_its_first_turn() {
    let config = tempfile::tempdir().unwrap();
    write(
        config
            .path()
            .join("projects")
            .join("-workspace")
            .join("imported.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n",
    );
    let mut harness = Harness::with(Options {
        environment: claude_home(config.path()),
        ..Options::default()
    })
    .await;
    let imported = with(
        harness.thread.clone(),
        json!({ "nativeThreadRef": { "nativeId": "imported" }, "status": "not_loaded" }),
    );
    harness.thread = harness
        .session
        .resume_thread(decode(
            json!({ "providerThread": imported, "importedNativeSession": true }),
        ))
        .await
        .unwrap();
    let turn = with(
        harness.turn("imported", 1, "Hi"),
        json!({ "nativeThreadHasTurns": false }),
    );
    harness.start(turn).await.unwrap();
    assert_eq!(harness.options()["resume"], "imported");
    assert_eq!(harness.options().get("sessionId"), None);
}

/// Starts a turn of a thread with this title, and ends it.
async fn titled_turn(harness: &Harness, title: &str, ordinal: u64, has_turns: Option<bool>) {
    start_titled(harness, title, ordinal, has_turns).await;
    assert_eq!(
        harness.finish(&format!("title-result-{ordinal}")).await,
        "completed"
    );
}

async fn start_titled(harness: &Harness, title: &str, ordinal: u64, has_turns: Option<bool>) {
    let mut turn = with(
        harness.turn(
            &format!("title-{ordinal}"),
            ordinal,
            "What is the sentinel?",
        ),
        json!({ "appThread": { "title": title } }),
    );
    if let Some(has_turns) = has_turns {
        turn["nativeThreadHasTurns"] = json!(has_turns);
    }
    harness.start(turn).await.unwrap();
}

fn renames(harness: &Harness) -> Vec<String> {
    harness
        .requested("rename_session")
        .iter()
        .map(|request| request["title"].as_str().unwrap().to_owned())
        .collect()
}

// 4181 "renames the native session only when the thread title changed"
#[tokio::test(start_paused = true)]
async fn renames_the_native_session_only_when_the_title_changed() {
    let harness = Harness::new().await;
    titled_turn(&harness, "First title", 1, None).await;
    titled_turn(&harness, "First title", 2, None).await;
    assert_eq!(renames(&harness), Vec::<String>::new());
    titled_turn(&harness, "Renamed title", 3, None).await;
    titled_turn(&harness, "Renamed title", 4, None).await;
    assert_eq!(renames(&harness), ["Renamed title"]);
}

// 4211 "a native /rename retitles the thread without renaming it back"
#[tokio::test(start_paused = true)]
async fn a_native_rename_is_not_renamed_back() {
    let harness = Harness::new().await;
    start_titled(&harness, "First title", 1, None).await;
    harness
        .offer(system_frame(
            "session_title_changed",
            "title-changed-1",
            json!({ "title": "Native title" }),
        ))
        .await;
    harness
        .offer(with(
            result_frame("title-result-1", "Session renamed to: Native title"),
            json!({ "num_turns": 0, "local_command": "rename" }),
        ))
        .await;
    assert_eq!(harness.terminals().len(), 1);
    let titles: Vec<Value> = harness
        .events_of("app_thread.created")
        .iter()
        .map(|event| event["appThread"]["title"].clone())
        .collect();
    assert_eq!(titles, [json!("Native title")]);
    titled_turn(&harness, "Native title", 2, None).await;
    assert_eq!(renames(&harness), Vec::<String>::new());
}

// 4255 "renames a resumed session whose stored title is stale"
#[tokio::test(start_paused = true)]
async fn renames_a_resumed_session_whose_stored_title_is_stale() {
    let harness = Harness::new().await;
    titled_turn(&harness, "First title", 1, Some(true)).await;
    titled_turn(&harness, "First title", 2, Some(true)).await;
    assert_eq!(renames(&harness), ["First title"]);
}

// 4277 "a rename blocked past the deadline still offers the prompt and retries next turn"
#[tokio::test(start_paused = true)]
async fn a_rename_blocked_past_the_deadline_still_offers_the_prompt() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    let harness = Harness::with(Options {
        answer: Arc::new(move |request| {
            let first = request["subtype"] == "rename_session"
                && counted.fetch_add(1, Ordering::Relaxed) == 0;
            if first {
                Reply::Never
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    let before = tokio::time::Instant::now();
    start_titled(&harness, "First title", 1, Some(true)).await;
    assert!(before.elapsed() >= Duration::from_secs(10));
    harness.settle().await;
    assert_eq!(renames(&harness), ["First title"]);
    assert_eq!(harness.offered().len(), 1);
    assert_eq!(harness.finish("title-result-1").await, "completed");
    titled_turn(&harness, "First title", 2, Some(true)).await;
    assert_eq!(renames(&harness), ["First title", "First title"]);
}

// 4316 "renames when reverting to an earlier title after a failed or timed out update"
#[tokio::test(start_paused = true)]
async fn renames_when_reverting_a_title_after_a_failed_update() {
    let harness = Harness::with(Options {
        answer: Arc::new(|request| {
            if request["title"] == "Title B" {
                Reply::Failure("timed out or refused")
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    for (ordinal, title) in [
        (1, "Title A"),
        (2, "Title B"),
        (3, "Title A"),
        (4, "Title A"),
    ] {
        titled_turn(&harness, title, ordinal, Some(true)).await;
    }
    assert_eq!(renames(&harness), ["Title A", "Title B", "Title A"]);
}

// 4356 "preserves the last-applied title across provider-session recreation so a native /rename
// survives"
#[tokio::test(start_paused = true)]
async fn keeps_the_applied_title_across_sessions() {
    let mut harness = Harness::new().await;
    titled_turn(&harness, "First title", 1, None).await;
    let thread = harness.latest_thread();
    assert_eq!(thread["nativeMetadata"]["title"], "First title");
    let (session, _) = open_session(&harness.adapter, &harness.seen, "provider-session-2").await;
    harness.session = session;
    harness.thread = harness
        .session
        .resume_thread(decode(json!({ "providerThread": thread })))
        .await
        .unwrap();
    assert_eq!(harness.thread["nativeMetadata"]["title"], "First title");
    titled_turn(&harness, "First title", 2, Some(true)).await;
    assert_eq!(renames(&harness), Vec::<String>::new());
    titled_turn(&harness, "Second title", 3, Some(true)).await;
    assert_eq!(renames(&harness), ["Second title"]);
}

// 4418 "resumes a stopped query with empty SDK content and a fresh native process, buffered: %s"
// (2 cases)
#[tokio::test(start_paused = true)]
async fn resumes_a_stopped_query_with_empty_content_and_a_fresh_process() {
    for buffered in [false, true] {
        let harness = Harness::new().await;
        let turn = harness.turn("native-resume", 1, "Initial task");
        harness.start(turn.clone()).await.unwrap();
        harness.finish("resume-result-1").await;
        if buffered {
            harness
                .offer(assistant_frame("wake-assistant", "WAKE_DONE"))
                .await;
            harness
                .offer(with(
                    result_frame("wake-result", "WAKE_DONE"),
                    json!({ "origin": { "kind": "task-notification" } }),
                ))
                .await;
        }
        let mut resumed = turn;
        let message = resumed.as_object_mut().unwrap().remove("message").unwrap();
        resumed["messageId"] = message["messageId"].clone();
        resumed["providerTurnOrdinal"] = json!(2);
        harness
            .session
            .resume_turn(decode(resumed))
            .unwrap()
            .await
            .unwrap();
        harness.settle().await;
        assert_eq!(harness.processes(), 2);
        assert_eq!(harness.options()["resume"], NATIVE_SESSION);
        if buffered {
            assert_eq!(harness.offered().len(), 1);
            assert!(
                harness
                    .events_of("turn_item.updated")
                    .iter()
                    .any(|event| event["turnItem"]["text"] == "WAKE_DONE")
            );
        } else {
            assert_eq!(harness.offered()[1]["message"]["content"], json!([]));
            harness.finish("resume-result-2").await;
        }
        assert_eq!(harness.terminals().len(), 2);
    }
}

// 4484 "reports the session cwd on each process's first init, not on repeated inits"
#[tokio::test(start_paused = true)]
async fn reports_the_cwd_on_each_processes_first_init() {
    let harness = Harness::new().await;
    // The CLI may report a resolved path, not the cwd clients key their snapshots on.
    let init = |uuid: &str| system_frame("init", uuid, json!({ "cwd": "/private/workspace" }));
    let turn = |ordinal: u64| {
        with(
            harness.turn(&format!("init-{ordinal}"), ordinal, "Turn"),
            json!({ "providerThread": harness.latest_thread() }),
        )
    };
    let inits = || lock(&harness.seen).inits.clone();
    harness.start(turn(1)).await.unwrap();
    assert_eq!(inits(), Vec::<String>::new());
    harness.offer(init("init-1")).await;
    assert_eq!(inits(), [CWD]);
    harness.finish("init-result-1").await;
    harness.start(turn(2)).await.unwrap();
    harness.offer(init("init-2")).await;
    harness.finish("init-result-2").await;
    assert_eq!(inits(), [CWD]);
    harness.interrupt("init-2", true).await.unwrap();
    harness.start(turn(3)).await.unwrap();
    assert_eq!(harness.processes(), 2);
    harness.offer(init("init-3")).await;
    assert_eq!(inits(), [CWD, CWD]);
}

// 4558 "reports connecting while a turn's first API request is unanswered"
#[tokio::test(start_paused = true)]
async fn reports_connecting_while_the_first_request_is_unanswered() {
    let harness = Harness::new().await;
    let requesting = |uuid: &str| system_frame("status", uuid, json!({ "status": "requesting" }));
    harness
        .start(harness.turn("connecting", 1, "Hello"))
        .await
        .unwrap();
    // Init lands before the request and must not count as its answer.
    harness.offer(system_frame("init", "init", json!({}))).await;
    harness.offer(requesting("status-1")).await;
    harness.offer(assistant_frame("reply", "Hi.")).await;
    // A later request in the same turn is the model working, not startup.
    harness.offer(requesting("status-2")).await;
    harness.finish("connecting-result").await;
    let phases: Vec<Value> = harness
        .events_of("provider_session.updated")
        .iter()
        .map(|event| event["providerSession"]["startupPhase"].clone())
        .collect();
    assert_eq!(phases, [json!("connecting"), Value::Null]);
}

// 4610 "resumes the session a /clear selected after the Claude process is replaced"
#[tokio::test(start_paused = true)]
async fn resumes_the_session_a_clear_selected() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("clear-1", 1, "/clear"))
        .await
        .unwrap();
    // Claude Code reports the session /clear started in its next init frame.
    harness
        .offer(system_frame(
            "init",
            "clear-init",
            json!({ "session_id": "cleared-native-session" }),
        ))
        .await;
    harness.finish("clear-result").await;
    let cleared = harness.latest_thread();
    assert_eq!(
        cleared["nativeThreadRef"]["nativeId"],
        "cleared-native-session"
    );
    harness.interrupt("clear-1", true).await.unwrap();
    let turn = with(
        harness.turn("clear-2", 2, "Continue the cleared conversation"),
        json!({ "providerThread": cleared }),
    );
    harness.start(turn).await.unwrap();
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.options()["resume"], "cleared-native-session");
}

fn policy_turn(harness: &Harness, ordinal: u64, cwd: &str, mode: &str) -> Value {
    let mut policy = runtime_policy(cwd);
    policy["runtimeMode"] = json!(mode);
    with(
        harness.turn(&format!("policy-{ordinal}"), ordinal, "Run git status."),
        json!({ "runtimePolicy": policy }),
    )
}

async fn declines_a_command(harness: &Harness, id: &str, more: Value) {
    let before = harness.cards().len();
    harness
        .ask_tool(id, "Bash", json!({ "command": "git status" }), more)
        .await;
    assert_eq!(harness.cards().len(), before + 1, "{id} must ask");
    let card = harness.open_card();
    assert_eq!(card["kind"], "command");
    harness
        .respond(&card, json!({ "decision": "decline" }))
        .await
        .unwrap();
    assert_eq!(harness.answer_to(id).unwrap()["behavior"], "deny");
}

/// 5253 "asks before restricted Full access tools and follows policy across turns"
#[tokio::test(start_paused = true)]
async fn full_access_follows_the_bypass_policy_across_turns() {
    let harness = Harness::with(Options {
        resolve: Arc::new(|asked| {
            Ok(match asked.cwd.as_deref() {
                Some("/unrestricted") => json!({}),
                Some("/restricted-worktree") => json!({ "permissions": {
                    "disableBypassPermissionsMode": "disable",
                    "disableAutoMode": "disable",
                } }),
                _ => json!({ "permissions": { "disableBypassPermissionsMode": "disable" } }),
            })
        }),
        answer: Arc::new(|request| {
            if request["mode"] == "bypassPermissions" {
                Reply::Failure(
                    "Cannot set permission mode to bypassPermissions because it is disabled by settings or configuration",
                )
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    let resolved = || lock(&harness.seen).resolved.len();
    let notices = || {
        let mut items = harness.events_of("turn_item.updated");
        items.retain(|event| event["turnItem"]["type"] == "system_notice");
        items.len()
    };

    harness
        .start(policy_turn(&harness, 1, "/restricted-worktree", "auto"))
        .await
        .unwrap();
    assert_eq!(harness.options()["permissionMode"], "auto");
    harness.finish("policy-result-1").await;
    assert_eq!((notices(), resolved()), (0, 0));

    harness
        .start(policy_turn(&harness, 2, "/restricted", "full-access"))
        .await
        .unwrap();
    let options = harness.options();
    assert_eq!(options["permissionMode"], "auto");
    assert_eq!(options.get("allowDangerouslySkipPermissions"), None);
    declines_a_command(&harness, "policy-command", json!({})).await;
    harness
        .offer(system_frame(
            "status",
            "policy-enter-plan",
            json!({ "status": null, "permissionMode": "plan" }),
        ))
        .await;
    harness.finish("policy-result-2").await;
    assert_eq!(notices(), 1);

    let processes = harness.processes();
    harness
        .start(policy_turn(&harness, 3, "/restricted", "full-access"))
        .await
        .unwrap();
    assert_eq!(harness.processes(), processes);
    assert_eq!(
        harness.requested("set_permission_mode"),
        [json!({ "subtype": "set_permission_mode", "mode": "auto" })]
    );
    assert_eq!(resolved(), 1);
    harness.finish("policy-result-3").await;

    harness
        .start(policy_turn(
            &harness,
            4,
            "/restricted-worktree",
            "full-access",
        ))
        .await
        .unwrap();
    let options = harness.options();
    assert_eq!(options["permissionMode"], "default");
    assert_eq!(options.get("allowDangerouslySkipPermissions"), None);
    assert_eq!(resolved(), 2);
    harness.finish("policy-result-4").await;

    harness
        .start(policy_turn(&harness, 5, "/unrestricted", "full-access"))
        .await
        .unwrap();
    let options = harness.options();
    assert_eq!(options["permissionMode"], "bypassPermissions");
    assert_eq!(options["allowDangerouslySkipPermissions"], true);
    // Requests the CLI forwards still need a decision before its init and status frames arrive.
    declines_a_command(&harness, "forwarded-before-init", json!({})).await;
    harness
        .offer(system_frame(
            "init",
            "policy-cli-init",
            json!({ "permissionMode": "bypassPermissions" }),
        ))
        .await;
    declines_a_command(&harness, "forwarded-before-status", json!({})).await;
    harness
        .offer(system_frame(
            "status",
            "policy-cli-downgrade",
            json!({ "status": null, "permissionMode": "default" }),
        ))
        .await;
    let reason = "Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed";
    declines_a_command(
        &harness,
        "safety-check-after-downgrade",
        json!({ "decision_reason": reason }),
    )
    .await;
    harness.finish("policy-result-5").await;

    let modes = || {
        let requests = harness.requested("set_permission_mode");
        let modes = requests.iter().map(|request| request["mode"].clone());
        modes.collect::<Vec<_>>()
    };
    let processes = harness.processes();
    harness
        .start(policy_turn(&harness, 6, "/unrestricted", "full-access"))
        .await
        .unwrap();
    assert_eq!(harness.processes(), processes);
    assert_eq!(modes(), ["auto"], "a downgrade is not restored to bypass");
    assert_eq!(resolved(), 3);
    harness
        .offer(system_frame(
            "status",
            "policy-restricted-enter-plan",
            json!({ "status": null, "permissionMode": "plan" }),
        ))
        .await;
    harness.finish("policy-result-6").await;
    assert_eq!(notices(), 1);

    for ordinal in [7, 8] {
        harness
            .start(policy_turn(
                &harness,
                ordinal,
                "/unrestricted",
                "full-access",
            ))
            .await
            .unwrap();
        assert_eq!(harness.processes(), processes);
        assert_eq!(modes(), ["auto", "bypassPermissions", "default"]);
        assert_eq!(harness.offered().len() as u64, ordinal);
        declines_a_command(&harness, &format!("after-plan-{ordinal}"), json!({})).await;
        let status = harness.finish(&format!("policy-result-{ordinal}")).await;
        assert_eq!(status, "completed");
    }
    assert_eq!(notices(), 1);
}

pub(super) fn custom_home(home: &Path) -> ClaudeDriverSettings {
    ClaudeDriverSettings {
        home_path: text(home),
        ..ClaudeDriverSettings::default()
    }
}

// 5547 "combines a normalized custom home with project policy without reading the ambient user
// tier"
#[tokio::test(start_paused = true)]
async fn combines_a_custom_home_with_project_policy() {
    let home = tempfile::tempdir().unwrap();
    write(
        home.path().join("settings.json"),
        "{\n// Claude accepts comments and trailing commas.\n\"permissions\": { \"disableBypassPermissionsMode\": \"disable\", },\n}",
    );
    let harness = Harness::with(Options {
        settings: ClaudeDriverSettings {
            home_path: format!(" {} ", text(home.path())),
            ..ClaudeDriverSettings::default()
        },
        resolve: Arc::new(|_| Ok(json!({ "disableAutoMode": "disable" }))),
        ..Options::default()
    })
    .await;
    harness.start(harness.turn("home", 1, "Hi")).await.unwrap();
    let options = harness.options();
    assert_eq!(options["permissionMode"], "default");
    assert_eq!(options.get("allowDangerouslySkipPermissions"), None);
    assert_eq!(
        lock(&harness.seen).resolved[0].setting_sources,
        ["project", "local"]
    );
}

// 5601 "distinguishes missing custom settings from unreadable, malformed, or unresolved policy"
#[tokio::test(start_paused = true)]
async fn only_a_missing_custom_settings_file_is_benign() {
    let home = tempfile::tempdir().unwrap();
    let settings_file = home.path().join("settings.json");
    let open = || async {
        let harness = Harness::with(Options {
            settings: custom_home(home.path()),
            ..Options::default()
        })
        .await;
        harness.start(harness.turn("home", 1, "Hi")).await.unwrap();
        harness.options()
    };
    assert_eq!(open().await["permissionMode"], "bypassPermissions");
    std::fs::create_dir(&settings_file).unwrap();
    let unreadable = open().await;
    assert_eq!(unreadable["permissionMode"], "auto");
    assert_eq!(unreadable.get("allowDangerouslySkipPermissions"), None);
    std::fs::remove_dir(&settings_file).unwrap();
    write(&settings_file, "{ invalid json");
    assert_eq!(open().await["permissionMode"], "auto");
    std::fs::remove_file(&settings_file).unwrap();

    let failing = AtomicBool::new(true);
    let harness = Harness::with(Options {
        settings: custom_home(home.path()),
        resolve: Arc::new(move |_| {
            if failing.swap(false, Ordering::Relaxed) {
                Err("Cannot resolve managed settings".to_owned())
            } else {
                Ok(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    // A transient resolver failure must only downgrade the failing turn.
    for (ordinal, mode) in [(1, "auto"), (2, "bypassPermissions")] {
        harness
            .start(harness.turn(&format!("recovery-{ordinal}"), ordinal, "Hi"))
            .await
            .unwrap();
        assert_eq!(harness.options()["permissionMode"], mode);
        assert_eq!(
            u64::try_from(lock(&harness.seen).resolved.len()),
            Ok(ordinal)
        );
        let status = harness.finish(&format!("recovery-result-{ordinal}")).await;
        assert_eq!(status, "completed");
    }
    assert_eq!(harness.offered().len(), 2);
}

/// Starts a turn that carries these app context entries, and returns the prompt's text.
async fn context_turn(harness: &Harness, ordinal: u64, app_context: Value) -> String {
    let turn = with(
        harness.turn(
            &format!("context-{ordinal}"),
            ordinal,
            "What did the app report?",
        ),
        json!({ "appContext": app_context }),
    );
    harness.start(turn).await.unwrap();
    harness.settle().await;
    harness.last_offered_text()
}

async fn context_steer(harness: &Harness, ordinal: u64, app_context: Value) -> String {
    harness
        .steer(
            &format!("context-{ordinal}"),
            json!({ "appContext": app_context }),
        )
        .await
        .unwrap();
    harness.settle().await;
    harness.last_offered_text()
}

// 7596 "sends MCP app model context with the next Claude turn"
#[tokio::test(start_paused = true)]
async fn sends_app_context_until_claudes_history_holds_it() {
    let harness = Harness::new().await;
    let note = |text: &str| json!([{ "key": "mcp_app_item-1", "text": text }]);
    let sent = context_turn(&harness, 1, note("Created Jira issue PROJ-42")).await;
    assert!(sent.contains("PROJ-42"));
    // A turn that does not complete may not have put the note in Claude's history.
    harness.interrupt("context-1", false).await.unwrap();
    assert_eq!(harness.terminals()[0]["status"], "interrupted");
    let sent = context_turn(&harness, 2, note("Created Jira issue PROJ-42")).await;
    assert!(sent.contains("PROJ-42"));
    harness.finish("context-result-2").await;
    // Already in Claude's history: resending it every turn would only grow the context.
    let sent = context_turn(&harness, 3, note("Created Jira issue PROJ-42")).await;
    assert!(!sent.contains("PROJ-42"));
    // A note the app changes mid-turn rides on the next steer, once.
    let sent = context_steer(&harness, 3, note("Created Jira issue PROJ-42")).await;
    assert!(!sent.contains("PROJ-42"));
    let sent = context_steer(&harness, 3, note("Created Jira issue PROJ-44")).await;
    assert!(sent.contains("PROJ-44"));
    let sent = context_steer(&harness, 3, note("Created Jira issue PROJ-44")).await;
    assert!(!sent.contains("PROJ-44"));
    harness.finish("context-result-3").await;
    let sent = context_turn(&harness, 4, note("Created Jira issue PROJ-44")).await;
    assert!(!sent.contains("PROJ-44"));
    harness.finish("context-result-4").await;
    let sent = context_turn(&harness, 5, note("Created Jira issue PROJ-43")).await;
    assert!(sent.contains("PROJ-43"));
    harness
        .offer(system_frame(
            "compact_boundary",
            "context-boundary",
            json!({ "compact_metadata": {
                "trigger": "auto", "pre_tokens": 1500, "post_tokens": 400,
            } }),
        ))
        .await;
    harness.finish("context-result-5").await;
    // Compaction summarizes the note away, so the next turn carries it again.
    let sent = context_turn(&harness, 6, note("Created Jira issue PROJ-43")).await;
    assert!(sent.contains("PROJ-43"));
}

// 7698 "does not resend the agent profile after a steer carries a new note"
#[tokio::test(start_paused = true)]
async fn a_steers_note_does_not_forget_the_agent_profile() {
    let harness = Harness::new().await;
    let audit = "Always audit authentication changes.";
    let profile = json!({ "key": "agent_profile", "trusted": true, "text": audit });
    let note = |text: &str| json!({ "key": "mcp_app_item-1", "trusted": false, "text": text });
    let (first, second) = (note("Created PROJ-42"), note("Created PROJ-44"));
    let sent = context_turn(&harness, 1, json!([profile, first])).await;
    assert!(sent.contains(audit));
    harness.finish("profile-result-1").await;
    let sent = context_turn(&harness, 2, json!([profile, first])).await;
    assert!(!sent.contains(audit));
    let sent = context_steer(&harness, 2, json!([second])).await;
    assert!(sent.contains("PROJ-44"));
    harness.finish("profile-result-2").await;
    let sent = context_turn(&harness, 3, json!([profile, first, second])).await;
    assert!(!sent.contains(audit));
    assert!(!sent.contains("PROJ-44"));
}

fn model_turn(harness: &Harness, ordinal: u64, model: &str, options: Value) -> Value {
    let mut turn = harness.turn(&format!("model-{ordinal}"), ordinal, "Request");
    turn["modelSelection"] = json!({ "instanceId": DRIVER, "model": model });
    if !options.is_null() {
        turn["modelSelection"]["options"] = options;
    }
    turn
}

/// The model and flag changes the live process was sent.
fn live_changes(harness: &Harness) -> Vec<Value> {
    lock(&harness.seen)
        .requests
        .iter()
        .filter_map(|request| match request["subtype"].as_str() {
            Some("set_model") => Some(json!({ "model": request["model"] })),
            Some("apply_flag_settings") => Some(request["settings"].clone()),
            _ => None,
        })
        .collect()
}

/// 8380 "applies model, effort and Fast changes to a process running a background shell, but not
/// thinking or a cleared effort"
#[tokio::test(start_paused = true)]
async fn applies_model_effort_and_fast_changes_to_the_live_process() {
    let harness = Harness::new().await;
    let opus = "claude-opus-5-5";
    harness
        .start(model_turn(&harness, 1, opus, Value::Null))
        .await
        .unwrap();
    harness.offer(build_started()).await;
    harness.finish("model-result-1").await;
    assert!(harness.has_background_work().await);
    let slow = json!([{ "id": "fastMode", "value": false }]);
    harness
        .start(model_turn(&harness, 2, opus, slow))
        .await
        .unwrap();
    harness.finish("model-result-2").await;
    assert_eq!(live_changes(&harness), Vec::<Value>::new());
    let fast = json!([
        { "id": "effort", "value": "high" },
        { "id": "ultracode", "value": true },
        { "id": "fastMode", "value": true },
    ]);
    harness
        .start(model_turn(&harness, 3, opus, fast))
        .await
        .unwrap();
    harness.finish("model-result-3").await;
    harness
        .start(model_turn(&harness, 4, "claude-sonnet-4-6", Value::Null))
        .await
        .unwrap();
    harness.finish("model-result-4").await;
    assert_eq!(
        live_changes(&harness),
        [
            json!({ "effortLevel": "high", "fastMode": true, "ultracode": true }),
            json!({ "model": "claude-sonnet-4-6" }),
            json!({ "effortLevel": "high", "fastMode": null, "ultracode": null }),
        ]
    );
    assert_eq!(harness.processes(), 1);
    let no_thinking = json!([{ "id": "thinking", "value": false }]);
    let haiku = "claude-haiku-4-5-20251001";
    for (ordinal, model, options) in [(5, haiku, no_thinking), (6, haiku, Value::Null)] {
        let refused = harness
            .start(model_turn(&harness, ordinal, model, options))
            .await
            .unwrap_err();
        let cause = refused.to_cause().to_string();
        assert!(
            cause.contains("ClaudeBackgroundWorkBlocksQueryReplacementError"),
            "{cause}"
        );
    }
    assert_eq!(harness.processes(), 1);
    assert_eq!(harness.offered().len(), 4);
    assert_eq!(live_changes(&harness).len(), 3);
    assert!(harness.has_background_work().await);
}

// 8470 "applies a model change sent with a steer to the running turn"
#[tokio::test(start_paused = true)]
async fn applies_a_steers_model_change_to_the_running_turn() {
    let harness = Harness::new().await;
    harness
        .start(model_turn(&harness, 1, "claude-opus-5-5", Value::Null))
        .await
        .unwrap();
    let sonnet = json!({ "instanceId": DRIVER, "model": "claude-sonnet-4-6" });
    harness
        .steer("model-1", json!({ "modelSelection": sonnet }))
        .await
        .unwrap();
    harness.settle().await;
    assert_eq!(
        live_changes(&harness),
        [
            json!({ "model": "claude-sonnet-4-6" }),
            json!({ "effortLevel": "high", "fastMode": null, "ultracode": null }),
        ]
    );
    let offered = harness.offered();
    assert_eq!(offered.len(), 2);
    assert_eq!(offered[1]["priority"], "next");
}

// 8522 "fails a model-changing steer when the turn ends during the selection change"
#[tokio::test(start_paused = true)]
async fn a_steer_fails_when_the_turn_ends_during_its_model_change() {
    let harness = Harness::with(Options {
        answer: Arc::new(|request| {
            if request["subtype"] == "apply_flag_settings" {
                Reply::After(result_frame("steer-race-result", "Done."))
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    harness
        .start(model_turn(&harness, 1, "claude-opus-5-5", Value::Null))
        .await
        .unwrap();
    let sonnet = json!({ "instanceId": DRIVER, "model": "claude-sonnet-4-6" });
    let steered = harness
        .steer("model-1", json!({ "modelSelection": sonnet }))
        .await;
    assert!(matches!(
        steered,
        Err(ProviderAdapterV2Error::SteerRun { .. })
    ));
    harness.settle().await;
    assert_eq!(harness.offered().len(), 1);
}

// 8579 "re-sends the model on the turn after a live selection change fails"
#[tokio::test(start_paused = true)]
async fn sends_the_model_again_after_a_live_change_failed() {
    let failing = AtomicBool::new(true);
    let harness = Harness::with(Options {
        answer: Arc::new(move |request| {
            if request["subtype"] == "apply_flag_settings" && failing.swap(false, Ordering::Relaxed)
            {
                Reply::Failure("control request failed")
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    let opus = "claude-opus-5-5";
    harness
        .start(model_turn(&harness, 1, opus, Value::Null))
        .await
        .unwrap();
    harness.finish("model-result-1").await;
    let failed = harness
        .start(model_turn(&harness, 2, "claude-sonnet-4-6", Value::Null))
        .await;
    assert!(failed.is_err());
    // The process may now run Sonnet, so returning to Opus must send it.
    harness
        .start(model_turn(&harness, 3, opus, Value::Null))
        .await
        .unwrap();
    assert_eq!(
        live_changes(&harness),
        [
            json!({ "model": "claude-sonnet-4-6" }),
            json!({ "effortLevel": "high", "fastMode": null, "ultracode": null }),
            json!({ "model": opus }),
            json!({ "effortLevel": "medium", "fastMode": false, "ultracode": null }),
        ]
    );
}

// 8878 "starts the new version, and only for the model change"
#[tokio::test(start_paused = true)]
async fn a_model_change_after_an_update_starts_the_new_version() {
    let program = Arc::new(Mutex::new("/opt/claude/1.0.0".to_owned()));
    let installed = Arc::clone(&program);
    let harness = Harness::with(Options {
        read_program: Arc::new(move || Some(lock(&installed).clone())),
        ..Options::default()
    })
    .await;
    let opus = "claude-opus-5-5";
    harness
        .start(model_turn(&harness, 1, opus, Value::Null))
        .await
        .unwrap();
    harness.finish("update-result-1").await;
    // The update alone restarts nothing.
    *lock(&program) = "/opt/claude/1.0.1".to_owned();
    harness
        .start(model_turn(&harness, 2, opus, Value::Null))
        .await
        .unwrap();
    harness.finish("update-result-2").await;
    assert_eq!(harness.processes(), 1);
    harness
        .start(model_turn(&harness, 3, "claude-sonnet-4-6", Value::Null))
        .await
        .unwrap();
    harness.settle().await;
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.options()["model"], "claude-sonnet-4-6");
    assert_eq!(live_changes(&harness), Vec::<Value>::new());
    assert_eq!(harness.offered().len(), 3);
}

// 8930 "keeps a process that runs background work until that work ends"
#[tokio::test(start_paused = true)]
async fn an_update_waits_for_background_work_to_end() {
    let program = Arc::new(Mutex::new("/opt/claude/1.0.0".to_owned()));
    let installed = Arc::clone(&program);
    let harness = Harness::with(Options {
        read_program: Arc::new(move || Some(lock(&installed).clone())),
        ..Options::default()
    })
    .await;
    let sonnet = "claude-sonnet-4-6";
    let turn = |ordinal, model| model_turn(&harness, ordinal, model, Value::Null);
    harness.start(turn(1, "claude-opus-5-5")).await.unwrap();
    harness.offer(build_started()).await;
    harness.finish("update-result-1").await;
    assert!(harness.has_background_work().await);
    *lock(&program) = "/opt/claude/1.0.1".to_owned();
    harness.start(turn(2, sonnet)).await.unwrap();
    harness.finish("update-result-2").await;
    assert_eq!(live_changes(&harness)[0], json!({ "model": sonnet }));
    assert_eq!(harness.processes(), 1);

    // The background shell ended: the next turn starts the new version.
    harness.offer(roster_frame("empty", &[])).await;
    assert!(!harness.has_background_work().await);
    harness.start(turn(3, sonnet)).await.unwrap();
    harness.settle().await;
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.options()["model"], sonnet);
    assert_eq!(harness.offered().len(), 3);
}

const FIRST_REPLY: &str = "00000000-0000-4000-8000-000000000c01";
const SECOND_REPLY: &str = "00000000-0000-4000-8000-000000000c02";

fn transcript_entry(kind: &str, uuid: &str, content: Value) -> String {
    format!(
        "{}\n",
        json!({
            "isSidechain": false,
            "sessionId": NATIVE_SESSION,
            "type": kind,
            "uuid": uuid,
            "message": { "role": kind, "content": content },
        })
    )
}

fn reply(text: &str) -> Value {
    json!([{ "type": "text", "text": text }])
}

fn our_turn(prompt_uuid: &str) -> String {
    transcript_entry("user", prompt_uuid, json!("Request 1"))
        + &transcript_entry("assistant", FIRST_REPLY, reply("Working."))
        + &transcript_entry("assistant", SECOND_REPLY, reply("Done."))
}

fn terminal_exchange() -> String {
    transcript_entry("user", "terminal-prompt", json!("Typed in the terminal"))
        + &transcript_entry("assistant", "terminal-reply", reply("Answered."))
}

/// `nextTurnAfter`: runs a turn of two replies, writes the transcript, then starts the next turn.
/// What the process still has to do when the next turn starts.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Nothing,
    Shell,
    Wakeup,
    WakeupDueNow,
}

async fn next_turn_after(
    transcript: Option<&dyn Fn(&str) -> String>,
    pinned_head: Option<&str>,
    work: Pending,
) -> Harness {
    let config = tempfile::tempdir().unwrap();
    let mut harness = Harness::with(Options {
        environment: claude_home(config.path()),
        ..Options::default()
    })
    .await;
    if let Some(head) = pinned_head {
        harness.thread["nativeConversationHeadRef"] =
            json!({ "driver": DRIVER, "nativeId": head, "strength": "weak" });
    }
    harness
        .start(harness.turn("stale-1", 1, "Request 1"))
        .await
        .unwrap();
    match work {
        Pending::Nothing => {}
        Pending::Shell => harness.offer(build_started()).await,
        Pending::Wakeup | Pending::WakeupDueNow => {
            let frames = schedule_wakeup(&harness, "toolu_stale_wakeup", Some(3_600));
            harness.offer_all(frames).await;
        }
    }
    harness
        .offer(assistant_frame(FIRST_REPLY, "Working."))
        .await;
    harness.offer(assistant_frame(SECOND_REPLY, "Done.")).await;
    assert_eq!(harness.finish("stale-result").await, "completed");
    if let Some(transcript) = transcript {
        let prompt_uuid = harness.offered()[0]["uuid"].as_str().unwrap().to_owned();
        write(
            config
                .path()
                .join("projects")
                .join("-workspace")
                .join(format!("{NATIVE_SESSION}.jsonl")),
            transcript(&prompt_uuid),
        );
    }
    if work == Pending::WakeupDueNow {
        harness.advance(3_600).await;
    }
    let (next, ()) = tokio::join!(
        harness.start(harness.turn("stale-2", 2, "Request 2")),
        async {
            if work == Pending::WakeupDueNow {
                harness.offer(init("init-wake")).await;
            }
        }
    );
    next.unwrap();
    harness.settle().await;
    harness
}

// 11830 "replaces a warm process when $name" (2 cases)
#[tokio::test(start_paused = true)]
async fn replaces_a_warm_process_that_missed_messages() {
    let changed = |prompt: &str| our_turn(prompt) + &terminal_exchange();
    let long = |prompt: &str| {
        our_turn(prompt)
            + &transcript_entry("user", "terminal-prompt", json!("x".repeat(1_200_000)))
            + &transcript_entry("assistant", "terminal-reply", reply(&"y".repeat(1_200_000)))
    };
    for transcript in [&changed as &dyn Fn(&str) -> String, &long] {
        let harness = next_turn_after(Some(transcript), None, Pending::Nothing).await;
        assert_eq!(harness.processes(), 2);
        assert_eq!(harness.options()["resume"], NATIVE_SESSION);
        assert_eq!(harness.options().get("resumeSessionAt"), None);
    }
}

// 11854 "keeps the warm process when $name" (8 cases)
#[tokio::test(start_paused = true)]
async fn keeps_a_warm_process_that_missed_nothing() {
    let lagging = |prompt: &str| {
        transcript_entry("user", prompt, json!("Request 1"))
            + &transcript_entry("assistant", FIRST_REPLY, reply("Working."))
    };
    let bookkeeping = |prompt: &str| {
        let flagged = |kind: &str, content: Value, flag: &str| {
            let line = transcript_entry(kind, flag, content);
            let mut entry: Value = serde_json::from_str(&line).unwrap();
            entry[flag] = json!(true);
            format!("{entry}\n")
        };
        our_turn(prompt)
            + "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"uuid\":\"sys-1\"}\n"
            + "{\"type\":\"last-prompt\",\"leafUuid\":\"x\"}\n"
            + &flagged("assistant", reply("x"), "isSidechain")
            + &flagged("user", json!("Caveat"), "isMeta")
            + &transcript_entry("user", "stop-1", json!("[Request interrupted by user]"))
            + "{\"type\":\"user\",\"uuid\":\"half-wri"
    };
    let old = |_: &str| {
        transcript_entry("user", "old-1", json!("x".repeat(1_200_000)))
            + &transcript_entry("assistant", "old-2", reply(&"y".repeat(1_200_000)))
    };
    let changed = |prompt: &str| our_turn(prompt) + &terminal_exchange();
    let cases: [(&str, Option<&dyn Fn(&str) -> String>, Option<&str>); 5] = [
        ("the file lags the stream", Some(&lagging), None),
        ("only bookkeeping follows", Some(&bookkeeping), None),
        ("there is no transcript", None, None),
        ("a pinned head decides", Some(&changed), Some(FIRST_REPLY)),
        ("the tail holds none of its messages", Some(&old), None),
    ];
    for (name, transcript, pinned_head) in cases {
        let harness = next_turn_after(transcript, pinned_head, Pending::Nothing).await;
        assert_eq!(harness.processes(), 1, "{name}");
        assert_eq!(harness.offered().len(), 2, "{name}");
    }
    for work in [Pending::Shell, Pending::Wakeup, Pending::WakeupDueNow] {
        let harness = next_turn_after(Some(&changed), None, work).await;
        assert_eq!(harness.processes(), 1);
        assert_eq!(harness.offered().len(), 2);
    }
}

/// Makes the first process exit in place of answering the title's rename.
fn first_process_dies() -> Options {
    let died = AtomicBool::new(false);
    Options {
        answer: Arc::new(move |request| {
            if request["subtype"] == "rename_session" && !died.swap(true, Ordering::Relaxed) {
                Reply::After(Value::Null)
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    }
}

// 16127 "resumes in a fresh session after Claude Code reports its conversation gone"
#[tokio::test(start_paused = true)]
async fn a_conversation_claude_code_cannot_find_is_not_resumed_again() {
    let harness = Harness::with(first_process_dies()).await;
    lock(&harness.seen).stderr =
        format!("No conversation found with session ID: {NATIVE_SESSION}\n");
    let failed = harness
        .start(harness.turn("gone", 2, "Hi"))
        .await
        .unwrap_err();
    assert!(shown_failure(&failed).contains("could not find this conversation"));
    // A failed resume is what sends the next turn to a fresh native session.
    let resumed = harness
        .session
        .resume_thread(decode(json!({ "providerThread": harness.thread })))
        .await;
    assert!(matches!(
        resumed,
        Err(ProviderAdapterV2Error::ResumeThread { .. })
    ));
}

// 16171 "fails a turn whose Claude query ends before its first frame"
#[tokio::test(start_paused = true)]
async fn a_turn_whose_query_already_ended_fails_and_the_next_one_runs() {
    let harness = Harness::with(first_process_dies()).await;
    let failed = harness
        .start(harness.turn("dies", 2, "Hi"))
        .await
        .unwrap_err();
    let ProviderAdapterV2Error::TurnStart { cause, .. } = &failed else {
        panic!("unexpected error {failed:?}");
    };
    assert_eq!(
        cause.as_ref().unwrap()["detail"],
        "Claude provider query ended before the turn could start."
    );
    harness.start(harness.turn("next", 3, "Hi")).await.unwrap();
    assert_eq!(harness.processes(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_second_turn_waits_for_the_first_to_end() {
    let harness = Harness::new().await;
    harness.start(harness.turn("one", 1, "Hi")).await.unwrap();
    let refused = harness
        .start(harness.turn("two", 2, "Hi"))
        .await
        .unwrap_err();
    assert_eq!(
        refused.to_cause()["cause"]["reason"],
        "previous_turn_active"
    );
    assert_eq!(harness.finish("one-result").await, "completed");
    harness.start(harness.turn("two", 2, "Hi")).await.unwrap();
    assert_eq!(harness.processes(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_open_leaves_the_thread_ready_for_the_next_turn() {
    let harness = Harness::new().await;
    lock(&harness.seen).fail_open = true;
    assert!(harness.start(harness.turn("one", 1, "Hi")).await.is_err());
    assert_eq!(harness.offered(), Vec::<Value>::new());
    harness.start(harness.turn("two", 1, "Hi")).await.unwrap();
    // The refused open created no session to resume.
    assert_eq!(harness.options()["sessionId"], NATIVE_SESSION);
}

#[tokio::test(start_paused = true)]
async fn closing_the_session_ends_its_process_without_settling_the_turn() {
    let harness = Harness::new().await;
    harness.start(harness.turn("one", 1, "Hi")).await.unwrap();
    harness.session.close().unwrap().await;
    harness.settle().await;
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    let stdout = lock(&harness.seen).stdout[0].clone();
    assert!(stdout.is_closed());
}

/// The orchestrator asks whether unloading and closing are supported and drops the answer.
#[tokio::test(start_paused = true)]
async fn asking_what_the_session_supports_changes_nothing() {
    let harness = Harness::new().await;
    harness.start(harness.turn("one", 1, "Hi")).await.unwrap();
    let unload = json!({ "providerThread": harness.latest_thread() });
    assert!(harness.session.unload_thread(decode(unload)).is_none());
    drop(harness.session.close());
    harness.settle().await;
    assert!(!lock(&harness.seen).stdout[0].is_closed());
    assert_eq!(harness.finish("one-result").await, "completed");
}

#[tokio::test(start_paused = true)]
async fn dropping_the_session_ends_its_process() {
    let harness = Harness::new().await;
    harness.start(harness.turn("one", 1, "Hi")).await.unwrap();
    let stdout = lock(&harness.seen).stdout[0].clone();
    drop(harness);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(stdout.is_closed());
}

fn rollback(thread: &Value, target: Value, turns: Value) -> Value {
    json!({ "providerThread": thread, "target": target, "providerThreadTurns": turns })
}

/// 9764 "rolls back the first run of a $kind" (3 cases)
#[tokio::test(start_paused = true)]
async fn rolls_back_the_first_run_to_what_the_thread_started_from() {
    for (fork, head) in [(true, true), (true, false), (false, false)] {
        let mut harness = Harness::new().await;
        {
            let mut seen = lock(&harness.seen);
            seen.fork_without_head = !head;
            seen.fresh_session = Some("fresh-native-session");
        }
        if fork {
            harness.thread = harness
                .session
                .fork_thread(decode(json!({
                    "sourceProviderThread": harness.thread,
                    "targetThreadId": THREAD,
                })))
                .await
                .unwrap();
            if head {
                assert_eq!(
                    harness.thread["nativeMetadata"],
                    json!({ "forkHeadMessageId": "fork-head" })
                );
            }
        }
        let turn = with(
            harness.turn("first-run", 1, "This run will be rolled back."),
            json!({ "nativeThreadHasTurns": false }),
        );
        harness.start(turn.clone()).await.unwrap();
        harness
            .offer(assistant_frame("own-run", "Discard this."))
            .await;
        assert_eq!(harness.finish("own-run-result").await, "completed");
        let completed = harness.latest_thread();
        assert_eq!(completed["firstRunOrdinal"], 1);
        let turn_record =
            harness.events_of("provider_turn.updated").pop().unwrap()["providerTurn"].clone();
        let target = json!({
            "type": "thread_start", "checkpointId": "checkpoint-0", "appRunOrdinal": 0,
        });
        let rolled_back = harness
            .session
            .rollback_thread(decode(rollback(&completed, target, json!([turn_record]))))
            .await
            .unwrap()
            .provider_thread;
        assert_eq!(rolled_back["forkedFrom"], harness.thread["forkedFrom"]);
        let next = with(
            turn,
            json!({
                "attemptId": "after-rollback",
                "providerThread": rolled_back,
                "providerTurnOrdinal": 2,
            }),
        );
        harness.start(next).await.unwrap();
        assert_eq!(harness.processes(), 2);
        let options = harness.options();
        if head {
            assert_eq!(
                rolled_back["nativeConversationHeadRef"]["nativeId"],
                "fork-head"
            );
            assert_eq!(options["resume"], "native-fork");
            assert_eq!(options["resumeSessionAt"], "fork-head");
        } else {
            assert_eq!(
                rolled_back["nativeThreadRef"]["nativeId"],
                "fresh-native-session"
            );
            assert_eq!(rolled_back["nativeConversationHeadRef"], Value::Null);
            assert_eq!(options["sessionId"], "fresh-native-session");
            assert_eq!(options.get("resume"), None);
            assert_eq!(options.get("resumeSessionAt"), None);
        }
    }
}

// 9867 "rolls back to the main-thread assistant message when a subagent frame comes last"
#[tokio::test(start_paused = true)]
async fn rolls_back_to_the_main_threads_last_message() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("cursor", 1, "Continue."))
        .await
        .unwrap();
    harness
        .offer(assistant_frame("main-message", "Delegating."))
        .await;
    harness
        .offer(with(
            assistant_frame("subagent-message", "From the subagent."),
            json!({ "parent_tool_use_id": "toolu_subagent" }),
        ))
        .await;
    harness.finish("cursor-result").await;
    let turn = harness.events_of("provider_turn.updated").pop().unwrap()["providerTurn"].clone();
    assert_eq!(turn["nativeTurnRef"]["nativeId"], "main-message");
    let next = with(turn.clone(), json!({ "id": "next-turn", "ordinal": 2 }));
    let target = json!({
        "type": "provider_turn",
        "checkpointId": "checkpoint-1",
        "appRunOrdinal": 1,
        "providerTurn": turn,
    });
    let rolled_back = harness
        .session
        .rollback_thread(decode(rollback(
            &harness.thread,
            target,
            json!([turn, next]),
        )))
        .await
        .unwrap()
        .provider_thread;
    assert_eq!(
        rolled_back["nativeConversationHeadRef"]["nativeId"],
        "main-message"
    );
}

// 3082 "forks a session from its original directory after the workspace root changes". What the
// SDK then writes is a case of `claude_query_runner_layer_tests.rs`.
#[tokio::test(start_paused = true)]
async fn forks_without_naming_a_directory() {
    let harness = Harness::new().await;
    let source = json!({
        "id": "provider-turn-source",
        "providerThreadId": harness.thread["id"],
        "nodeId": "node-source",
        "runAttemptId": "attempt-source",
        "nativeTurnRef": { "driver": DRIVER, "nativeId": "source-cursor", "strength": "weak" },
        "ordinal": 1,
        "status": "completed",
        "startedAt": "2026-10-01T00:00:00.000Z",
        "completedAt": "2026-10-01T00:00:00.000Z",
    });
    let forked = harness
        .session
        .fork_thread(decode(json!({
            "sourceProviderThread": harness.thread,
            "sourceProviderTurns": [source],
            "providerTurnId": "provider-turn-source",
            "targetThreadId": "thread-fork",
        })))
        .await
        .unwrap();
    {
        let seen = lock(&harness.seen);
        assert_eq!(seen.forks.len(), 1);
        let fork = &seen.forks[0];
        assert_eq!(fork.session_id, NATIVE_SESSION);
        // The session is stored under the folder it started in, not under today's.
        assert_eq!(fork.options, json!({ "upToMessageId": "source-cursor" }));
        let home = harness.home.path().to_string_lossy().into_owned();
        assert_eq!(fork.environment, [("CLAUDE_CONFIG_DIR".to_owned(), home)]);
        assert_eq!(fork.thread_id, "thread-fork");
        assert_eq!(fork.provider_session_id, "provider-session-1");
    }
    assert_eq!(forked["nativeThreadRef"]["nativeId"], "native-fork");
    assert_eq!(
        forked["forkedFrom"],
        json!({
            "providerThreadId": harness.thread["id"],
            "providerTurnId": "provider-turn-source",
        })
    );
    let turn = with(
        harness.turn("fork-target", 1, "Respond with fork ok"),
        json!({ "threadId": "thread-fork", "providerThread": forked }),
    );
    harness.start(turn).await.unwrap();
    let options = harness.options();
    assert_eq!(options["resume"], "native-fork");
    assert_eq!(options.get("sessionId"), None);
    assert_eq!(options["cwd"], CWD);
}

// 10075 "never records a subagent uuid for a turn with no main-thread assistant message"
#[tokio::test(start_paused = true)]
async fn a_subagents_message_is_never_the_turns_cursor() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("silent", 1, "Background task completed."))
        .await
        .unwrap();
    harness
        .offer(with(
            assistant_frame("subagent-only", "From the subagent."),
            json!({ "parent_tool_use_id": "toolu_subagent" }),
        ))
        .await;
    harness.finish("silent-result").await;
    let silent = harness.events_of("provider_turn.updated").pop().unwrap()["providerTurn"].clone();
    assert_ne!(silent["nativeTurnRef"]["nativeId"], "subagent-only");
    let silent_id = silent["id"].clone();
    let variant = |id: &str, ordinal: u64, more: Value| {
        with(
            with(silent.clone(), json!({ "id": id, "ordinal": ordinal })),
            more,
        )
    };
    let cursor = json!({ "nativeTurnRef": {
        "driver": DRIVER, "nativeId": "earlier-cursor", "strength": "weak",
    } });
    let roll_back = |turns: Value, text: &str, target: &Value| {
        let target = json!({
            "type": "provider_turn",
            "checkpointId": "checkpoint-silent",
            "appRunOrdinal": 1,
            "providerTurn": target,
            "message": { "role": "user", "text": text, "attachments": [] },
        });
        harness
            .session
            .rollback_thread(decode(rollback(&harness.thread, target, turns)))
    };
    let prompt = "Background task completed.";
    let latest = roll_back(json!([silent]), prompt, &silent)
        .await
        .unwrap()
        .provider_thread;
    assert_eq!(latest["nativeConversationHeadRef"], Value::Null);
    let refused = roll_back(
        json!([silent, variant("next", 2, json!({}))]),
        prompt,
        &silent,
    )
    .await
    .err()
    .unwrap();
    assert!(
        refused
            .to_cause()
            .to_string()
            .contains("no SDK assistant message cursor")
    );

    let earlier = variant("earlier", 0, cursor.clone());
    let across = json!([earlier, silent, variant("next", 2, json!({}))]);
    assert!(roll_back(across.clone(), prompt, &silent).await.is_err());
    let past = roll_back(across, "/compact", &silent)
        .await
        .unwrap()
        .provider_thread;
    assert_eq!(
        past["nativeConversationHeadRef"]["nativeId"],
        "earlier-cursor"
    );
    // Forks omit rolled-back turns, which Claude's transcript still holds past the pinned head.
    let fork = |turns: Value| {
        harness.session.fork_thread(decode(json!({
            "sourceProviderThread": past,
            "sourceProviderTurns": turns,
            "providerTurnId": silent_id,
            "targetThreadId": "thread-fork",
        })))
    };
    fork(json!([earlier, silent])).await.unwrap();
    // A running later turn writes past the head, so the head cannot bound a fork.
    let running = variant(
        "next",
        2,
        json!({ "status": "running", "completedAt": null }),
    );
    assert!(fork(json!([earlier, silent, running])).await.is_err());
    {
        let seen = lock(&harness.seen);
        assert_eq!(seen.forks.len(), 1);
        assert_eq!(seen.forks[0].options["upToMessageId"], "earlier-cursor");
    }
    let third = with(silent.clone(), json!({ "ordinal": 3 }));
    let interrupted = json!([
        variant("earlier", 1, cursor),
        variant("interrupted", 2, json!({ "status": "interrupted" })),
        third,
        variant("next", 4, json!({})),
    ]);
    assert!(roll_back(interrupted, "/compact", &third).await.is_err());

    let next = with(
        harness.turn("after-silent", 2, "Continue."),
        json!({ "providerThread": latest }),
    );
    harness.start(next).await.unwrap();
    assert_eq!(harness.processes(), 2);
    harness
        .offer(assistant_frame("continuing", "Continuing."))
        .await;
    assert_eq!(harness.finish("after-silent-result").await, "completed");
    assert_eq!(harness.options().get("resumeSessionAt"), None);
}

// 9933 "an interrupted turn after a rollback stops resuming at the rolled-back head"
// 10007 "an interrupted turn with no assistant output keeps the rolled-back head"
#[tokio::test(start_paused = true)]
async fn an_interrupted_turn_keeps_a_rolled_back_head_only_without_output() {
    for answered in [true, false] {
        let mut harness = Harness::new().await;
        harness.thread["nativeConversationHeadRef"] =
            json!({ "driver": DRIVER, "nativeId": "pinned-head", "strength": "weak" });
        harness
            .start(harness.turn("pinned", 2, "Run sleep 60."))
            .await
            .unwrap();
        assert_eq!(harness.options()["resumeSessionAt"], "pinned-head");
        if answered {
            harness
                .offer(assistant_frame("noted", "Running sleep."))
                .await;
        }
        harness.interrupt("pinned", false).await.unwrap();
        assert_eq!(harness.terminals()[0]["status"], "interrupted");
        let thread = harness.latest_thread();
        let expected = if answered {
            Value::Null
        } else {
            json!("pinned-head")
        };
        assert_eq!(thread["nativeConversationHeadRef"]["nativeId"], expected);
        harness.thread = thread;
        harness
            .start(harness.turn("after", 3, "And now?"))
            .await
            .unwrap();
        assert_eq!(harness.processes(), 2);
        let options = harness.options();
        assert_eq!(
            options.get("resumeSessionAt").cloned().unwrap_or_default(),
            expected
        );
    }
}

/// Writes a skill the way Claude Code keeps it.
fn write_skill(home: &Path, name: &str, user_only: bool) {
    write(
        home.join("skills").join(name).join("SKILL.md"),
        format!(
            "---\nname: {name}\ndisable-model-invocation: {user_only}\n---\nFollow the {name} instructions.\n"
        ),
    );
}

// 6033 "carries earlier user-only skill instructions on sends and steering with attachments"
#[tokio::test(start_paused = true)]
async fn carries_earlier_user_only_skill_instructions() {
    let home = tempfile::tempdir().unwrap();
    write_skill(home.path(), "interrogate", true);
    write_skill(home.path(), "implement", true);
    write_skill(home.path(), "review", false);
    let harness = Harness::with(Options {
        settings: custom_home(home.path()),
        ..Options::default()
    })
    .await;
    let prompt = "$interrogate then $review then $implement the fixes";
    let turn = with(
        harness.turn("skills", 1, prompt),
        json!({ "runtimePolicy": runtime_policy(&text(home.path())) }),
    );
    harness.start(turn).await.unwrap();
    let interrogate = text(
        &home
            .path()
            .join("skills")
            .join("interrogate")
            .join("SKILL.md"),
    );
    let leading = format!(
        "Ultrathink:\n/interrogate [The user invoked this skill. Follow the instructions at: {interrogate}] then /review then /implement the fixes"
    );
    harness.settle().await;
    assert_eq!(
        harness.offered()[0]["message"]["content"],
        json!([
            { "type": "text", "text": leading },
            { "type": "text", "text": "/implement the fixes" },
        ])
    );
    let id = "skill-dispatch-12345678-1234-1234-1234-123456789abc";
    let attachment = json!({
        "type": "file",
        "id": id,
        "name": "requirements.pdf",
        "mimeType": "application/pdf",
        "sizeBytes": 4,
    });
    harness
        .steer(
            "skills",
            json!({ "message": { "text": prompt, "attachments": [attachment] } }),
        )
        .await
        .unwrap();
    harness.settle().await;
    let saved = text(&harness.attachments.path().join(format!("{id}.pdf")));
    let note = format!("\n\n[Attached file \"requirements.pdf\" is saved at: {saved}]");
    let steer = &harness.offered()[1];
    assert_eq!(steer["priority"], "next");
    assert_eq!(
        steer["message"]["content"],
        json!([
            { "type": "text", "text": format!("{leading}{note}") },
            { "type": "text", "text": format!("/implement the fixes{note}") },
        ])
    );
}

// 6674 "dispatches only skills from the user's text, not from inline handoff history"
#[tokio::test(start_paused = true)]
async fn dispatches_no_skill_from_inline_handoff_history() {
    let home = tempfile::tempdir().unwrap();
    write_skill(home.path(), "review", false);
    let harness = Harness::with(Options {
        settings: custom_home(home.path()),
        ..Options::default()
    })
    .await;
    let history = "Context handoff:\n[Historical user; user_message]\n$review the diff\n\n";
    let turn = with(
        harness.turn("handoff", 1, &format!("{history}continue")),
        json!({
            "runtimePolicy": runtime_policy(&text(home.path())),
            "inlineContextLength": history.len(),
        }),
    );
    harness.start(turn).await.unwrap();
    harness.settle().await;
    let sent = harness.last_offered_text();
    assert!(sent.contains("$review the diff"));
    assert!(!sent.contains("/review"));
}

#[tokio::test(start_paused = true)]
async fn the_adapter_names_its_driver_and_replans_every_selection() {
    let harness = Harness::new().await;
    assert_eq!(harness.adapter.driver(), DRIVER);
    assert_eq!(harness.adapter.instance_id(), DRIVER);
    let groups: HashSet<String> = harness
        .adapter
        .get_capabilities()
        .await
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert!(groups.contains("sessions") && groups.contains("runtimePolicy"));
}

fn latest_items(harness: &Harness, kinds: &[&str]) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    for event in harness.events_of("turn_item.updated") {
        let item = event["turnItem"].clone();
        if !item["type"]
            .as_str()
            .is_some_and(|kind| kinds.contains(&kind))
        {
            continue;
        }
        match items.iter_mut().find(|known| known["id"] == item["id"]) {
            Some(known) => *known = item,
            None => items.push(item),
        }
    }
    items
}

// 8761 "shows $model thinking $texts before a tool call as $expected" (3 cases)
#[tokio::test(start_paused = true)]
async fn shows_thinking_before_a_tool_call() {
    let update = "Found it: the memory file is the cause.";
    let cases: [(&str, [&str; 2], &[&str], &[&str]); 3] = [
        (
            "claude-opus-5-5",
            ["", update],
            &["assistant_message"],
            &[update],
        ),
        ("claude-opus-5", ["", update], &["reasoning"], &[update]),
        (
            "claude-opus-5-5",
            ["Planning the check", " \n "],
            &["reasoning", "reasoning"],
            &["Planning the check", " \n "],
        ),
    ];
    for (model, texts, kinds, shown) in cases {
        let harness = Harness::new().await;
        harness
            .start(harness.turn("thinking", 1, "Check the file"))
            .await
            .unwrap();
        let snapshot = |uuid: &str, content: Value| {
            json!({
                "type": "assistant",
                "uuid": uuid,
                "session_id": NATIVE_SESSION,
                "parent_tool_use_id": null,
                "message": { "id": "reply-message", "model": model, "content": [content] },
            })
        };
        for (index, thinking) in texts.iter().enumerate() {
            harness
                .offer(snapshot(
                    &format!("thinking-snapshot-{index}"),
                    json!({ "type": "thinking", "thinking": thinking, "signature": "sig" }),
                ))
                .await;
        }
        harness
            .offer(snapshot(
                "tool-snapshot",
                json!({
                    "type": "tool_use", "id": "tool-1", "name": "Bash",
                    "input": { "command": "ls" },
                }),
            ))
            .await;
        harness.offer(result_frame("tool-result", "")).await;
        assert_eq!(harness.terminals().len(), 1);
        let items = latest_items(&harness, &["reasoning", "assistant_message"]);
        let field =
            |name: &str| -> Vec<Value> { items.iter().map(|item| item[name].clone()).collect() };
        assert_eq!(field("type"), kinds);
        assert_eq!(field("text"), shown);
    }
}

// 11920 "Claude Stop-hook notices: $name" (3 cases)
#[tokio::test(start_paused = true)]
async fn shows_only_stop_hook_notices_that_matter() {
    for (fields, visible) in [
        (json!({ "level": "notice" }), false),
        (
            json!({ "level": "notice", "prevent_continuation": true }),
            true,
        ),
        (json!({ "level": "warning" }), true),
    ] {
        let harness = Harness::new().await;
        harness
            .start(harness.turn("stop-hook", 1, "Continue."))
            .await
            .unwrap();
        let content = "Stop says: 40 scans, 0 findings";
        let notice = with(fields, json!({ "content": content }));
        harness
            .offer(system_frame("informational", "stop-hook-notice", notice))
            .await;
        harness
            .offer(result_frame("stop-hook-result", content))
            .await;
        assert_eq!(harness.terminals()[0]["status"], "completed");
        let shown: Vec<Value> = latest_items(&harness, &["system_notice"])
            .iter()
            .map(|item| item["message"].clone())
            .collect();
        let expected = if visible {
            vec![json!(content)]
        } else {
            Vec::new()
        };
        assert_eq!(shown, expected);
    }
}

pub(super) fn pdf(pages: usize, size: usize) -> Vec<u8> {
    let mut text = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count {pages} >> endobj\n"
    );
    for page in 0..pages {
        text += &format!(
            "{} 0 obj << /Type /Page /Parent 2 0 R >> endobj\n",
            page + 3
        );
    }
    let mut bytes = text.into_bytes();
    let padded = size.saturating_sub(5).max(bytes.len());
    bytes.resize(padded, b' ');
    bytes.extend(b"%%EOF");
    bytes
}

pub(super) fn document(id: &str, size: usize) -> Value {
    json!({
        "type": "file", "id": id, "name": "requirements.pdf",
        "mimeType": "application/pdf", "sizeBytes": size,
    })
}

fn image(id: &str, size: usize) -> Value {
    json!({
        "type": "image", "id": id, "name": "diagram.png",
        "mimeType": "image/png", "sizeBytes": size,
    })
}

pub(super) fn blocks(content: &Value, kind: &str) -> usize {
    content.as_array().map_or(0, |blocks| {
        blocks.iter().filter(|block| block["type"] == kind).count()
    })
}

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const DOCUMENT: &str = "budget-12345678-1234-1234-1234-123456789abc";
const IMAGE: &str = "budget-abcdefab-1234-1234-1234-123456789abc";

/// A turn or steer message with these attachments.
pub(super) fn attached(text: &str, attachments: &[Value]) -> Value {
    json!({ "message": { "text": text, "attachments": attachments } })
}

pub(super) fn write_attachments(harness: &Harness, document: &[u8], image: &[u8]) {
    write(
        harness.attachments.path().join(format!("{DOCUMENT}.pdf")),
        document,
    );
    write(
        harness.attachments.path().join(format!("{IMAGE}.png")),
        image,
    );
}

pub(super) fn last_content(harness: &Harness) -> Value {
    harness.offered().pop().unwrap()["message"]["content"].clone()
}

// 4854 "restores retained attachment counters after %s" (9 cases)
#[tokio::test(start_paused = true)]
async fn restores_retained_attachment_counters() {
    for outcome in [
        "resume",
        "legacy",
        "compacted",
        "preserved-segment",
        "preserved-messages",
        "failed",
        "stopped",
        "fork-bytes",
        "fork-pages",
    ] {
        let harness = Harness::new().await;
        write_attachments(&harness, &pdf(100, 19 * MIB), &[]);
        let turn = with(
            harness.turn("spend", 1, ""),
            attached("Read this PDF.", &[document(DOCUMENT, 19 * MIB)]),
        );
        harness.start(turn).await.unwrap();
        harness.settle().await;
        assert_eq!(last_content(&harness)[0]["type"], "document", "{outcome}");
        let prompt = harness.offered()[0]["uuid"].clone();
        let boundary = |preserved: Value| {
            let metadata = with(
                json!({ "trigger": "auto", "pre_tokens": 1500, "post_tokens": 400 }),
                preserved,
            );
            system_frame(
                "compact_boundary",
                "boundary",
                json!({ "compact_metadata": metadata }),
            )
        };
        let after_compacting = match outcome {
            "compacted" => Some(boundary(json!({}))),
            "preserved-segment" => Some(boundary(json!({ "preserved_segment": {
                "head_uuid": prompt, "tail_uuid": prompt, "anchor_uuid": "boundary",
            } }))),
            "preserved-messages" => Some(boundary(json!({ "preserved_messages": {
                "anchor_uuid": "boundary", "uuids": [prompt],
            } }))),
            "failed" => Some(system_frame(
                "status",
                "boundary",
                json!({
                    "status": null,
                    "compact_result": "failed",
                    "compact_error": "Could not compact.",
                }),
            )),
            "stopped" => Some(system_frame(
                "status",
                "boundary",
                json!({ "status": null }),
            )),
            _ => None,
        };
        if let Some(frame) = after_compacting {
            harness
                .offer(system_frame(
                    "status",
                    "compacting",
                    json!({ "status": "compacting" }),
                ))
                .await;
            harness.offer(frame).await;
        }
        harness.finish("spend-result").await;
        let mut persisted = harness.latest_thread();
        let budget = persisted["nativeMetadata"]["claudeAttachmentBudget"].clone();
        if outcome == "compacted" {
            assert_eq!(budget, json!({ "bytesUsed": 0, "pagesUsed": 0 }));
        } else {
            assert_eq!(budget["pagesUsed"], 100, "{outcome}");
            assert!(budget["bytesUsed"].as_u64().unwrap() > 25 * 1024 * 1024);
        }
        if outcome == "legacy" {
            persisted["nativeMetadata"] = Value::Null;
        }
        let fork = outcome.starts_with("fork-");
        if fork {
            persisted = harness
                .session
                .fork_thread(decode(json!({
                    "sourceProviderThread": persisted,
                    "targetThreadId": THREAD,
                })))
                .await
                .unwrap();
            assert_eq!(
                persisted["nativeMetadata"]["claudeAttachmentBudget"],
                budget
            );
        }

        let mut resumed = Harness::new().await;
        resumed.thread = resumed
            .session
            .resume_thread(decode(json!({ "providerThread": persisted })))
            .await
            .unwrap();
        write_attachments(&resumed, &pdf(1, 0), &vec![1; 4 * MIB]);
        let (pdf, png) = (document(DOCUMENT, 200), image(IMAGE, 4 * MIB));
        let attachments = match outcome {
            "fork-bytes" => vec![png.clone(), png],
            "fork-pages" => vec![pdf],
            _ => vec![pdf, png.clone(), png],
        };
        let turn = with(
            resumed.turn("resumed", 2, ""),
            attached("Read the PDF and both images.", &attachments),
        );
        resumed.start(turn).await.unwrap();
        resumed.settle().await;
        let resume = if fork { "native-fork" } else { NATIVE_SESSION };
        assert_eq!(resumed.options()["resume"], resume);
        let content = last_content(&resumed);
        let native = usize::from(matches!(outcome, "legacy" | "compacted"));
        assert_eq!(blocks(&content, "document"), native, "{outcome}");
        assert_eq!(blocks(&content, "image"), 2 * native, "{outcome}");
        assert!(content.to_string().len() < 32_000_000);
    }
}

// 2476 "preserves $name with native PDFs, images, and paths on sends and steering", the four cases
// without a spent budget
#[tokio::test(start_paused = true)]
async fn sends_and_steers_carry_attachments_and_skills() {
    let home = tempfile::tempdir().unwrap();
    write(
        home.path()
            .join("skills")
            .join("implement")
            .join("SKILL.md"),
        "---\ndescription: Implement the requested change\n---\nImplement it.\n",
    );
    for (prompt, expected, command, ultrathink, resumed) in [
        (
            "What’s in this image?",
            "Ultrathink:\nWhat’s in this image?",
            None,
            true,
            false,
        ),
        (
            "please $implement fixes\n\nThen report the result",
            "Ultrathink:\nplease /implement fixes\n\nThen report the result",
            Some("/implement fixes\n\nThen report the result"),
            true,
            false,
        ),
        ("$implement fixes", "/implement fixes", None, false, false),
        (
            "Inspect this file",
            "Ultrathink:\nInspect this file",
            None,
            true,
            true,
        ),
    ] {
        let harness = Harness::with(Options {
            settings: custom_home(home.path()),
            ..Options::default()
        })
        .await;
        let (png, pdf_block) = (image(IMAGE, 4), document(DOCUMENT, 4));
        let attachments = if resumed {
            vec![png]
        } else {
            vec![png, pdf_block]
        };
        let mut turn = with(
            harness.turn("attachments", 1, ""),
            attached(prompt, &attachments),
        );
        turn["nativeThreadHasTurns"] = json!(resumed);
        if !ultrathink {
            turn["modelSelection"]["options"] = json!([]);
        }
        if !resumed {
            // A prompt that was never delivered spends nothing of the page budget.
            write_attachments(&harness, &pdf(60, 0), &[1, 2, 3, 4]);
            lock(&harness.seen).fail_open = true;
            assert!(harness.start(turn.clone()).await.is_err());
            assert_eq!(harness.offered(), Vec::<Value>::new());
        }
        write_attachments(&harness, &pdf(60, 0), &[1, 2, 3, 4]);
        harness.start(turn).await.unwrap();
        harness.settle().await;

        let directory = harness.attachments.path();
        let mut notes = format!(
            "\n\n[Attached image \"diagram.png\" is saved at: {}]",
            text(&directory.join(format!("{IMAGE}.png")))
        );
        if !resumed {
            notes += &format!(
                "\n\n[Attached file \"requirements.pdf\" is saved at: {}]",
                text(&directory.join(format!("{DOCUMENT}.pdf")))
            );
        }
        let request = json!({ "type": "text", "text": format!("{expected}{notes}") });
        let content = last_content(&harness);
        let sent = content.as_array().unwrap();
        let image_at = usize::from(command.is_some());
        assert_eq!(
            sent[image_at],
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": "AQIDBA==" },
            })
        );
        assert_eq!(
            blocks(&content, "document"),
            usize::from(!resumed),
            "{prompt}"
        );
        match command {
            Some(command) => {
                assert_eq!(sent[0], request);
                assert_eq!(sent.last().unwrap()["text"], format!("{command}{notes}"));
            }
            None => assert_eq!(sent.last(), Some(&request)),
        }

        write_attachments(&harness, &pdf(1, 0), &[1, 2, 3, 4]);
        harness
            .steer("attachments", attached(prompt, &attachments))
            .await
            .unwrap();
        harness.settle().await;
        assert_eq!(harness.offered()[1]["priority"], "next");
        let steered = last_content(&harness);
        assert_eq!(steered.as_array().unwrap().len(), sent.len());
        assert_eq!(steered[0], sent[0]);
        assert_eq!(steered.as_array().unwrap().last(), sent.last());
        // A steer without attachments stays plain text.
        harness
            .steer("attachments", attached("Continue.", &[]))
            .await
            .unwrap();
        harness.settle().await;
        let plain = if ultrathink {
            "Ultrathink:\nContinue."
        } else {
            "Continue."
        };
        assert_eq!(last_content(&harness), plain);
    }
}

// 2476, the cases "retained-images", "retained-text", "same-message-images", "retained-documents",
// "later-images" and "partial-images"
#[tokio::test(start_paused = true)]
async fn files_past_the_native_budget_stay_paths() {
    let (doc, png) = (document(DOCUMENT, 4), image(IMAGE, 4));
    let long_text = "x".repeat(10 * MIB);
    let images = [png.clone(), png.clone()];
    let with_document = [doc.clone(), png.clone(), png];
    let only_document = [doc];
    let cases: [(&str, &str, &[Value], &[Value], usize); 4] = [
        ("retained-images", "Read.", &images, &only_document, 19),
        ("retained-text", &long_text, &[], &only_document, 19),
        ("same-message-images", "Read.", &images, &with_document, 19),
        (
            "retained-documents",
            "Read.",
            &only_document,
            &only_document,
            20,
        ),
    ];
    for (name, first_text, first, steered, size) in cases {
        let harness = Harness::new().await;
        write_attachments(&harness, &pdf(1, 10 * MIB), &vec![0; 4 * MIB]);
        let turn = with(harness.turn("budget", 1, ""), attached(first_text, first));
        harness.start(turn).await.unwrap();
        write_attachments(&harness, &pdf(1, size * MIB), &vec![0; 4 * MIB]);
        harness
            .steer("budget", attached("Read.", steered))
            .await
            .unwrap();
        harness.settle().await;
        assert_eq!(blocks(&last_content(&harness), "document"), 0, "{name}");
        let path = text(&harness.attachments.path().join(format!("{DOCUMENT}.pdf")));
        assert!(harness.last_offered_text().contains(&path), "{name}");
    }

    for (size, sent) in [(19, 0), (16, 1)] {
        let harness = Harness::new().await;
        write_attachments(&harness, &pdf(1, size * MIB), &vec![0; 4 * MIB]);
        let turn = with(
            harness.turn("first", 1, ""),
            attached("Read.", &only_document),
        );
        harness.start(turn).await.unwrap();
        harness.settle().await;
        assert_eq!(blocks(&last_content(&harness), "document"), 1);
        harness.interrupt("first", false).await.unwrap();
        let turn = with(harness.turn("later", 2, ""), attached("Read.", &images));
        harness.start(turn).await.unwrap();
        harness.settle().await;
        assert_eq!(blocks(&last_content(&harness), "image"), sent);
        harness
            .steer("later", attached("Read.", &images))
            .await
            .unwrap();
        harness.settle().await;
        assert_eq!(blocks(&last_content(&harness), "image"), 0);
        let path = text(&harness.attachments.path().join(format!("{IMAGE}.png")));
        assert!(harness.last_offered_text().contains(&path));
    }
}

// 5691 "pins tool search on when the user's Claude settings choose auto"
#[tokio::test(start_paused = true)]
async fn pins_tool_search_on_when_the_settings_choose_auto() {
    let setting = |value: &str| format!(r#"{{"env":{{"ENABLE_TOOL_SEARCH":"{value}"}}}}"#);
    let home = tempfile::tempdir().unwrap();
    let opened = |user: String, cwd: String, process: Option<&'static str>, arguments: String| {
        write(home.path().join("settings.json"), user);
        let settings = ClaudeDriverSettings {
            launch_args: arguments,
            ..custom_home(home.path())
        };
        let environment = process
            .map(|value| ("ENABLE_TOOL_SEARCH".to_owned(), value.to_owned()))
            .into_iter()
            .collect();
        async move {
            let harness = Harness::with(Options {
                settings,
                environment,
                platform: if cfg!(windows) { "win32" } else { "linux" },
                ..Options::default()
            })
            .await;
            let turn = with(
                harness.turn("tool-search", 1, "Run git status."),
                json!({ "runtimePolicy": runtime_policy(&cwd) }),
            );
            harness.start(turn).await.unwrap();
            let options = harness.options();
            options
                .get("settings")
                .map(|settings| settings["env"]["ENABLE_TOOL_SEARCH"].clone())
                .unwrap_or_default()
        }
    };
    let plain = |user: String| opened(user, CWD.to_owned(), None, String::new());
    assert_eq!(plain(setting("auto")).await, "true");
    assert_eq!(plain(setting("false")).await, Value::Null);
    assert_eq!(plain("{}".to_owned()).await, Value::Null);
    let argument = format!("--settings '{}'", setting("false"));
    assert_eq!(
        opened(setting("auto"), CWD.to_owned(), None, argument).await,
        "false"
    );
    let project = tempfile::tempdir().unwrap();
    let cwd = text(project.path());
    let in_project = |user: String| opened(user, cwd.clone(), None, String::new());
    write(
        project.path().join(".claude").join("settings.json"),
        setting("auto"),
    );
    assert_eq!(in_project(setting("false")).await, "true");
    write(
        project.path().join(".claude").join("settings.local.json"),
        setting("false"),
    );
    assert_eq!(in_project(setting("auto")).await, Value::Null);
    assert_eq!(
        opened("{}".to_owned(), CWD.to_owned(), Some("auto"), String::new()).await,
        "true"
    );

    // POSIX resolves local settings at the repository root; Windows uses cwd.
    let repo = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let git_directory = repo.path().join(".git").join("worktrees").join("wt");
    write(git_directory.join("commondir"), "../..\n");
    write(
        worktree.path().join(".git"),
        format!("gitdir: {}\n", git_directory.display()),
    );
    let nested = repo.path().join("packages").join("app");
    std::fs::create_dir_all(&nested).unwrap();
    let within = |user: String, cwd: &std::path::Path| opened(user, text(cwd), None, String::new());
    let local = repo.path().join(".claude").join("settings.local.json");
    let on_posix = |posix: Value, windows: Value| if cfg!(windows) { windows } else { posix };
    write(local.clone(), setting("auto"));
    assert_eq!(within("{}".to_owned(), repo.path()).await, "true");
    assert_eq!(
        within("{}".to_owned(), worktree.path()).await,
        on_posix(json!("true"), Value::Null)
    );
    write(local, setting("false"));
    assert_eq!(within(setting("auto"), repo.path()).await, Value::Null);
    for cwd in [worktree.path(), nested.as_path()] {
        assert_eq!(
            within(setting("auto"), cwd).await,
            on_posix(Value::Null, json!("true"))
        );
    }
}

// 5177 "drops false bypass switches from --settings before they reach the SDK"
#[tokio::test(start_paused = true)]
async fn drops_false_bypass_switches_from_the_settings_argument() {
    let cwd = tempfile::tempdir().unwrap();
    let open = |settings: Value| {
        let arguments = format!("--settings '{settings}'");
        let cwd = cwd.path().to_owned();
        async move {
            let (harness, started) = start_with(&arguments, &cwd).await;
            started.unwrap();
            harness.options()
        }
    };
    let unrestricted = open(json!({
        "disableAutoMode": false,
        "permissions": {
            "disableBypassPermissionsMode": false, "disableAutoMode": false, "allow": [],
        },
        "env": { "KEPT": "1" },
    }))
    .await;
    assert_eq!(unrestricted["permissionMode"], "bypassPermissions");
    let settings = &unrestricted["settings"];
    assert_eq!(settings.get("disableAutoMode"), None);
    assert_eq!(settings["permissions"], json!({ "allow": [] }));
    assert_eq!(settings["env"]["KEPT"], "1");
    let disabled = json!({
        "disableBypassPermissionsMode": "disable", "disableAutoMode": "disable",
    });
    let restricted = open(json!({ "disableAutoMode": false, "permissions": disabled })).await;
    assert_eq!(restricted["permissionMode"], "default");
    let settings = &restricted["settings"];
    assert_eq!(settings.get("disableAutoMode"), None);
    assert_eq!(settings["permissions"], disabled);
}

// 8998 "streams Claude assistant text deltas before the completed snapshot"
#[tokio::test(start_paused = true)]
async fn streams_text_deltas_before_the_completed_snapshot() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("stream", 1, "Write two paragraphs"))
        .await
        .unwrap();
    let delta = |text: &str| {
        json!({
            "type": "content_block_delta", "index": 0,
            "delta": { "type": "text_delta", "text": text },
        })
    };
    for event in [
        json!({ "type": "message_start", "message": { "id": "text-message" } }),
        json!({
            "type": "content_block_start", "index": 0,
            "content_block": { "type": "text", "text": "" },
        }),
        delta("First paragraph.\n\n"),
        delta("Second paragraph."),
        json!({ "type": "content_block_stop", "index": 0 }),
    ] {
        harness
            .offer(json!({
                "type": "stream_event",
                "event": event,
                "parent_tool_use_id": null,
                "session_id": NATIVE_SESSION,
                "uuid": "stream-frame",
            }))
            .await;
    }
    let whole = "First paragraph.\n\nSecond paragraph.";
    let snapshot = with(
        assistant_frame("text-snapshot", whole),
        json!({ "message": { "id": "text-message" } }),
    );
    harness.offer(snapshot).await;
    harness.offer(result_frame("text-result", "")).await;
    assert_eq!(harness.terminals().len(), 1);
    // The stream's own item carries the reply; the block's snapshot does not repeat it.
    let replies = latest_items(&harness, &["assistant_message"]);
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]["nativeItemRef"]["nativeId"],
        "text-message:text:0"
    );
    assert_eq!(replies[0]["text"], whole);
    assert_eq!(replies[0]["status"], "completed");
}

// 11542 "reports an empty context when /clear resets the conversation"
#[tokio::test(start_paused = true)]
async fn reports_an_empty_context_after_a_clear() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("before", 1, "Continue."))
        .await
        .unwrap();
    let usage =
        json!({ "message": { "usage": { "input_tokens": 166_000, "output_tokens": 100 } } });
    harness
        .offer(with(assistant_frame("before-clear", ""), usage))
        .await;
    harness.finish("before-result").await;
    harness
        .start(harness.turn("clear", 2, "/clear"))
        .await
        .unwrap();
    harness
        .offer(json!({
            "type": "conversation_reset",
            "trigger": "clear",
            "new_conversation_id": "cleared",
            "uuid": "reset",
            "session_id": NATIVE_SESSION,
        }))
        .await;
    harness
        .offer(system_frame("init", "clear-init", json!({})))
        .await;
    harness
        .offer(with(
            result_frame("clear-result", ""),
            json!({ "num_turns": 0, "usage": { "input_tokens": 0, "output_tokens": 0 } }),
        ))
        .await;
    assert_eq!(harness.terminals()[1]["status"], "completed");
    let mut reports = harness.events_of("provider_turn.updated");
    reports.retain(|event| event["providerTurn"]["tokenUsage"].is_object());
    let first = &reports.first().unwrap()["providerTurn"];
    let latest = &reports.last().unwrap()["providerTurn"];
    assert_eq!(latest["runAttemptId"], "clear");
    assert_eq!(latest["tokenUsage"]["usedTokens"], 0);
    assert_eq!(
        latest["tokenUsage"]["maxTokens"],
        first["tokenUsage"]["maxTokens"]
    );
}

// 11983 "shows a hook-dropped Claude prompt once and skips info-level lines"
#[tokio::test(start_paused = true)]
async fn shows_a_hook_dropped_prompt_once() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("dropped", 1, "Deploy to production"))
        .await
        .unwrap();
    let notice = "Prompt dropped by a hook: Deploys are frozen until Monday.";
    harness
        .offer(system_frame(
            "informational",
            "started-line",
            json!({ "content": "Started in the background: agent-1", "level": "info" }),
        ))
        .await;
    harness
        .offer(system_frame(
            "informational",
            "dropped-line",
            json!({ "content": notice, "level": "warning", "prevent_continuation": true }),
        ))
        .await;
    harness
        .offer(with(
            result_frame("dropped-result", notice),
            json!({ "num_turns": 0, "terminal_reason": null }),
        ))
        .await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    let notices = latest_items(&harness, &["system_notice"]);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["message"], notice);
    assert_eq!(notices[0]["status"], "completed");
    assert_eq!(notices[0]["nativeItemRef"]["nativeId"], "dropped-line");
    assert_eq!(latest_items(&harness, &["assistant_message"]).len(), 0);
}

// 17217 "fails a prompt Claude completes without starting a turn for it"
#[tokio::test(start_paused = true)]
async fn fails_a_prompt_claude_completes_without_a_turn() {
    let harness = Harness::new().await;
    harness
        .start(harness.turn("duplicate", 1, "Bump this PR to the latest main."))
        .await
        .unwrap();
    harness.settle().await;
    harness
        .offer(json!({
            "type": "command_lifecycle",
            "command_uuid": harness.offered()[0]["uuid"],
            "state": "completed",
            "uuid": "lifecycle",
            "session_id": NATIVE_SESSION,
        }))
        .await;
    let terminal = harness.terminals()[0].clone();
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "reusable");
    let message = terminal["failure"]["message"].as_str().unwrap();
    assert!(message.contains("never started a turn"), "{message}");
}

// 547 "sends a custom model named like a Claude Code alias to the API unchanged"
#[tokio::test(start_paused = true)]
async fn a_custom_model_keeps_its_name() {
    let harness = Harness::with(Options {
        settings: ClaudeDriverSettings {
            custom_models: json!(["opus"]),
            ..ClaudeDriverSettings::default()
        },
        ..Options::default()
    })
    .await;
    let selection = json!({ "modelSelection": { "model": "opus", "options": [] } });
    let turn = with(harness.turn("alias", 1, "Hi"), selection);
    harness.start(turn).await.unwrap();
    let options = harness.options();
    assert_eq!(options["model"], "opus");
    // Claude Code expands a bare alias to its own model unless this overrides it.
    assert_eq!(
        options["settings"]["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"],
        "opus"
    );
}

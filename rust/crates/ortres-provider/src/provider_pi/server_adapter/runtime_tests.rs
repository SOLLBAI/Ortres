//! The cases of `adapter.test.ts` about threads, selection, forks, rollbacks and snapshots.

use std::path::Path;

use serde_json::{Value, json};

use super::fake_pi::{
    FAKE_SESSION_FILE, FakePi, OpenRuntime, PI_INSTANCE_ID, SESSION_ID, THREAD_ID, TestRuntime,
    Turn, model_selection, open_runtime, open_runtime_with,
};
use super::{PI_PROVIDER, now_iso};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use crate::provider_pi_mcp_extension_source::{
    PI_T3_AGENT_INSTRUCTIONS_COMMAND, PI_T3_SERVICE_TIER_COMMAND,
};

fn at(seconds: i64) -> String {
    iso_from_epoch_ms(seconds * 1000)
}

fn session_message(id: &str, parent_id: Option<&str>, role: &str, seconds: i64) -> Value {
    json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": at(seconds),
        "message": { "role": role, "content": [] },
    })
}

fn turn_one_entries() -> Vec<Value> {
    vec![
        session_message("u1", None, "user", 10),
        session_message("a1", Some("u1"), "assistant", 20),
        session_message("steer1", Some("a1"), "user", 30),
        session_message("a1b", Some("steer1"), "assistant", 40),
    ]
}

fn uncaptured_turn_tree() -> Value {
    let mut entries = turn_one_entries();
    entries.extend([
        session_message("u2", Some("a1b"), "user", 110),
        session_message("a2", Some("u2"), "assistant", 120),
        session_message("steer2", Some("a2"), "user", 130),
        session_message("a2b", Some("steer2"), "assistant", 140),
    ]);
    json!({ "entries": entries, "leafId": "a2b" })
}

fn native_ref(native_id: &str, strength: &str) -> Value {
    json!({ "driver": PI_PROVIDER, "nativeId": native_id, "strength": strength })
}

fn provider_turn(thread: &Value, ordinal: u64, native_turn_ref: Value) -> Value {
    json!({
        "id": format!("turn-{ordinal}"),
        "providerThreadId": thread["id"],
        "nodeId": format!("node-{ordinal}"),
        "runAttemptId": null,
        "nativeTurnRef": native_turn_ref,
        "ordinal": ordinal,
        "status": "completed",
        "startedAt": null,
        "completedAt": null,
    })
}

fn uncaptured_turns(thread: &Value, started_at: i64, completed_at: i64) -> Vec<Value> {
    let mut first = provider_turn(thread, 1, native_ref("u1", "strong"));
    first["startedAt"] = json!(at(0));
    first["completedAt"] = json!(at(50));
    let mut second = provider_turn(thread, 2, native_ref("synthetic-2", "weak"));
    second["status"] = json!("cancelled");
    second["startedAt"] = json!(at(started_at));
    second["completedAt"] = json!(at(completed_at));
    vec![first, second]
}

fn with_native_thread(thread: &Value, native_id: &str) -> Value {
    let mut thread = thread.clone();
    thread["nativeThreadRef"] = native_ref(native_id, "strong");
    thread
}

fn native_id(thread: &Value) -> &str {
    thread["nativeThreadRef"]["nativeId"].as_str().unwrap()
}

fn argument_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == flag)?;
    args.get(index + 1).map(String::as_str)
}

fn forked_entries(fake: &FakePi) -> Vec<String> {
    let requests = fake.all_requests();
    let forks = requests.iter().filter(|request| request["type"] == "fork");
    forks
        .map(|request| request["entryId"].as_str().unwrap().to_owned())
        .collect()
}

fn last_switch(fake: &FakePi) -> Option<String> {
    let requests = fake.all_requests();
    let switch = requests
        .iter()
        .rfind(|request| request["type"] == "switch_session")?;
    switch["sessionPath"].as_str().map(str::to_owned)
}

fn messages_starting_with(fake: &FakePi, prefix: &str) -> Vec<String> {
    let requests = fake.all_requests();
    let messages = requests
        .iter()
        .filter_map(|request| request["message"].as_str());
    messages
        .filter(|message| message.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

fn selection(model: &str, options: &[(&str, &str)]) -> ModelSelection {
    let options = options.iter().map(|(id, value)| ProviderOptionSelection {
        id: (*id).to_owned(),
        value: OptionValue::String((*value).to_owned()),
    });
    ModelSelection {
        options: Some(options.collect()),
        ..model_selection(model)
    }
}

fn selected(text: &str, selection: ModelSelection, run_ordinal: u64) -> Turn {
    Turn {
        text: text.to_owned(),
        selection,
        run_ordinal,
        ..Turn::default()
    }
}

/// Lets the turn's own prompt run and settle, past the commands sent before it.
async fn finish_turn(fake: &FakePi, pi: &mut TestRuntime) {
    loop {
        let prompt = fake.take_request("prompt").await;
        if !prompt["message"].as_str().unwrap().starts_with('/') {
            break;
        }
    }
    fake.finish_run();
    pi.take_type("turn.terminal").await;
}

async fn roll_back_to_first(
    pi: &TestRuntime,
    thread: &Value,
    turns: Vec<Value>,
) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
    let input = ProviderAdapterV2RollbackThreadInput {
        provider_thread: thread.clone(),
        target: ProviderAdapterV2RollbackTarget::ProviderTurn {
            checkpoint_id: "checkpoint-1".to_owned(),
            app_run_ordinal: 1,
            provider_turn: turns[0].clone(),
            message: None,
        },
        provider_thread_turns: turns,
    };
    pi.runtime.rollback_thread(input).await
}

async fn fork_at_first(
    pi: &TestRuntime,
    source: &Value,
    turns: Vec<Value>,
) -> Result<Value, ProviderAdapterV2Error> {
    let input = ProviderAdapterV2ForkThreadInput {
        source_provider_thread: source.clone(),
        provider_turn_id: turns[0]["id"].as_str().map(str::to_owned),
        source_provider_turns: Some(turns),
        target_thread_id: "fork-target".to_owned(),
        owner_node_id: None,
        model_selection: None,
        runtime_policy: None,
    };
    pi.runtime.fork_thread(input).await
}

async fn open_with_fork(fake: &std::sync::Arc<FakePi>) -> (TestRuntime, std::sync::Arc<FakePi>) {
    let fork_fake = FakePi::start().await;
    let open = OpenRuntime {
        fork_fake: Some(fork_fake.clone()),
        ..OpenRuntime::default()
    };
    (open_runtime_with(fake, open).await, fork_fake)
}

#[tokio::test]
async fn rejects_a_resume_while_a_turn_is_active() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    pi.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    let error = pi.resume(&thread).await.unwrap_err();
    let ProviderAdapterV2Error::ResumeThread {
        cause: Some(cause), ..
    } = error
    else {
        panic!("expected a refused resume with its cause");
    };
    let message = cause["message"].as_str().unwrap_or_default();
    assert!(message.contains("while a turn is active"), "{message}");
}

#[tokio::test]
async fn forks_a_resumed_session_recorded_in_another_cwd_into_the_runtime_cwd() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_string_lossy().into_owned();
    let fork_file = "/fake/forked-into-worktree.jsonl";
    let fake = FakePi::start().await;
    let fork_fake = FakePi::start().await;
    let open = OpenRuntime {
        cwd: Some(cwd.clone()),
        fork_fake: Some(fork_fake.clone()),
        ..OpenRuntime::default()
    };
    let pi = open_runtime_with(&fake, open).await;
    let thread = pi.ensure_thread().await;
    let session_at = |name: &str, session_cwd: &str| {
        let file = folder.path().join(name);
        let header = json!({ "type": "session", "version": 3, "id": "s", "cwd": session_cwd });
        std::fs::write(&file, format!("{header}\n{{}}\n")).unwrap();
        with_native_thread(&thread, &file.to_string_lossy())
    };

    let same_cwd = session_at("same.jsonl", &cwd);
    pi.resume(&same_cwd).await.unwrap();
    assert_eq!(last_switch(&fake).as_deref(), Some(native_id(&same_cwd)));
    assert_eq!(fork_fake.count_requests("get_state"), 0);

    let other_cwd = session_at("other.jsonl", &format!("{cwd}-original-checkout"));
    fork_fake.queue_state(json!({ "sessionFile": fork_file }));
    fake.queue_state(json!({ "sessionFile": FAKE_SESSION_FILE }));
    fake.queue_state(json!({ "sessionFile": fork_file }));
    let resumed = pi.resume(&other_cwd).await.unwrap();
    let args = fork_fake.last_spawn().args;
    assert_eq!(argument_after(&args, "--fork"), Some(native_id(&other_cwd)));
    assert_eq!(last_switch(&fake).as_deref(), Some(fork_file));
    assert_eq!(native_id(&resumed), fork_file);

    // A cold start may attach only a session recorded in this cwd; others take the fork above.
    for (cold_thread, attached) in [(&same_cwd, true), (&other_cwd, false)] {
        let cold_fake = FakePi::start().await;
        let open = OpenRuntime {
            cwd: Some(cwd.clone()),
            initial_native_thread_id: Some(native_id(cold_thread).to_owned()),
            ..OpenRuntime::default()
        };
        let _cold = open_runtime_with(&cold_fake, open).await;
        let args = cold_fake.last_spawn().args;
        let expected = attached.then(|| native_id(cold_thread));
        assert_eq!(argument_after(&args, "--session"), expected);
    }
}

#[tokio::test]
async fn creates_a_distinct_native_session_after_a_failed_resume() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
    fake.veto_next_switch();
    assert!(pi.resume(&thread).await.is_err());
    let mut unbound = thread.clone();
    unbound["nativeThreadRef"] = Value::Null;
    let mut input = pi.ensure_input();
    input.existing_provider_thread = Some(unbound);
    let replacement = pi.runtime.ensure_thread(input).await.unwrap();
    assert_eq!(replacement["id"], thread["id"]);
    assert_ne!(native_id(&replacement), native_id(&thread));
    assert_eq!(fake.count_requests("new_session"), 1);
    pi.start_turn(&replacement, Turn::default()).await;
    fake.take_request("prompt").await;
}

#[tokio::test]
async fn rejects_an_invalid_replacement() {
    for veto in [true, false] {
        let fake = FakePi::start().await;
        let pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        if veto {
            fake.veto_next_new_session();
        } else {
            fake.queue_state(json!({ "sessionFile": FAKE_SESSION_FILE }));
        }
        let mut unbound = thread.clone();
        unbound["nativeThreadRef"] = Value::Null;
        let mut input = pi.ensure_input();
        input.existing_provider_thread = Some(unbound);
        let error = pi.runtime.ensure_thread(input).await.unwrap_err();
        assert_eq!(error.tag(), "ProviderAdapterEnsureThreadError");
        assert!(pi.try_start_turn(&thread, Turn::default()).await.is_err());
        assert_eq!(fake.count_requests("prompt"), 0);
    }
}

#[tokio::test]
async fn names_why_a_thread_could_not_be_registered() {
    for (refusal, expected) in [
        ("active", "while a turn is active"),
        ("switch", "cancelled the session switch"),
        ("new session", "cancelled"),
        ("same identity", "distinct session"),
    ] {
        let fake = FakePi::start().await;
        let pi = open_runtime(&fake).await;
        let mut thread = pi.ensure_thread().await;
        match refusal {
            "active" => {
                pi.start_turn(&thread, Turn::default()).await;
                fake.take_request("prompt").await;
            }
            "switch" => {
                fake.queue_state(json!({ "sessionFile": "/fake/other-session.jsonl" }));
                fake.veto_next_switch();
            }
            _ => {
                thread["nativeThreadRef"] = Value::Null;
                if refusal == "new session" {
                    fake.veto_next_new_session();
                } else {
                    fake.queue_state(json!({ "sessionFile": FAKE_SESSION_FILE }));
                }
            }
        }
        let mut input = pi.ensure_input();
        input.existing_provider_thread = Some(thread);
        let error = pi.runtime.ensure_thread(input).await.unwrap_err();
        let ProviderAdapterV2Error::EnsureThread {
            cause: Some(cause), ..
        } = error
        else {
            panic!("{refusal}: Pi registered the thread or failed otherwise");
        };
        assert_eq!(cause["_tag"], "ProviderAdapterProtocolError", "{refusal}");
        let message = cause["message"].as_str().unwrap_or_default();
        assert!(message.contains(expected), "{refusal}: {message}");
    }
}

#[tokio::test]
async fn the_runtime_shows_its_live_provider_session() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    assert_eq!(pi.runtime.provider_session()["status"], "ready");
    pi.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    assert_eq!(pi.runtime.provider_session()["status"], "running");
}

#[tokio::test]
async fn adopts_the_runs_provider_thread_identity_instead_of_minting_a_second_row() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let now = now_iso();
    let placeholder = json!({
        "id": "thread:provider:pi:native-thread:pending:run:thread-pi-test:1",
        "driver": PI_PROVIDER,
        "providerInstanceId": PI_INSTANCE_ID,
        "providerSessionId": SESSION_ID,
        "appThreadId": THREAD_ID,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "not_loaded",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 1,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": now,
        "updatedAt": now,
    });
    let mut input = pi.ensure_input();
    input.existing_provider_thread = Some(placeholder.clone());
    let thread = pi.runtime.ensure_thread(input).await.unwrap();
    assert_eq!(thread["id"], placeholder["id"]);
    assert_eq!(native_id(&thread), FAKE_SESSION_FILE);
    assert_eq!(fake.count_requests("new_session"), 0);
    let updated = pi.take_type("provider_thread.updated").await;
    assert_eq!(updated["providerThread"]["id"], placeholder["id"]);
}

#[tokio::test]
async fn selects_the_provider_and_id_pi_reported_when_either_contains_a_slash() {
    let hub = "hub=https://hub.example:8318/v1";
    let auto = json!({ "provider": "openrouter", "id": "openrouter/auto" });
    let fake = FakePi::start().await;
    fake.queue_models(vec![auto.clone()]);
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;

    let first = model_selection("openrouter/openrouter/auto");
    pi.start_turn(&thread, selected("First", first, 1)).await;
    let request = fake.take_request("set_model").await;
    assert_eq!(request["provider"], "openrouter");
    assert_eq!(request["modelId"], "openrouter/auto");
    finish_turn(&fake, &mut pi).await;

    // A provider registered after the session started, e.g. by an extension reload.
    fake.queue_models(vec![
        auto,
        json!({ "provider": hub, "id": "claude-haiku-4-5" }),
    ]);
    let second = model_selection(&format!("{hub}/claude-haiku-4-5"));
    pi.start_turn(&thread, selected("Second", second, 2)).await;
    let request = fake.take_request("set_model").await;
    assert_eq!(request["provider"], hub);
    assert_eq!(request["modelId"], "claude-haiku-4-5");
}

#[tokio::test]
async fn preserves_explicit_thinking_when_switching_models_in_the_same_runtime() {
    for target_model in ["anthropic/model-b", "default"] {
        let fake = FakePi::start().await;
        fake.queue_state(json!({
            "model": { "provider": "anthropic", "id": "model-b" },
            "thinkingLevel": "high",
            "sessionFile": FAKE_SESSION_FILE,
        }));
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        let thinking = [("thinking", "high")];
        let first = selection("anthropic/model-a", &thinking);
        pi.start_turn(&thread, selected("First", first, 1)).await;
        finish_turn(&fake, &mut pi).await;
        let second = selection(target_model, &thinking);
        pi.start_turn(&thread, selected("Second", second, 2)).await;
        fake.take_request("prompt").await;
        assert_eq!(fake.prompt_thinking_levels(), ["high", "high"]);
    }
}

#[tokio::test]
async fn applies_the_selected_service_tier_without_changing_thinking() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    let turns = [
        ("Fast", Some("priority")),
        ("Still fast", Some("priority")),
        ("Ultrafast", Some("ultrafast")),
        ("Standard", Some("default")),
        ("Unset", None),
    ];
    for (index, (text, tier)) in turns.into_iter().enumerate() {
        match text {
            "Still fast" => fake.reload_extensions(None),
            "Standard" => fake.omit_prompt_disposition(),
            _ => {}
        }
        let mut options = vec![("thinking", "high")];
        options.extend(tier.map(|tier| ("serviceTier", tier)));
        let selection = selection("columbia-codex/gpt-6.1-sol", &options);
        let turn = selected(text, selection, index as u64 + 1);
        pi.start_turn(&thread, turn).await;
        finish_turn(&fake, &mut pi).await;
    }
    let tiers = fake.prompt_service_tiers();
    let tiers: Vec<_> = tiers.iter().map(Option::as_deref).collect();
    assert_eq!(
        tiers,
        [
            Some("priority"),
            Some("priority"),
            Some("ultrafast"),
            None,
            None
        ]
    );
    assert_eq!(fake.prompt_thinking_levels(), ["high"; 5]);
    let command = format!("/{PI_T3_SERVICE_TIER_COMMAND}");
    assert_eq!(
        messages_starting_with(&fake, &command),
        [
            format!("{command} priority"),
            format!("{command} priority"),
            format!("{command} ultrafast"),
            command,
        ]
    );
}

fn context(key: &str, text: &str, trusted: Option<bool>) -> ProviderAdapterV2AppContextEntry {
    ProviderAdapterV2AppContextEntry {
        key: key.to_owned(),
        text: text.to_owned(),
        trusted,
    }
}

#[tokio::test]
async fn applies_the_agent_profile_through_the_extension_before_each_turns_prompt() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    let profile = vec![
        context(
            "agent_profile",
            "Only flag real bugs.\nNo nits.",
            Some(true),
        ),
        context("mcp_app_item-1", "Pressed: blue", None),
    ];
    for ordinal in 1..=4 {
        let turn = Turn {
            app_context: (ordinal <= 2).then(|| profile.clone()),
            ..selected(
                &format!("Turn {ordinal}"),
                model_selection("default"),
                ordinal,
            )
        };
        pi.start_turn(&thread, turn).await;
        finish_turn(&fake, &mut pi).await;
    }
    let command = format!("/{PI_T3_AGENT_INSTRUCTIONS_COMMAND}");
    let set = format!(
        "{command} {}",
        json!("<agent_profile>Only flag real bugs.\nNo nits.</agent_profile>")
    );
    assert_eq!(
        messages_starting_with(&fake, &command),
        [set.clone(), set, command]
    );
    let requests = fake.all_requests();
    let prompts: Vec<_> = requests
        .iter()
        .filter(|request| request["type"] == "prompt")
        .filter_map(|request| request["message"].as_str())
        .filter(|message| !message.starts_with('/'))
        .collect();
    assert_eq!(prompts, ["Turn 1", "Turn 2", "Turn 3", "Turn 4"]);
    assert!(!json!(requests).to_string().contains("Pressed: blue"));
}

#[tokio::test]
async fn fails_the_turn_when_pi_takes_the_agent_profile_command_as_a_prompt() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    fake.drop_agent_instructions_command();
    let turn = Turn {
        text: "Turn 1".to_owned(),
        app_context: Some(vec![context(
            "agent_profile",
            "Only flag real bugs.",
            Some(true),
        )]),
        ..Turn::default()
    };
    let error = pi.try_start_turn(&thread, turn).await.unwrap_err();
    let cause = error.to_cause().to_string();
    assert!(cause.contains("did not apply the agent profile"), "{cause}");
    assert!(
        messages_starting_with(&fake, "Turn 1").is_empty(),
        "the user's prompt is not stacked on the stray one"
    );
}

#[tokio::test]
async fn tracks_the_session_file_a_user_extension_switches_to_during_a_turn() {
    let child_file = "/fake/extension-child.jsonl";
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    assert_eq!(native_id(&thread), FAKE_SESSION_FILE);

    // An extension command such as /handoff calls ctx.newSession(); later prompts go to its file.
    pi.start_turn(&thread, Turn::text("/handoff")).await;
    fake.take_request("prompt").await;
    fake.reload_extensions(Some(child_file));
    fake.acknowledge_prompt();
    pi.take_type("turn.terminal").await;

    let turn = selected("prompt B", model_selection("default"), 2);
    pi.start_turn(&thread, turn).await;
    fake.take_request("prompt").await;
    fake.finish_run();
    let completed = pi
        .take_event(|event| {
            event["type"] == "provider_turn.updated"
                && event["providerTurn"]["status"] == "completed"
        })
        .await;
    assert_eq!(native_id(&completed["providerTurn"]), child_file);
    // The persisted ref is what a later resume passes to switch_session.
    let idle = take_idle_thread(&mut pi).await;
    assert_eq!(native_id(&idle), child_file);
    pi.take_type("turn.terminal").await;
}

async fn take_idle_thread(pi: &mut TestRuntime) -> Value {
    pi.take_event(|event| {
        event["type"] == "provider_thread.updated" && event["providerThread"]["status"] == "idle"
    })
    .await["providerThread"]
        .take()
}

#[tokio::test]
async fn keeps_the_extensions_session_file_when_its_handoff_turn_is_stopped() {
    for restart in [false, true] {
        let child_file = "/fake/extension-child.jsonl";
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        pi.start_turn(&thread, Turn::text("/handoff")).await;
        fake.take_request("prompt").await;
        let turn_id = pi.running_turn_id().await;
        fake.reload_extensions(Some(child_file));
        fake.set_streaming(true);
        fake.acknowledge_prompt();
        fake.emit(json!({ "type": "agent_start" }));
        pi.interrupt(&thread, &turn_id, restart).await;
        if !restart {
            fake.set_streaming(false);
            fake.emit(json!({ "type": "agent_settled", "aborted": true }));
        }
        let idle = take_idle_thread(&mut pi).await;
        assert_eq!(pi.terminal_status().await, "interrupted");
        assert_eq!(native_id(&idle), child_file);
    }
}

#[tokio::test]
async fn resets_applied_thinking_when_returning_to_pi_default() {
    for (fails_first, returns_to_previous) in [(false, false), (true, false), (true, true)] {
        let fake = FakePi::start().await;
        fake.queue_state(json!({
            "model": { "provider": "xai", "id": "grok-4.6" },
            "thinkingLevel": "medium",
            "sessionFile": FAKE_SESSION_FILE,
            "sessionId": "abc",
        }));
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        let previous = || selection("anthropic/model-a", &[("thinking", "high")]);

        pi.start_turn(&thread, selected("Hello pi", previous(), 1))
            .await;
        let model_request = fake.take_request("set_model").await;
        assert_eq!(model_request["provider"], "anthropic");
        assert_eq!(model_request["modelId"], "model-a");
        let level_request = fake.take_request("set_thinking_level").await;
        assert_eq!(level_request["level"], "high");
        finish_turn(&fake, &mut pi).await;

        if fails_first {
            fake.fail_next_thinking();
            let result = pi.try_start_turn(&thread, Turn::ordinal(2)).await;
            assert!(result.is_err());
            fake.take_request("set_model").await;
            fake.take_request("set_thinking_level").await;
        }

        let next = if returns_to_previous {
            previous()
        } else {
            model_selection("default")
        };
        pi.start_turn(&thread, selected("Hello pi", next, 2)).await;
        fake.take_request("prompt").await;
        let (level, provider, model) = if returns_to_previous {
            ("high", "anthropic", "model-a")
        } else {
            ("medium", "xai", "grok-4.6")
        };
        assert_eq!(fake.prompt_thinking_levels(), ["high", level]);
        assert_eq!(
            fake.prompt_models(),
            [
                "anthropic/model-a".to_owned(),
                format!("{provider}/{model}")
            ]
        );
        let requests = fake.all_requests();
        let last = |kind: &str| requests.iter().rfind(|request| request["type"] == kind);
        let replayed_model = last("set_model").unwrap();
        assert_eq!(replayed_model["provider"], provider);
        assert_eq!(replayed_model["modelId"], model);
        assert_eq!(last("set_thinking_level").unwrap()["level"], level);
    }
}

#[tokio::test]
async fn natively_forks_into_an_independent_session() {
    // The latest turn; a historical turn; one after a session switch; the last turn before a
    // switch to a fresh session.
    for (historical, moved, split) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let fork_file = "/fake/forked.jsonl";
        let fresh_file = "/fake/new-session.jsonl";
        let fake = FakePi::start().await;
        let (mut pi, fork_fake) = open_with_fork(&fake).await;
        let source = pi.ensure_thread().await;
        let turn = |ordinal: u64| {
            let native = native_ref(&format!("u{ordinal}"), "strong");
            let mut turn = provider_turn(&source, ordinal, native);
            if split && ordinal == 2 {
                turn["nativeThreadRef"] = native_ref(fresh_file, "strong");
            } else if moved {
                turn["nativeThreadRef"] = source["nativeThreadRef"].clone();
            }
            turn
        };
        pi.start_turn(&source, Turn::model("anthropic/claude-sonnet"))
            .await;
        fake.take_request("prompt").await;
        fake.work_and_settle();
        pi.take_type("turn.terminal").await;
        fork_fake.queue_state(json!({ "sessionFile": fork_file }));
        fake.queue_state(json!({ "sessionFile": FAKE_SESSION_FILE }));
        fake.queue_state(json!({ "sessionFile": fork_file }));
        let fork_source = if moved {
            with_native_thread(&source, fresh_file)
        } else {
            source.clone()
        };
        let turns = if historical {
            vec![turn(1), turn(2)]
        } else {
            vec![turn(1)]
        };
        let forked = fork_at_first(&pi, &fork_source, turns).await.unwrap();
        assert_eq!(forked["appThreadId"], "fork-target");
        assert_eq!(native_id(&forked), fork_file);
        assert_ne!(forked["id"], source["id"]);
        let args = fork_fake.last_spawn().args;
        assert_eq!(argument_after(&args, "--fork"), Some(FAKE_SESSION_FILE));
        for flag in ["--no-extensions", "--no-tools", "--offline"] {
            assert!(args.iter().any(|arg| arg == flag), "{flag}");
        }
        assert!(!args.iter().any(|arg| arg == "--no-session"));
        let expected: &[&str] = if historical && !split { &["u2"] } else { &[] };
        assert_eq!(forked_entries(&fork_fake), expected);
        assert_eq!(fake.count_requests("fork"), 0);
        assert_eq!(fake.count_requests("clone"), 0);

        let mut adopted = forked.clone();
        adopted["id"] = json!("pending-fork-row");
        pi.thread_id = "fork-target".to_owned();
        let turn = Turn {
            text: "Continue".to_owned(),
            ..Turn::model("anthropic/claude-sonnet")
        };
        pi.start_turn(&adopted, turn).await;
        fake.take_request("prompt").await;
        assert_eq!(fake.count_requests("set_model"), 2);
        fake.work_and_settle();
        let updated = pi
            .take_event(|event| {
                event["type"] == "provider_thread.updated"
                    && event["providerThread"]["appThreadId"] == "fork-target"
            })
            .await;
        assert_eq!(updated["providerThread"]["id"], adopted["id"]);
        pi.take_type("turn.terminal").await;
        pi.resume(&adopted).await.unwrap();
        assert_eq!(last_switch(&fake).as_deref(), Some(fork_file));
    }
}

fn write_session(file: &Path, entries: &[Value]) {
    let mut lines = json!({ "type": "session", "version": 3 }).to_string() + "\n";
    for entry in entries {
        lines += &format!("{entry}\n");
    }
    std::fs::write(file, lines).unwrap();
}

#[tokio::test]
async fn recovers_a_historical_fork_recorded_before_turns_stored_the_session_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
    let tree = uncaptured_turn_tree();
    write_session(
        &folder.path().join("original.jsonl"),
        tree["entries"].as_array().unwrap(),
    );
    write_session(
        &folder.path().join("unrelated.jsonl"),
        &[
            session_message("u1", None, "user", 10),
            session_message("u2", None, "user", 110),
        ],
    );
    write_session(
        &folder.path().join("current.jsonl"),
        &[session_message("new", None, "user", 120)],
    );

    let fake = FakePi::start().await;
    let (pi, fork_fake) = open_with_fork(&fake).await;
    let source = pi.ensure_thread().await;
    let fork_file = path("forked.jsonl");
    fork_fake.fail_next_fork();
    fork_fake.queue_state(json!({ "sessionFile": fork_file }));
    fake.queue_state(json!({ "sessionFile": fork_file }));
    let mut turns = uncaptured_turns(&source, 100, 145);
    turns[1]["nativeTurnRef"] = native_ref("u2", "strong");
    let source = with_native_thread(&source, &path("current.jsonl"));
    let forked = fork_at_first(&pi, &source, turns).await.unwrap();
    let args = fork_fake.last_spawn().args;
    let original = path("original.jsonl");
    assert_eq!(argument_after(&args, "--fork"), Some(original.as_str()));
    assert_eq!(native_id(&forked), fork_file);
}

#[tokio::test]
async fn natively_forks_before_a_turn_whose_start_entry_was_never_captured() {
    let fork_file = "/fake/forked.jsonl";
    let fake = FakePi::start().await;
    let (pi, fork_fake) = open_with_fork(&fake).await;
    let source = pi.ensure_thread().await;

    // A later prompt cannot stand in for a cancelled turn that ended before it landed.
    fork_fake.queue_entries(uncaptured_turn_tree());
    let unresolved = fork_at_first(&pi, &source, uncaptured_turns(&source, 60, 100)).await;
    assert!(forked_entries(&fork_fake).is_empty());
    assert!(unresolved.is_err());

    fork_fake.queue_entries(uncaptured_turn_tree());
    fork_fake.queue_state(json!({ "sessionFile": fork_file }));
    fake.queue_state(json!({ "sessionFile": fork_file }));
    let forked = fork_at_first(&pi, &source, uncaptured_turns(&source, 100, 200)).await;
    assert_eq!(native_id(&forked.unwrap()), fork_file);
    assert_eq!(forked_entries(&fork_fake), ["u2"]);
    assert_eq!(fake.count_requests("fork"), 0);
}

#[tokio::test]
async fn natively_forks_before_a_running_turn_whose_start_entry_was_not_captured_yet() {
    let fork_file = "/fake/forked.jsonl";
    let fake = FakePi::start().await;
    let (pi, fork_fake) = open_with_fork(&fake).await;
    let source = pi.ensure_thread().await;
    // Turn 2 is still in flight, so it has no end to bound the session-tree search.
    let mut turns = uncaptured_turns(&source, 100, 200);
    turns[1]["status"] = json!("running");
    turns[1]["completedAt"] = Value::Null;
    fork_fake.queue_entries(uncaptured_turn_tree());
    fork_fake.queue_state(json!({ "sessionFile": fork_file }));
    fake.queue_state(json!({ "sessionFile": fork_file }));
    let forked = fork_at_first(&pi, &source, turns).await.unwrap();
    assert_eq!(native_id(&forked), fork_file);
    // Pi keeps only the fork entry's ancestors, so u2 (not steer2) drops all of turn 2.
    assert_eq!(forked_entries(&fork_fake), ["u2"]);
}

#[tokio::test]
async fn rolls_back_past_turns_that_left_nothing_in_the_session_tree() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    let first = provider_turn(&thread, 1, native_ref("u1", "strong"));
    let second = provider_turn(&thread, 2, Value::Null);
    let third = provider_turn(&thread, 3, native_ref("u3", "strong"));
    let turns = vec![first.clone(), second.clone()];
    roll_back_to_first(&pi, &thread, turns).await.unwrap();
    assert!(forked_entries(&fake).is_empty());
    roll_back_to_first(&pi, &thread, vec![first, second, third])
        .await
        .unwrap();
    assert_eq!(forked_entries(&fake), ["u3"]);
}

#[tokio::test]
async fn rolls_back_past_a_turn_whose_start_entry_was_never_captured() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;

    fake.queue_entries(uncaptured_turn_tree());
    let unresolved = roll_back_to_first(&pi, &thread, uncaptured_turns(&thread, 60, 100)).await;
    assert!(forked_entries(&fake).is_empty());
    assert!(unresolved.is_err());

    fake.queue_entries(json!({ "entries": turn_one_entries(), "leafId": "a1b" }));
    let missing = roll_back_to_first(&pi, &thread, uncaptured_turns(&thread, 150, 200)).await;
    assert!(forked_entries(&fake).is_empty());
    assert!(missing.is_err());

    // An adopted wake precedes its T3 turn, but follows turn 1 and its steer.
    fake.queue_entries(uncaptured_turn_tree());
    roll_back_to_first(&pi, &thread, uncaptured_turns(&thread, 150, 200))
        .await
        .unwrap();
    assert_eq!(forked_entries(&fake), ["u2"]);
}

#[tokio::test]
async fn preserves_inherited_history_when_rolling_back_an_uncaptured_first_turn() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let mut thread = pi.ensure_thread().await;
    thread["createdAt"] = json!(at(50));
    let mut entries = turn_one_entries();
    entries.extend([
        session_message("u2", Some("a1b"), "user", 100),
        session_message("a2", Some("u2"), "assistant", 120),
        session_message("u3", Some("a2"), "user", 160),
        session_message("a3", Some("u3"), "assistant", 180),
    ]);
    // The adopted wake precedes T3's first turn; its steer must be discarded with it.
    for (started_at, expected) in [(150, vec!["u2"]), (100, vec!["u2", "u2"])] {
        fake.queue_entries(json!({ "entries": entries, "leafId": "a3" }));
        let mut turn = uncaptured_turns(&thread, started_at, 200).remove(1);
        turn["ordinal"] = json!(1);
        let input = ProviderAdapterV2RollbackThreadInput {
            provider_thread: thread.clone(),
            target: ProviderAdapterV2RollbackTarget::ThreadStart {
                checkpoint_id: "checkpoint-start".to_owned(),
                app_run_ordinal: 0,
            },
            provider_thread_turns: vec![turn],
        };
        pi.runtime.rollback_thread(input).await.unwrap();
        assert_eq!(forked_entries(&fake), expected);
    }
}

#[tokio::test]
async fn rolls_back_a_persisted_thread_on_a_fresh_runtime_after_its_session_was_released() {
    let previous_fake = FakePi::start().await;
    let previous = open_runtime(&previous_fake).await;
    let thread = previous.ensure_thread().await;
    let session_file = native_id(&thread);
    let turns = vec![
        provider_turn(&thread, 1, native_ref("u1", "strong")),
        provider_turn(&thread, 2, native_ref("u2", "strong")),
    ];

    // Rollback opens the session the way CheckpointRollbackService does, without resumeThread.
    let fake = FakePi::start().await;
    let open = OpenRuntime {
        initial_native_thread_id: Some(session_file.to_owned()),
        ..OpenRuntime::default()
    };
    let pi = open_runtime_with(&fake, open).await;
    fake.queue_state(json!({ "sessionFile": session_file }));
    fake.queue_state(json!({ "sessionFile": "/fake/rolled-back-session.jsonl" }));
    let snapshot = roll_back_to_first(&pi, &thread, turns).await.unwrap();
    let args = fake.last_spawn().args;
    assert_eq!(argument_after(&args, "--session"), Some(session_file));
    assert_eq!(fake.count_requests("switch_session"), 0);
    assert_eq!(forked_entries(&fake), ["u2"]);
    assert_eq!(
        native_id(&snapshot.provider_thread),
        "/fake/rolled-back-session.jsonl"
    );
}

async fn read_snapshot(pi: &TestRuntime, thread: &Value) -> ProviderAdapterV2ThreadSnapshot {
    let input = ProviderAdapterV2ReadThreadSnapshotInput {
        provider_thread: thread.clone(),
    };
    pi.runtime.read_thread_snapshot(input).await.unwrap()
}

#[tokio::test]
async fn reads_a_thread_snapshot_from_pis_active_branch() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    fake.queue_messages(json!({
        "messages": [
            { "role": "user", "content": "hello pi", "timestamp": 1_700_000_000_000_i64 },
            {
                "role": "assistant",
                "content": [{ "type": "text", "text": "hello back" }],
                "timestamp": 1_700_000_001_000_i64,
            },
            { "role": "toolResult", "content": [] },
        ],
    }));
    let snapshot = read_snapshot(&pi, &thread).await;
    let messages: Vec<_> = snapshot
        .messages
        .iter()
        .map(|message| (message["role"].clone(), message["text"].clone()))
        .collect();
    assert_eq!(
        messages,
        [
            (json!("user"), json!("hello pi")),
            (json!("assistant"), json!("hello back")),
        ]
    );
}

#[tokio::test]
async fn keeps_snapshot_message_identities_distinct_across_native_sessions() {
    let messages = json!({
        "messages": [
            { "role": "user", "content": "same text", "timestamp": 1_700_000_000_000_i64 },
        ],
    });
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let first = pi.ensure_thread().await;
    fake.queue_messages(messages.clone());
    let before = read_snapshot(&pi, &first).await;
    let other_file = "/fake/another-session.jsonl";
    fake.queue_state(json!({ "sessionFile": other_file }));
    let mut input = pi.ensure_input();
    input.thread_id = "second-thread".to_owned();
    input.existing_provider_thread = Some(with_native_thread(&first, other_file));
    let second = pi.runtime.ensure_thread(input).await.unwrap();
    fake.queue_messages(messages);
    let after = read_snapshot(&pi, &second).await;
    assert_ne!(before.messages[0]["id"], after.messages[0]["id"]);
}

#[tokio::test]
async fn rejects_a_nonpersistent_session_uuid_instead_of_treating_it_as_a_resumable_path() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    fake.queue_state(json!({ "sessionFile": null }));
    let result = pi.runtime.ensure_thread(pi.ensure_input()).await;
    assert!(result.is_err());
}

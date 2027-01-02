//! Steering, speed changes, compaction, and the adapter as the orchestrator holds it.

use std::sync::Arc;

use futures::StreamExt as _;
use ortres_provider::codex_developer_instructions::T3CodeToolAvailability;
use ortres_provider::provider_adapter_input::ProviderAdapterV2SteerInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2UnloadThreadInput,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::params::{CodexTurnStartInput, build_codex_turn_start_params};
use super::super::session::runtime::CodexSessionRuntime;
use super::harness::{
    Entry, Harness, Setup, ensure_input, exchange, expect, model_selection, notify, preamble,
    replay_turn, runtime_policy, turn_completed, turn_input, turn_items,
};
use super::thread_tests::mcp_session;

const THREAD: &str = "steer-thread";
const TURN: &str = "steer-turn";
const PROMPT: &str = "Work.";

fn steer_frames(id: u64, input: &[&str]) -> [Entry; 2] {
    let input: Vec<Value> = input
        .iter()
        .map(|text| json!({ "type": "text", "text": text }))
        .collect();
    exchange(
        id,
        "turn/steer",
        json!({ "threadId": THREAD, "expectedTurnId": TURN, "input": input }),
        json!({ "result": { "turnId": TURN } }),
    )
}

fn tier_frames(id: u64, tier: &str, answer: Value) -> [Entry; 2] {
    exchange(
        id,
        "thread/settings/update",
        json!({ "threadId": THREAD, "serviceTier": tier }),
        answer,
    )
}

fn steer(harness: &Harness, text: &str) -> ProviderAdapterV2SteerInput {
    let turn = harness.turn("steer-attempt", text);
    ProviderAdapterV2SteerInput {
        thread_id: turn.thread_id,
        run_id: turn.run_id,
        provider_thread: turn.provider_thread,
        provider_turn_id: derive::provider_turn("codex", TURN),
        message: turn.message,
        model_selection: None,
        app_context: None,
    }
}

fn with_tier(tier: &str) -> ortres_provider::provider_options::ModelSelection {
    serde_json::from_value(json!({
        "instanceId": "codex",
        "model": "gpt-5.4",
        "options": [{ "id": "serviceTier", "value": tier }],
    }))
    .unwrap()
}

// CodexAdapterV2.test.ts:2305
#[tokio::test]
async fn steers_whether_or_not_codex_takes_the_new_service_tier() {
    for answer in [
        json!({ "result": {} }),
        json!({ "error": { "code": -32601, "message": "Method not found" } }),
    ] {
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.extend(tier_frames(4, "fast", answer));
        entries.extend(steer_frames(5, &["Hurry up."]));
        entries.push(turn_completed(THREAD, TURN, "completed"));
        let harness = Setup::new("steer-service-tier", entries).start().await;
        harness.run_turn("steer-attempt", PROMPT).await;
        let mut input = steer(&harness, "Hurry up.");
        input.model_selection = Some(with_tier("fast"));
        harness.session.steer_turn(input).await.unwrap();
        harness.await_terminals(1).await;
        assert_eq!(harness.terminal_statuses(), ["completed"]);
    }
}

// CodexAdapterV2.test.ts:2401
#[tokio::test]
async fn steers_carry_the_mcp_app_notes_codex_has_not_been_sent() {
    let note = "<external_mcp_app_item-1>Pressed: blue</external_mcp_app_item-1>";
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend(steer_frames(4, &[note, "What did the app report?"]));
    entries.extend(steer_frames(5, &["And now?"]));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = Setup::new("steer-app-context", entries).start().await;
    harness.run_turn("steer-attempt", PROMPT).await;
    for text in ["What did the app report?", "And now?"] {
        let mut input = steer(&harness, text);
        input.app_context = Some(
            serde_json::from_value(json!([{ "key": "mcp_app_item-1", "text": "Pressed: blue" }]))
                .unwrap(),
        );
        harness.session.steer_turn(input).await.unwrap();
    }
    harness.await_terminals(1).await;
    // The turn has ended, so there is nothing to steer any more.
    let error = harness.session.steer_turn(steer(&harness, "More")).await;
    let error = error.unwrap_err().to_cause();
    assert!(error["cause"].to_string().contains("cannot be steered"));
}

// CodexAdapterV2.test.ts:2491
#[tokio::test]
async fn a_speed_change_without_a_message_updates_the_next_turns_settings() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend(tier_frames(4, "default", json!({ "result": {} })));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = Setup::new("picker-service-tier", entries).start().await;
    harness.run_turn("picker-attempt", PROMPT).await;
    harness
        .session
        .apply_model_selection(ProviderAdapterV2ApplyModelSelectionInput {
            provider_thread: harness.provider_thread.clone(),
            model_selection: with_tier("default"),
        })
        .await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

/// CodexAdapterV2.test.ts:4674. `params_tests` covers its Cyber Access part.
#[tokio::test]
async fn restores_the_app_context_once_the_compacting_turn_has_ended() {
    let params = build_codex_turn_start_params(&CodexTurnStartInput {
        native_thread_id: THREAD,
        codex_input: &[json!({ "type": "text", "text": PROMPT })],
        runtime_policy: &runtime_policy(),
        model_selection: &model_selection(),
        models: &[],
        t3_mcp: Some(T3CodeToolAvailability {
            browser: true,
            device: false,
        }),
        omit_service_tier: false,
        app_context: &[],
        cyber_access: None,
        configured_reasoning_summary: None,
    })
    .unwrap();
    let context = params["additionalContext"].as_object().unwrap().clone();
    let sent = context["t3_code_orchestration_01"]["value"].as_str();
    assert!(sent.unwrap().contains("delegate_task"));
    let items: Vec<Value> = context
        .iter()
        .map(|(key, entry)| {
            let text = format!("<{key}>{}</{key}>", entry["value"].as_str().unwrap());
            json!({
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": text }],
            })
        })
        .collect();
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries[5] = expect(3, "turn/start", params);
    entries.push(notify(
        "item/completed",
        json!({
            "threadId": THREAD,
            "turnId": TURN,
            "item": { "type": "contextCompaction", "id": "compact-context" },
        }),
    ));
    // Codex would sample again for items injected while the turn runs, so the script expects them
    // only after its end.
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries.extend(exchange(
        4,
        "thread/inject_items",
        json!({ "threadId": THREAD, "items": items }),
        json!({ "result": {} }),
    ));
    let setup = Setup::new("restore-context", entries);
    let sessions = setup.mcp_sessions.clone();
    let mcp_session = mcp_session(&setup);
    let harness = setup.start().await;
    sessions.set(mcp_session);
    harness.run_turn("context-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    harness.until_sent("thread/inject_items", 1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:4829
#[tokio::test]
async fn compacts_with_the_native_request() {
    let item = |method: &str| {
        notify(
            method,
            json!({
                "threadId": THREAD,
                "turnId": TURN,
                "item": { "type": "contextCompaction", "id": "compact-item" },
            }),
        )
    };
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(5);
    entries.extend(exchange(
        3,
        "thread/compact/start",
        json!({ "threadId": THREAD }),
        json!({ "result": {} }),
    ));
    entries.extend([
        notify(
            "turn/started",
            json!({ "threadId": THREAD, "turn": replay_turn(TURN, "inProgress") }),
        ),
        item("item/started"),
        item("item/completed"),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    // Nothing was compacted away that was never sent, so no context is restored.
    let harness = Setup::new("native-compaction", entries).start().await;
    let input = harness.turn("compact-attempt", "/compact");
    harness.session.compact_thread(input).await.unwrap();
    harness.await_terminals(1).await;
    let items = turn_items(&harness.events(), "compaction");
    let statuses: Vec<_> = items.iter().map(|item| item["status"].clone()).collect();
    assert_eq!(statuses, ["running", "completed"]);
    assert_eq!(items[0]["id"], items[1]["id"]);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

/// No Node case: the orchestrator holds the adapter and its sessions as trait objects.
#[tokio::test]
async fn runs_a_turn_behind_the_adapter_traits() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let mut setup = Setup::new("adapter-traits", entries);
    let (adapter, _) = setup.adapter();
    let adapter: Arc<dyn ProviderAdapterV2> = Arc::new(adapter);
    assert_eq!(adapter.driver(), "codex");
    let session = adapter.open_session(setup.open_input()).await.unwrap();
    let mut events = session.events();
    let thread_id = setup.thread_id();
    let provider_thread = session
        .ensure_thread(ensure_input(&thread_id))
        .await
        .unwrap();
    let input = turn_input(&thread_id, &provider_thread, "traits-attempt", PROMPT);
    session.start_turn(input).await.unwrap();
    let ended = async {
        loop {
            let event = serde_json::to_value(events.next().await.unwrap().unwrap()).unwrap();
            if event["type"] == "turn.terminal" {
                return event;
            }
        }
    };
    assert_eq!(ended.await["status"], "completed");
    assert_eq!(session.background_tasks_end_with_process(), Some(true));
    session.close().unwrap().await;
}

/// No Node case: the orchestrator also calls `unload_thread` just to learn whether it is there.
#[tokio::test]
async fn unloads_nothing_before_the_answer_is_awaited() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(5);
    entries.extend(exchange(
        3,
        "thread/unsubscribe",
        json!({ "threadId": THREAD }),
        json!({ "result": { "status": "unsubscribed" } }),
    ));
    let harness = Setup::new("unload-probe", entries).start().await;
    let runtime = CodexSessionRuntime(Arc::clone(&harness.session));
    let unload = || {
        runtime.unload_thread(ProviderAdapterV2UnloadThreadInput {
            provider_thread: harness.provider_thread.clone(),
            archive: None,
        })
    };
    drop(unload().unwrap());
    unload().unwrap().await.unwrap();
    assert_eq!(harness.seen.params_of("thread/unsubscribe").len(), 1);
}

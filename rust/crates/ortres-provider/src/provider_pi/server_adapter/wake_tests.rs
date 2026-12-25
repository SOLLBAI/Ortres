//! The cases of `adapter.test.ts` where Pi begins work without a turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::fake_pi::{
    FAKE_SESSION_FILE, FakePi, OpenRuntime, THREAD_ID, TestRuntime, Turn, model_selection,
    open_runtime, open_runtime_with, recorded_idle_state,
};
use crate::provider_adapter_input::ProviderApprovalDecision;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
};
use crate::provider_core::server_provider_continuation_requests::{
    self, ContinuationDelivery, ProviderContinuationRequest, ProviderContinuationRequests,
};

async fn open_with_offers(fake: &Arc<FakePi>) -> (TestRuntime, ProviderContinuationRequests) {
    let offers = server_provider_continuation_requests::layer();
    let open = OpenRuntime {
        continuation_requests: Some(offers.clone()),
        ..OpenRuntime::default()
    };
    (open_runtime_with(fake, open).await, offers)
}

/// Whether the offer ran a dispatch.
async fn dispatches(offer: &ProviderContinuationRequest) -> bool {
    let dispatched = Arc::new(AtomicBool::new(false));
    let ran = Arc::clone(&dispatched);
    let dispatch = offer.dispatch_if_current.as_ref().unwrap();
    dispatch(Box::pin(async move {
        ran.store(true, Ordering::SeqCst);
        Ok(Value::Null)
    }))
    .await;
    dispatched.load(Ordering::SeqCst)
}

fn assistant_text(fake: &FakePi, text: &str) {
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    fake.emit(json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_end", "contentIndex": 0, "content": text },
    }));
}

/// A rollback to the start of a thread with one turn.
fn rollback_to_start(provider_thread: &Value) -> ProviderAdapterV2RollbackThreadInput {
    ProviderAdapterV2RollbackThreadInput {
        provider_thread: provider_thread.clone(),
        target: ProviderAdapterV2RollbackTarget::ThreadStart {
            checkpoint_id: "checkpoint-start".to_owned(),
            app_run_ordinal: 0,
        },
        provider_thread_turns: vec![json!({
            "id": "previous-turn",
            "providerThreadId": provider_thread["id"],
            "nodeId": "previous-node",
            "runAttemptId": null,
            "nativeTurnRef": {
                "driver": "pi",
                "nativeId": "user-before-wake",
                "strength": "strong",
            },
            "ordinal": 1,
            "status": "completed",
            "startedAt": provider_thread["createdAt"],
            "completedAt": provider_thread["createdAt"],
        })],
    }
}

#[tokio::test]
async fn completes_a_resumed_user_turn_before_native_wake_events_arrive() {
    for streaming in [false, true] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.set_streaming(streaming);
        pi.resume(&thread).await.unwrap();
        pi.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "Resumed prompt completed" }],
                "stopReason": "stop",
            },
        }));
        fake.queue_state(json!({ "isStreaming": false }));
        fake.emit(json!({ "type": "agent_settled" }));
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn serializes_rollback_fork_hooks_with_native_wake_ownership() {
    for native_wake in [false, true] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.defer_next_lifecycle("fork");
        let rolling_back = tokio::spawn(pi.runtime.rollback_thread(rollback_to_start(&thread)));
        let fork = fake.take_request("fork").await;
        assert!(pi.try_start_turn(&thread, Turn::default()).await.is_err());
        assert!(pi.runtime.ensure_thread(pi.ensure_input()).await.is_err());
        fake.confirm("fork-hook-dialog", "Restore this branch?");
        let dialog = pi.pending_dialog().await;
        assert!(dialog["providerTurnId"].is_null());
        pi.answer(&dialog, ProviderApprovalDecision::Accept).await;
        fake.take_request("extension_ui_response").await;
        if native_wake {
            fake.emit(json!({ "type": "agent_start" }));
            assistant_text(&fake, "Discarded branch wake output");
            fake.emit(json!({ "type": "agent_settled" }));
            tokio::select! {
                _ = pi.take_session_status("stopped") => {}
                _ = offers.take() => {
                    panic!("Pi offered native work while rollback was changing its binding")
                }
            }
            assert!(rolling_back.await.unwrap().is_err());
            assert!(!pi.has_background_work().await);
            let stale = pi.try_start_turn(&thread, Turn::continuation(1)).await;
            assert!(stale.is_err());
            assert_eq!(fake.count_requests("prompt"), 0);
            continue;
        }
        fake.queue_state(json!({ "sessionFile": "/fake/rolled-back-session.jsonl" }));
        fake.respond(&fork, json!({ "cancelled": false }));
        let snapshot = rolling_back.await.unwrap().unwrap();
        let moved = snapshot.provider_thread;
        assert_eq!(
            moved["nativeThreadRef"]["nativeId"],
            "/fake/rolled-back-session.jsonl"
        );
        pi.start_turn(&moved, Turn::default()).await;
        assert_eq!(fake.take_request("prompt").await["message"], "Hello pi");
        fake.acknowledge_prompt();
        fake.work_and_settle();
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn retains_wake_ownership_and_delivers_a_joining_prompt_held_through_compaction() {
    for aborted in [false, true] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.take_request("get_state").await;
        fake.emit(json!({ "type": "agent_start" }));
        offers.take().await;
        fake.emit(json!({ "type": "agent_settled" }));
        fake.emit(json!({ "type": "compaction_start", "reason": "manual" }));
        // The dialog proves the pump observed compaction_start before the prompt.
        fake.confirm("compaction-observed", "Continue?");
        pi.pending_dialog().await;
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::default()).await;
        fake.confirm("native-compaction-dialog", "Continue native work?");
        let dialog = pi.pending_dialog().await;
        assert!(!dialog["providerTurnId"].is_null());
        pi.answer(&dialog, ProviderApprovalDecision::Accept).await;
        fake.take_request("extension_ui_response").await;
        assert_eq!(fake.count_requests("prompt"), 0);
        fake.emit(if aborted {
            json!({ "type": "compaction_end", "result": null, "aborted": true })
        } else {
            json!({
                "type": "compaction_end",
                "result": { "summary": "Native compaction finished" },
                "willRetry": true,
            })
        });
        assert_eq!(fake.take_request("prompt").await["message"], "Hello pi");
        fake.queue_state(json!({ "isStreaming": true }));
        fake.acknowledge_prompt();
        fake.take_request("get_state").await;
        fake.emit(json!({ "type": "agent_start" }));
        assistant_text(&fake, "Native work completed");
        let message = pi.take_type("message.updated").await;
        assert!(!message["message"]["runId"].is_null());
        fake.emit(json!({ "type": "agent_settled" }));
        assert_eq!(pi.terminal_status().await, "completed");
        assert_eq!(fake.count_requests("prompt"), 1);
    }
}

#[tokio::test]
async fn rejects_rollback_while_native_wake_output_is_awaiting_ownership() {
    let fake = FakePi::start().await;
    let (mut pi, offers) = open_with_offers(&fake).await;
    let thread = pi.ensure_thread().await;
    fake.emit(json!({ "type": "agent_start" }));
    offers.take().await;
    assistant_text(&fake, "Current branch wake output");
    fake.emit(json!({ "type": "agent_settled" }));
    pi.take_session_status("ready").await;
    let rolled_back = pi.runtime.rollback_thread(rollback_to_start(&thread)).await;
    assert!(
        rolled_back.is_err(),
        "Rollback changed the native session while its wake was still buffered"
    );
    assert_eq!(fake.count_requests("fork"), 0);
    assert!(pi.has_background_work().await);
    pi.start_turn(&thread, Turn::continuation(1)).await;
    let message = pi.take_type("message.updated").await;
    assert_eq!(message["message"]["text"], "Current branch wake output");
    pi.take_type("turn.terminal").await;
}

#[tokio::test]
async fn answers_model_selection_dialogs_before_a_user_turn_claims_a_native_wake() {
    let fake = FakePi::start().await;
    let (mut pi, offers) = open_with_offers(&fake).await;
    let thread = pi.ensure_thread().await;
    fake.emit(json!({ "type": "agent_start" }));
    offers.take().await;
    fake.defer_next_model_selection();
    let turn = Turn {
        text: "Continue the review".to_owned(),
        selection: model_selection("xai/grok-4.6"),
        ..Turn::default()
    };
    let starting = tokio::spawn(pi.runtime.start_turn(pi.turn_input(&thread, turn)));
    let model_request = fake.take_request("set_model").await;
    fake.confirm("model-selection-dialog", "Use this model?");
    fake.emit(json!({ "type": "agent_settled" }));
    let mut requests = Vec::new();
    pi.take_event(|event| {
        if event["type"] == "runtime_request.updated" {
            requests.push(event.clone());
        }
        event["type"] == "provider_session.updated" && event["providerSession"]["status"] == "ready"
    })
    .await;
    let request = requests
        .first()
        .unwrap_or_else(|| panic!("Pi buffered the dialog needed to finish model selection"));
    let dialog = &request["runtimeRequest"];
    assert_eq!(request["threadId"], THREAD_ID);
    assert!(dialog["providerTurnId"].is_null());
    pi.answer(dialog, ProviderApprovalDecision::Accept).await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["id"], "model-selection-dialog");
    assert_eq!(response["confirmed"], true);
    fake.respond(
        &model_request,
        json!({ "provider": "xai", "id": "grok-4.6" }),
    );
    starting.await.unwrap().unwrap();
    let prompt = fake.take_request("prompt").await;
    assert_eq!(prompt["message"], "Continue the review");
    assert_eq!(prompt["streamingBehavior"], "steer");
    let resolved = pi
        .take_event(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["id"] == dialog["id"]
        })
        .await;
    assert_eq!(resolved["runtimeRequest"]["status"], "resolved");
}

#[tokio::test]
async fn adopts_a_wake_during_same_file_registration_without_a_prompt() {
    let fake = FakePi::start().await;
    let (mut pi, offers) = open_with_offers(&fake).await;
    let thread = pi.ensure_thread().await;
    let reading = fake.defer_next_state();
    let runtime = Arc::clone(&pi.runtime);
    let mut resumed = pi.ensure_input();
    resumed.existing_provider_thread = Some(thread.clone());
    let registering = tokio::spawn(runtime.ensure_thread(resumed));
    reading.await.unwrap();
    fake.emit(json!({ "type": "agent_start" }));
    let offer = tokio::select! {
        offer = offers.take() => offer,
        _ = pi.take_session_status("error") => panic!("Pi killed a routable native wake"),
    };
    assert_eq!(offer.thread_id, THREAD_ID);
    assert_eq!(thread["id"], offer.provider_thread_id.as_str());
    assert_eq!(offer.delivery, Some(ContinuationDelivery::AdapterBuffered));
    assert!(pi.has_background_work().await);
    fake.resolve_deferred_state(recorded_idle_state(FAKE_SESSION_FILE));
    registering.await.unwrap().unwrap();
    assert!(dispatches(&offer).await);
    assert!(pi.has_background_work().await);
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    fake.emit(json!({
        "type": "message_update",
        "assistantMessageEvent": {
            "type": "text_delta",
            "contentIndex": 0,
            "delta": "Background review finished",
        },
    }));
    fake.emit(json!({ "type": "message_end", "message": { "role": "assistant" } }));
    fake.emit(json!({ "type": "agent_settled" }));
    pi.take_session_status("ready").await;
    assert!(pi.has_background_work().await);
    pi.start_turn(&thread, Turn::continuation(1)).await;
    let message = pi.take_type("message.updated").await;
    assert_eq!(message["message"]["text"], "Background review finished");
    pi.take_type("turn.terminal").await;
    assert_eq!(fake.count_requests("prompt"), 0);
    assert!(!pi.has_background_work().await);
    assert!(!dispatches(&offer).await);
}

#[tokio::test]
async fn a_user_prompt_takes_the_wake_without_premature_settlement() {
    for settled in [false, true] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.emit(json!({ "type": "agent_start" }));
        let offer = offers.take().await;
        if settled {
            fake.emit(json!({ "type": "agent_settled" }));
            pi.take_session_status("ready").await;
        }
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::default()).await;
        let prompt = fake.take_request("prompt").await;
        assert_eq!(prompt["message"], "Hello pi");
        assert_eq!(prompt["streamingBehavior"], "steer");
        fake.acknowledge_prompt();
        fake.emit(json!({ "type": "agent_start" }));
        fake.confirm("owned-dialog", "Continue?");
        let dialog = pi.pending_dialog().await;
        assert!(!dialog["providerTurnId"].is_null());
        offer.clear_if_current.as_ref().unwrap()().await;
        pi.answer(&dialog, ProviderApprovalDecision::Accept).await;
        let response = fake.take_request("extension_ui_response").await;
        assert_eq!(response["confirmed"], true);
        assistant_text(&fake, "User prompt completed");
        fake.emit(json!({ "type": "agent_settled" }));
        let message = pi
            .take_event(|event| {
                event["type"] == "message.updated"
                    && event["message"]["text"] == "User prompt completed"
            })
            .await;
        assert!(!message["message"]["runId"].is_null());
        pi.take_type("turn.terminal").await;
        assert!(!dispatches(&offer).await);
    }
}

#[tokio::test]
async fn defers_a_wakes_late_settlement_until_the_joined_prompt_is_acknowledged() {
    for aborted in [false, true] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.emit(json!({ "type": "agent_start" }));
        offers.take().await;
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        fake.emit(json!({ "type": "agent_settled", "aborted": aborted }));
        fake.notify("Ordering barrier");
        pi.take_item("system_notice").await;
        assert_eq!(pi.provider_session()["status"], "running");
        fake.queue_state(json!({ "isStreaming": true }));
        fake.acknowledge_prompt();
        fake.take_request("get_state").await;
        fake.work_and_settle();
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn settles_a_completed_wake() {
    for (aborted, resumes, expected) in [
        (false, false, "completed"),
        (true, false, "interrupted"),
        (true, true, "completed"),
    ] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.emit(json!({ "type": "agent_start" }));
        offers.take().await;
        fake.emit(json!({ "type": "agent_settled", "aborted": aborted }));
        pi.take_session_status("ready").await;
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::text("/hello")).await;
        fake.take_request("prompt").await;
        if resumes {
            fake.emit(json!({ "type": "agent_start" }));
        }
        fake.acknowledge_prompt();
        if resumes {
            fake.emit(json!({ "type": "agent_settled", "aborted": false }));
        }
        assert_eq!(pi.terminal_status().await, expected);
        pi.start_turn(&thread, Turn::continuation(2)).await;
        pi.take_type("turn.terminal").await;
        assert_eq!(fake.count_requests("prompt"), 1);
    }
}

#[tokio::test]
async fn keeps_a_pending_wake_on_its_thread_and_lets_stop_retire_its_process() {
    let fake = FakePi::start().await;
    let (mut pi, offers) = open_with_offers(&fake).await;
    let thread = pi.ensure_thread().await;
    let mut other = thread.clone();
    other["appThreadId"] = json!("other-thread");
    other["id"] = json!("other-provider-thread");
    let reading = fake.defer_next_state();
    let mut input = pi.ensure_input();
    input.thread_id = "other-thread".to_owned();
    input.existing_provider_thread = Some(other.clone());
    let registering = tokio::spawn(pi.runtime.ensure_thread(input));
    reading.await.unwrap();
    fake.emit(json!({ "type": "agent_start" }));
    let offer = offers.take().await;
    fake.resolve_deferred_state(recorded_idle_state("/fake/other-session.jsonl"));
    assert!(registering.await.unwrap().is_err());
    assert_eq!(fake.count_requests("switch_session"), 0);
    let has_work = |thread: &Value| {
        let work = pi
            .runtime
            .has_pending_background_work_for_thread(thread.clone(), None);
        work.unwrap()
    };
    assert!(has_work(&thread).await);
    assert!(!has_work(&other).await);
    let failure = pi.resume(&other).await.unwrap_err();
    assert_eq!(failure.tag(), "ProviderAdapterResumeThreadError");
    pi.interrupt(&thread, "settled-turn", true).await;
    pi.take_session_status("stopped").await;
    assert!(!pi.has_background_work().await);
    assert!(!dispatches(&offer).await);
}

#[tokio::test]
async fn retiring_a_wake_cancels_visible_dialogs_and_invalidates_its_offer() {
    for retirement in ["archive", "stop", "transport death"] {
        let fake = FakePi::start().await;
        let (mut pi, offers) = open_with_offers(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.emit(json!({ "type": "agent_start" }));
        let offer = offers.take().await;
        fake.confirm("wake-dialog", "Continue background work?");
        let dialog = pi.pending_dialog().await;
        assert!(dialog["providerTurnId"].is_null());
        match retirement {
            "archive" => offer.clear_if_current.as_ref().unwrap()().await,
            "stop" => pi.interrupt(&thread, "settled-turn", true).await,
            _ => fake.close_stdout(),
        }
        let expected = if retirement == "transport death" {
            "error"
        } else {
            "stopped"
        };
        let (mut request, mut node, mut item) = (false, false, false);
        pi.take_event(|event| {
            let kind = &event["type"];
            if *kind == "runtime_request.updated" && event["runtimeRequest"]["id"] == dialog["id"] {
                request = event["runtimeRequest"]["status"] == "cancelled";
            }
            if *kind == "node.updated" && event["node"]["id"] == dialog["nodeId"] {
                node = event["node"]["status"] == "cancelled";
            }
            if *kind == "turn_item.updated" && event["turnItem"]["nodeId"] == dialog["nodeId"] {
                item = event["turnItem"]["status"] == "cancelled";
            }
            *kind == "provider_session.updated" && event["providerSession"]["status"] == expected
        })
        .await;
        assert!(
            request && node && item,
            "Retired wake left a pending request"
        );
        assert!(!pi.has_background_work().await);
        assert!(!dispatches(&offer).await);
    }
}

#[tokio::test]
async fn stops_provider_initiated_work_that_has_no_turn_owner() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    pi.ensure_thread().await;
    fake.emit(json!({ "type": "agent_start" }));
    let event = pi.take_session_status("error").await;
    let last_error = event["providerSession"]["lastError"].as_str().unwrap();
    assert!(last_error.contains("invisible tool execution"));
}

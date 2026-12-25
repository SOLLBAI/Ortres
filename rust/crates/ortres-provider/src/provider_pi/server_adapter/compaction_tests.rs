//! The cases of `adapter.test.ts` about prompt acknowledgments, compaction, retries and settling.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::PumpEvent;
use super::fake_pi::{
    FakePi, OpenRuntime, PI_COMPACTING_PROMPT_ERROR, TestRuntime, Turn, model_selection,
    open_runtime, open_runtime_with,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{ProviderAdapterV2InterruptInput, ProviderApprovalDecision};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2ReadThreadSnapshotInput;

type Starting = JoinHandle<Result<(), ProviderAdapterV2Error>>;

const STEER_ID: &str = "message:thread-pi-test:steer";

fn compacted(reason: &str, before: u64, after: u64) -> Value {
    json!({
        "type": "compaction_end",
        "reason": reason,
        "result": {
            "summary": "smaller",
            "tokensBefore": before,
            "estimatedTokensAfter": after,
        },
        "aborted": false,
        "willRetry": false,
    })
}

fn idle() -> Value {
    json!({ "isStreaming": false, "isCompacting": false, "pendingMessageCount": 0 })
}

fn compacting() -> Value {
    json!({ "isStreaming": false, "isCompacting": true, "pendingMessageCount": 0 })
}

fn start_compaction(fake: &FakePi, reason: &str) {
    fake.emit(json!({ "type": "compaction_start", "reason": reason }));
}

fn second_turn(text: &str) -> Turn {
    Turn {
        text: text.to_owned(),
        run_ordinal: 2,
        ..Turn::default()
    }
}

fn starting(pi: &TestRuntime, thread: &Value, turn: Turn) -> Starting {
    tokio::spawn(pi.runtime.start_turn(pi.turn_input(thread, turn)))
}

fn cause_of(error: &ProviderAdapterV2Error) -> Value {
    error.to_cause()["cause"].take()
}

/// Whether a prompt with this text was sent after the first `after` requests.
fn sent_prompts(fake: &FakePi, after: usize, text: Option<&str>) -> usize {
    let requests = fake.all_requests();
    let prompts = requests[after..]
        .iter()
        .filter(|request| request["type"] == "prompt");
    prompts
        .filter(|request| text.is_none_or(|text| request["message"] == text))
        .count()
}

/// A round trip: writes go out in order, so it flushes any prompt sent before it.
async fn flush(pi: &TestRuntime, thread: &Value) {
    let input = ProviderAdapterV2ReadThreadSnapshotInput {
        provider_thread: thread.clone(),
    };
    pi.runtime.read_thread_snapshot(input).await.unwrap();
}

/// Runs a first turn to its end.
async fn finish_first_turn(fake: &FakePi, pi: &mut TestRuntime, thread: &Value) {
    pi.start_turn(thread, Turn::default()).await;
    fake.take_request("prompt").await;
    fake.work_and_settle();
    fake.take_request("get_state").await;
    assert_eq!(pi.terminal_status().await, "completed");
}

#[tokio::test]
async fn waits_for_consumed_input_acknowledgments() {
    for (steer_first, accepted) in [(false, true), (true, true), (true, false)] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::default()).await;
        let initial = fake.take_request("prompt").await;
        fake.defer_next_lifecycle("prompt");
        let turn_id = pi.running_turn_id().await;
        pi.steer(&thread, &turn_id, STEER_ID, "Consumed steer")
            .await;
        let steer = fake.take_request("prompt").await;
        let state_requests = fake.count_requests("get_state");
        let (first, second) = if steer_first {
            (&steer, &initial)
        } else {
            (&initial, &steer)
        };
        let mut answer = json!({
            "type": "response",
            "id": first["id"],
            "command": "prompt",
            "success": accepted,
            "data": { "disposition": "handled" },
        });
        if !accepted {
            answer["error"] = json!("Input refused");
        }
        fake.emit(answer);
        fake.notify("Steer acknowledged");
        pi.take_item("system_notice").await;
        assert_eq!(pi.provider_session()["status"], "running");
        assert_eq!(fake.count_requests("get_state"), state_requests);
        fake.respond(second, json!({ "disposition": "handled" }));
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn settles_consumed_input_after_its_ack() {
    let handled = json!({ "disposition": "handled" });
    for (text, data, compacts) in [
        ("/command-only", None, false),
        ("Plain handled input", Some(handled.clone()), false),
        ("Handled input after compaction", Some(handled), true),
    ] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        if compacts {
            fake.take_request("get_state").await;
        }
        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, Turn::text(text)).await;
        fake.take_request("prompt").await;
        if compacts {
            start_compaction(&fake, "manual");
            fake.emit(compacted("manual", 1000, 100));
            pi.take_item_with("compaction", "completed").await;
            fake.take_request("get_state").await;
        }
        for (notify_type, level) in [
            (Some("info"), "info"),
            (Some("warning"), "warning"),
            (Some("error"), "error"),
            (None, "info"),
            (Some("unknown"), "info"),
        ] {
            let mut notice = json!({
                "type": "extension_ui_request",
                "id": "ui-cmd",
                "method": "notify",
                "message": "Command finished\nwith details",
            });
            if let Some(notify_type) = notify_type {
                notice["notifyType"] = json!(notify_type);
            }
            fake.emit(notice);
            let item = take_notice_or_terminal(&mut pi).await["turnItem"].take();
            assert_eq!(item["type"], "system_notice");
            assert_eq!(item["status"], "completed");
            assert_eq!(item["level"], level);
            assert_eq!(item["message"], "Command finished\nwith details");
        }
        assert_eq!(pi.provider_session()["status"], "running");
        let mut answer = json!({ "type": "response", "command": "prompt", "success": true });
        if let Some(data) = data {
            answer["data"] = data;
        }
        fake.emit(answer);
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

async fn take_notice_or_terminal(pi: &mut TestRuntime) -> Value {
    pi.take_event(|event| {
        event["type"] == "turn.terminal"
            || event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "system_notice"
    })
    .await
}

#[tokio::test]
async fn leaves_compacted_as_an_ordinary_prompt() {
    let fake = FakePi::start().await;
    let pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    pi.start_turn(&thread, Turn::text("/compacted please"))
        .await;
    let prompt = fake.take_request("prompt").await;
    assert_eq!(prompt["message"], "/compacted please");
    assert_eq!(fake.count_requests("compact"), 0);
}

#[tokio::test]
async fn ends_the_turn_of_a_compact_that_pi_did_not_finish() {
    // A failed compact can respond before starting or after compaction_start/end.
    for (compaction_end, error, status) in [
        (None, "Nothing to compact (session too small)", "failed"),
        (
            Some(json!({
                "type": "compaction_end",
                "reason": "manual",
                "result": null,
                "aborted": false,
                "errorMessage": "Compaction failed: model request failed",
            })),
            "model request failed",
            "failed",
        ),
        (
            Some(json!({
                "type": "compaction_end",
                "reason": "manual",
                "result": null,
                "aborted": true,
            })),
            "Compaction cancelled",
            "completed",
        ),
    ] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        pi.start_turn(&thread, Turn::text("/compact")).await;
        fake.take_request("compact").await;
        if let Some(compaction_end) = compaction_end {
            start_compaction(&fake, "manual");
            fake.emit(compaction_end);
        }
        fake.emit(json!({
            "type": "response",
            "command": "compact",
            "success": false,
            "error": error,
        }));
        let terminal = pi.take_type("turn.terminal").await;
        assert_eq!(terminal["status"], status);
        let expected = (status == "failed").then_some(error);
        assert_eq!(terminal["failure"]["message"].as_str(), expected);
    }
}

#[tokio::test]
async fn restarts_pi_when_stop_interrupts_a_user_compact() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    pi.start_turn(&thread, Turn::text("/compact")).await;
    fake.take_request("compact").await;
    let turn_id = pi.running_turn_id().await;
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;
    pi.interrupt(&thread, &turn_id, false).await;
    assert_eq!(fake.count_requests("abort"), 0);
    fake.close_stdout();
    assert_eq!(pi.terminal_status().await, "interrupted");
}

#[tokio::test]
async fn steers_compact_as_rpc_compact_instead_of_a_prompt() {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    pi.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    let turn_id = pi.running_turn_id().await;
    fake.emit(json!({ "type": "agent_start" }));
    pi.steer(&thread, &turn_id, STEER_ID, "/compact keep the tests")
        .await;
    let compact = fake.take_request("compact").await;
    assert_eq!(compact["customInstructions"], "keep the tests");
    assert!(compact["streamingBehavior"].is_null());
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;
    fake.queue_state(idle());
    fake.emit(compacted("manual", 10_000, 2_000));
    pi.take_item_with("compaction", "completed").await;
    fake.emit(json!({ "type": "response", "command": "compact", "success": true }));
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    assert_eq!(pi.terminal_status().await, "completed");
}

fn second_turn_on_other_model() -> Turn {
    Turn {
        selection: model_selection("xai/grok-4.6"),
        ..second_turn("Second turn")
    }
}

#[tokio::test]
async fn waits_for_a_settled_turns_late_prompt_ack_before_accepting_the_next_turn() {
    for boundary in [
        "settled",
        "outer-id",
        "outer-idless",
        "install-id",
        "install-idless",
    ] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        let interrupted = boundary != "settled";
        // Suspend the next start before another turn acquires and releases ownership.
        let suspended = if boundary.starts_with("install-") {
            fake.defer_next_model_selection();
            let next = starting(&pi, &thread, second_turn_on_other_model());
            Some((next, fake.take_request("set_model").await))
        } else {
            None
        };
        if interrupted {
            fake.defer_next_lifecycle("prompt");
        }
        pi.start_turn(&thread, Turn::text("/my-command")).await;
        let first_prompt = fake.take_request("prompt").await;
        let turn_id = pi.running_turn_id().await;
        if interrupted {
            let active = pi.try_start_turn(&thread, Turn::default()).await;
            let cause = cause_of(&active.unwrap_err());
            assert_eq!(cause["_tag"], "ProviderAdapterProtocolError");
            assert_eq!(cause["reason"], "previous_turn_active");
            fake.defer_next_lifecycle("prompt");
            pi.steer(&thread, &turn_id, "message:old-steer", "Old steer")
                .await;
            fake.take_request("prompt").await;
            fake.confirm("old-dialog", "Old dialog");
            pi.pending_dialog().await;
            pi.interrupt(&thread, &turn_id, false).await;
        } else {
            fake.emit(json!({ "type": "agent_start" }));
        }
        fake.emit(json!({ "type": "agent_settled" }));
        let expected = if interrupted {
            "interrupted"
        } else {
            "completed"
        };
        assert_eq!(pi.terminal_status().await, expected);

        fake.defer_next_lifecycle("prompt");
        let next = match suspended {
            Some((next, model_request)) => {
                fake.respond(
                    &model_request,
                    json!({ "provider": "xai", "id": "grok-4.6" }),
                );
                next
            }
            None => starting(&pi, &thread, second_turn("Second turn")),
        };
        if interrupted {
            fake.confirm("old-ack-barrier", "Old input acknowledged");
            let barrier = pi.pending_dialog().await;
            pi.answer(&barrier, ProviderApprovalDecision::Decline).await;
            fake.take_request("extension_ui_response").await;
            assert!(!next.is_finished());
            assert_eq!(fake.count_requests("prompt"), 2);
            let mut rejection = json!({
                "type": "response",
                "command": "prompt",
                "success": false,
                "error": "late command rejection",
            });
            if !boundary.ends_with("idless") {
                rejection["id"] = first_prompt["id"].clone();
            }
            fake.emit(rejection);
            // Duplicate and unknown IDs cannot consume the remaining old steer.
            for id in [&first_prompt["id"], &json!("unknown-prompt")] {
                fake.emit(json!({
                    "type": "response",
                    "id": id,
                    "command": "prompt",
                    "success": true,
                }));
            }
            fake.confirm("partial-ack-barrier", "Partial ACK");
            pi.pending_dialog().await;
            assert!(!next.is_finished());
            assert_eq!(fake.count_requests("prompt"), 2);
            fake.acknowledge_prompt();
        }
        next.await.unwrap().unwrap();
        fake.take_request("prompt").await;
        fake.emit(json!({
            "type": "response",
            "id": first_prompt["id"],
            "command": "prompt",
            "success": false,
            "error": "late command rejection",
        }));
        fake.acknowledge_prompt();
        fake.work_and_settle();
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

/// A second start that waits for the first turn's prompt answer.
struct BlockedStart {
    fake: Arc<FakePi>,
    pi: TestRuntime,
    thread: Value,
    next: Starting,
    old_prompt: Value,
}

async fn block_a_start(at_install: bool) -> BlockedStart {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    let suspended = if at_install {
        fake.defer_next_model_selection();
        let next = starting(&pi, &thread, second_turn_on_other_model());
        Some((next, fake.take_request("set_model").await))
    } else {
        None
    };
    fake.defer_next_lifecycle("prompt");
    pi.start_turn(&thread, Turn::default()).await;
    let old_prompt = fake.take_request("prompt").await;
    let turn_id = pi.running_turn_id().await;
    pi.interrupt(&thread, &turn_id, false).await;
    fake.emit(json!({ "type": "agent_settled" }));
    pi.take_type("turn.terminal").await;
    let next = match suspended {
        Some((next, model_request)) => {
            fake.respond(
                &model_request,
                json!({ "provider": "xai", "id": "grok-4.6" }),
            );
            next
        }
        None => starting(&pi, &thread, second_turn("Second turn")),
    };
    fake.confirm("lifecycle-barrier", "Pending ACK");
    pi.pending_dialog().await;
    assert!(!next.is_finished());
    assert_eq!(fake.count_requests("prompt"), 1);
    BlockedStart {
        fake,
        pi,
        thread,
        next,
        old_prompt,
    }
}

#[tokio::test]
async fn settles_an_ack_blocked_start_when_its_caller_goes() {
    for at_install in [false, true] {
        let BlockedStart {
            fake,
            mut pi,
            thread,
            next,
            old_prompt,
        } = block_a_start(at_install).await;
        next.abort();
        assert!(next.await.unwrap_err().is_cancelled());
        let turn = Turn {
            text: "Replacement".to_owned(),
            run_ordinal: 3,
            ..Turn::default()
        };
        let replacement = starting(&pi, &thread, turn);
        tokio::task::yield_now().await;
        assert!(!replacement.is_finished());
        assert_eq!(fake.count_requests("prompt"), 1);
        fake.emit(json!({
            "type": "response",
            "id": old_prompt["id"],
            "command": "prompt",
            "success": true,
        }));
        replacement.await.unwrap().unwrap();
        fake.take_request("prompt").await;
        fake.work_and_settle();
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn settles_an_ack_blocked_start_when_pi_goes() {
    for at_install in [false, true] {
        let BlockedStart {
            fake,
            pi,
            thread,
            next,
            ..
        } = block_a_start(at_install).await;
        fake.close_stdout();
        let error = next.await.unwrap().unwrap_err();
        assert_eq!(cause_of(&error)["_tag"], "ProviderAdapterProtocolError");
        assert!(pi.try_start_turn(&thread, Turn::default()).await.is_err());
        assert_eq!(fake.count_requests("prompt"), 1);
    }
}

#[tokio::test]
async fn settles_an_ack_blocked_start_when_the_session_closes() {
    for at_install in [false, true] {
        let BlockedStart { fake, pi, next, .. } = block_a_start(at_install).await;
        drop(pi);
        let error = next.await.unwrap().unwrap_err();
        assert_eq!(cause_of(&error)["_tag"], "ProviderAdapterProtocolError");
        assert_eq!(fake.count_requests("prompt"), 1);
    }
}

async fn take_system_node(pi: &mut TestRuntime) -> Value {
    pi.take_event(|event| event["type"] == "node.updated" && event["node"]["kind"] == "system")
        .await["node"]
        .take()
}

/// A turn whose prompt Pi works on.
async fn open_working_turn(fake: &Arc<FakePi>, open: OpenRuntime) -> (TestRuntime, Value) {
    let pi = open_runtime_with(fake, open).await;
    let thread = pi.ensure_thread().await;
    pi.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    fake.emit(json!({ "type": "agent_start" }));
    (pi, thread)
}

#[tokio::test]
async fn shows_compaction_progress_and_completes_the_same_activity_row() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    start_compaction(&fake, "threshold");
    let running_node = take_system_node(&mut pi).await;
    let running = pi.take_item("compaction").await;
    assert_eq!(running_node["status"], "running");
    assert_eq!(running["status"], "running");
    assert_eq!(running["title"], "Compacting context...");

    fake.emit(compacted("threshold", 200_000, 3_400));
    let completed_node = take_system_node(&mut pi).await;
    let completed = pi.take_item("compaction").await;
    assert_eq!(completed_node["id"], running_node["id"]);
    assert_eq!(completed_node["status"], "completed");
    for field in ["id", "ordinal", "startedAt"] {
        assert_eq!(completed[field], running[field], "{field}");
    }
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["title"], "Context compacted");
    assert_eq!(completed["beforeTokenCount"], 200_000);
    assert_eq!(completed["afterTokenCount"], 3_400);

    fake.emit(json!({ "type": "agent_settled" }));
    assert_eq!(pi.terminal_status().await, "completed");
}

#[tokio::test]
async fn uses_distinct_compaction_ids_for_first_turns_in_separate_threads() {
    let mut rows = Vec::new();
    for (thread_id, provider_session_id) in [
        ("thread-pi-test", "provider-session-pi-test"),
        ("thread-pi-test-second", "provider-session-pi-test-second"),
    ] {
        let fake = FakePi::start().await;
        let open = OpenRuntime {
            thread_id: thread_id.to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            ..OpenRuntime::default()
        };
        let (mut pi, _) = open_working_turn(&fake, open).await;
        start_compaction(&fake, "threshold");
        rows.push(pi.take_item("compaction").await);
    }
    assert_eq!(rows[0]["ordinal"], rows[1]["ordinal"]);
    assert_ne!(rows[0]["id"], rows[1]["id"]);
}

#[tokio::test]
async fn shows_aborted_compactions_as_stopped() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    start_compaction(&fake, "manual");
    let running = pi.take_item("compaction").await;
    fake.emit(json!({
        "type": "compaction_end",
        "reason": "manual",
        "aborted": true,
        "willRetry": false,
    }));
    let stopped = pi.take_item("compaction").await;
    assert_eq!(stopped["id"], running["id"]);
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(stopped["title"], "Context compaction stopped");
}

fn start_retry(fake: &FakePi, attempt: u64, max_attempts: u64, delay_ms: u64, message: &str) {
    fake.emit(json!({
        "type": "auto_retry_start",
        "attempt": attempt,
        "maxAttempts": max_attempts,
        "delayMs": delay_ms,
        "errorMessage": message,
    }));
}

fn exhaust_retry(fake: &FakePi, attempt: u64, final_error: &str) {
    fake.emit(json!({
        "type": "auto_retry_end",
        "success": false,
        "attempt": attempt,
        "finalError": final_error,
    }));
}

#[tokio::test]
async fn keeps_the_turn_open_and_updates_one_retry_row_through_final_failure() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    fake.emit(json!({ "type": "agent_end", "messages": [], "willRetry": true }));
    start_retry(&fake, 1, 3, 3_000, "529 overloaded");
    let first = pi.take_item("error").await;
    assert_eq!(first["status"], "running");
    assert_eq!(first["title"], "Provider retry");
    assert_eq!(first["failure"]["retryable"], true);
    assert_eq!(first["retry"]["attempt"], 1);
    assert_eq!(first["retry"]["maxAttempts"], 3);
    assert_eq!(first["retry"]["retryDelayMs"], 3_000);

    start_retry(&fake, 3, 3, 12_000, "529 still overloaded");
    let last = pi.take_item("error").await;
    assert_eq!(last["id"], first["id"]);
    assert_eq!(last["startedAt"], first["startedAt"]);
    assert_eq!(last["retry"]["attempt"], 3);

    exhaust_retry(&fake, 3, "529 overloaded");
    let failed = pi.take_item_with("error", "failed").await;
    assert_eq!(failed["id"], first["id"]);
    assert_eq!(failed["title"], "Provider error");
    assert_eq!(failed["failure"]["retryable"], false);
    assert_eq!(failed["retry"]["attempt"], 3);
    assert_eq!(failed["retry"]["maxAttempts"], 3);

    fake.emit(json!({ "type": "agent_settled" }));
    let terminal = pi.take_type("turn.terminal").await;
    assert_eq!(terminal["status"], "failed");
    let message = terminal["failure"]["message"].as_str().unwrap();
    assert!(message.contains("overloaded"), "{message}");
    assert_eq!(terminal["retry"]["attempt"], 3);
    assert_eq!(terminal["retry"]["maxAttempts"], 3);
    assert_eq!(terminal["retryStartedAt"], first["startedAt"]);
}

#[tokio::test]
async fn preserves_exhausted_retry_failure_through_non_retrying_compaction() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    start_retry(&fake, 5, 5, 48_000, "socket timed out");
    pi.take_item("error").await;
    exhaust_retry(&fake, 5, "socket timed out");
    pi.take_item_with("error", "failed").await;
    start_compaction(&fake, "threshold");
    pi.take_item("compaction").await;
    fake.emit(compacted("threshold", 200_000, 3_400));
    pi.take_item_with("compaction", "completed").await;
    fake.emit(json!({ "type": "agent_settled" }));
    let terminal = pi.take_type("turn.terminal").await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["message"], "socket timed out");
    assert_eq!(terminal["retry"]["attempt"], 5);
    assert_eq!(terminal["retry"]["maxAttempts"], 5);
}

#[tokio::test]
async fn marks_retry_progress_recovered_when_pi_succeeds() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    fake.emit(json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [],
            "stopReason": "error",
            "errorMessage": "temporary network failure",
        },
    }));
    start_retry(&fake, 1, 5, 3_000, "temporary network failure");
    let running = pi.take_item("error").await;
    // Streamed tool input settles the retry; Pi sends auto_retry_end only after the message ends.
    fake.emit(json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "toolcall_delta", "contentIndex": 0, "delta": "{" },
    }));
    let recovered = pi.take_item("error").await;
    assert_eq!(recovered["id"], running["id"]);
    assert_eq!(recovered["status"], "completed");
    assert_eq!(recovered["title"], "Provider recovered");
    fake.emit(json!({ "type": "auto_retry_end", "success": true, "attempt": 1 }));
    fake.emit(json!({ "type": "agent_settled" }));
    assert_eq!(pi.terminal_status().await, "completed");
}

#[tokio::test]
async fn stops_active_retry_progress_when_the_turn_is_interrupted() {
    let fake = FakePi::start().await;
    let (mut pi, thread) = open_working_turn(&fake, OpenRuntime::default()).await;
    let turn_id = pi.running_turn_id().await;
    start_retry(&fake, 2, 5, 6_000, "temporary network failure");
    let retrying = pi.take_item("error").await;
    pi.interrupt(&thread, &turn_id, false).await;
    fake.take_request("abort").await;
    fake.emit(json!({ "type": "agent_settled" }));
    let stopped = pi.take_item("error").await;
    assert_eq!(stopped["id"], retrying["id"]);
    assert_eq!(stopped["status"], "interrupted");
    assert_eq!(stopped["title"], "Provider retry stopped");
    assert_eq!(pi.terminal_status().await, "interrupted");
}

#[tokio::test]
async fn keeps_extension_started_compaction_and_recovery_in_the_settled_turn() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    fake.queue_state(compacting());
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;

    fake.queue_state(json!({
        "isStreaming": true,
        "isCompacting": false,
        "pendingMessageCount": 0,
    }));
    fake.emit(compacted("manual", 10_000, 2_000));
    fake.emit(json!({ "type": "agent_start" }));
    pi.take_item_with("compaction", "completed").await;
    fake.take_request("get_state").await;

    fake.queue_state(idle());
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    assert_eq!(pi.terminal_status().await, "completed");
}

#[tokio::test]
async fn delivers_a_turn_start_prompt_sent_during_detached_compaction_once_it_ends() {
    let text = "Sent during compaction";
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    finish_first_turn(&fake, &mut pi, &thread).await;

    fake.set_compacting(true);
    start_compaction(&fake, "manual");
    // The dialog proves the pump observed compaction_start before the prompt.
    fake.confirm("detached-compaction-dialog", "Continue?");
    pi.pending_dialog().await;
    pi.start_turn(&thread, second_turn(text)).await;
    flush(&pi, &thread).await;
    fake.set_compacting(false);
    let compaction_ended = fake.all_requests().len();
    assert_eq!(sent_prompts(&fake, 0, Some(text)), 0);
    fake.emit(compacted("manual", 10_000, 2_000));
    assert_eq!(fake.take_request("prompt").await["message"], text);
    fake.emit(json!({ "type": "agent_start" }));
    fake.queue_state(idle());
    fake.emit(json!({ "type": "agent_settled" }));
    assert_eq!(pi.terminal_status().await, "completed");
    assert_eq!(sent_prompts(&fake, compaction_ended, Some(text)), 1);
}

#[tokio::test]
async fn retries_a_prompt_pi_rejected_because_compaction_started_first() {
    for (error, retried) in [
        (PI_COMPACTING_PROMPT_ERROR, true),
        ("Model unavailable", false),
    ] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        finish_first_turn(&fake, &mut pi, &thread).await;

        fake.defer_next_lifecycle("prompt");
        pi.start_turn(&thread, second_turn("Raced compaction"))
            .await;
        fake.take_request("prompt").await;
        start_compaction(&fake, "manual");
        fake.emit(json!({
            "type": "response",
            "command": "prompt",
            "success": false,
            "error": error,
        }));
        if !retried {
            let failed = pi.take_type("turn.terminal").await;
            assert_eq!(failed["status"], "failed");
            assert_eq!(failed["failure"]["message"], error);
            continue;
        }
        let compaction_ended = fake.all_requests().len();
        fake.emit(json!({ "type": "compaction_end", "result": null, "aborted": true }));
        let prompt = fake.take_request("prompt").await;
        assert_eq!(prompt["message"], "Raced compaction");
        fake.work_and_settle();
        assert_eq!(pi.terminal_status().await, "completed");
        assert_eq!(sent_prompts(&fake, compaction_ended, None), 1);
    }
}

#[tokio::test]
async fn restarts_pi_when_stop_interrupts_a_prompt_held_for_detached_compaction() {
    for restart in [false, true] {
        let fake = FakePi::start().await;
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        finish_first_turn(&fake, &mut pi, &thread).await;

        fake.set_compacting(true);
        start_compaction(&fake, "manual");
        // The dialog proves the pump observed compaction_start before the prompt.
        fake.confirm("held-prompt-dialog", "Continue?");
        pi.pending_dialog().await;
        pi.start_turn(&thread, second_turn("Held prompt")).await;
        flush(&pi, &thread).await;
        assert_eq!(sent_prompts(&fake, 0, Some("Held prompt")), 0);
        let running = pi
            .take_event(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["status"] == "running"
                    && event["providerTurn"]["ordinal"] == 2
            })
            .await;
        let turn_id = running["providerTurn"]["id"].as_str().unwrap();

        let interrupted_at = fake.all_requests().len();
        if restart {
            fake.defer_next_lifecycle("abort");
            let input = ProviderAdapterV2InterruptInput {
                provider_thread: thread.clone(),
                provider_turn_id: turn_id.to_owned(),
                request_runtime_restart: Some(true),
            };
            let stop = tokio::spawn(pi.runtime.interrupt_turn(input));
            let abort = fake.take_request("abort").await;
            // The abort ends compaction before Pi exits; the stopped turn's prompt stays held.
            fake.set_compacting(false);
            fake.emit(json!({
                "type": "compaction_end",
                "reason": "manual",
                "result": null,
                "aborted": true,
            }));
            fake.confirm("after-compaction-dialog", "Continue?");
            pi.take_type("runtime_request.updated").await;
            fake.respond(&abort, Value::Null);
            stop.await.unwrap().unwrap();
        } else {
            pi.interrupt(&thread, turn_id, false).await;
            assert_eq!(fake.count_requests("abort"), 0);
        }
        fake.close_stdout();
        assert_eq!(pi.terminal_status().await, "interrupted");
        assert_eq!(sent_prompts(&fake, interrupted_at, None), 0);
    }
}

#[tokio::test]
async fn delivers_a_steer_sent_during_in_turn_compaction_once_it_ends() {
    let text = "Steer during compaction";
    let fake = FakePi::start().await;
    let (mut pi, thread) = open_working_turn(&fake, OpenRuntime::default()).await;
    let turn_id = pi.running_turn_id().await;
    fake.queue_state(compacting());
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    fake.set_compacting(true);
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;

    pi.steer(&thread, &turn_id, STEER_ID, text).await;
    fake.set_compacting(false);
    let compaction_ended = fake.all_requests().len();
    fake.emit(compacted("manual", 10_000, 2_000));
    assert_eq!(fake.take_request("prompt").await["message"], text);
    fake.emit(json!({ "type": "agent_start" }));
    fake.queue_state(idle());
    fake.emit(json!({ "type": "agent_settled" }));
    assert_eq!(pi.terminal_status().await, "completed");
    assert_eq!(sent_prompts(&fake, compaction_ended, Some(text)), 1);
}

#[tokio::test]
async fn keeps_working_after_a_settle_probe_fails_before_detached_compaction() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    fake.fail_next_state(0);
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;
    fake.queue_state(idle());
    fake.emit(compacted("manual", 10_000, 2_000));
    pi.take_item_with("compaction", "completed").await;
    fake.take_request("get_state").await;
    assert_eq!(pi.terminal_status().await, "completed");
}

#[tokio::test]
async fn restarts_pi_when_stop_interrupts_detached_compaction() {
    let fake = FakePi::start().await;
    let (mut pi, thread) = open_working_turn(&fake, OpenRuntime::default()).await;
    let turn_id = pi.running_turn_id().await;
    fake.queue_state(compacting());
    fake.emit(json!({ "type": "agent_settled" }));
    fake.take_request("get_state").await;
    start_compaction(&fake, "manual");
    pi.take_item("compaction").await;
    pi.interrupt(&thread, &turn_id, false).await;
    assert_eq!(fake.count_requests("abort"), 0);
    fake.close_stdout();
    assert_eq!(pi.terminal_status().await, "interrupted");
}

#[tokio::test]
async fn reports_a_queued_steer_unread_until_pi_reads_it_or_stop_clears_it() {
    for status in ["completed", "cancelled"] {
        let text = "Steer behind a command";
        let fake = FakePi::start().await;
        fake.set_clear_queue(Some(json!({ "steering": [text], "followUp": [] })));
        fake.set_streaming(false);
        let mut pi = open_runtime(&fake).await;
        let thread = pi.ensure_thread().await;
        pi.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        let turn_id = pi.running_turn_id().await;
        fake.set_streaming(true);
        fake.emit(json!({ "type": "agent_start" }));

        pi.steer(&thread, &turn_id, STEER_ID, text).await;
        let queued = pi.take_type("steer.updated").await;
        assert_eq!(queued["messageId"], STEER_ID);
        assert_eq!(queued["status"], "pending");

        if status == "completed" {
            fake.emit(json!({ "type": "message_start", "message": { "role": "user" } }));
        } else {
            pi.interrupt(&thread, &turn_id, false).await;
            fake.take_request("abort").await;
            fake.set_streaming(false);
            fake.emit(json!({ "type": "agent_settled", "aborted": true }));
        }
        let settled = pi.take_type("steer.updated").await;
        assert_eq!(settled["messageId"], STEER_ID);
        assert_eq!(settled["status"], status);
    }
}

/// A turn whose idle probe is still open while the steer goes out.
async fn steer_past_an_open_probe(
    handled: bool,
    text: &str,
) -> (Arc<FakePi>, TestRuntime, Value, String) {
    let fake = FakePi::start().await;
    let mut pi = open_runtime(&fake).await;
    let thread = pi.ensure_thread().await;
    if handled {
        fake.defer_next_lifecycle("prompt");
    }
    pi.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    let turn_id = pi.running_turn_id().await;
    if !handled {
        fake.emit(json!({ "type": "agent_start" }));
    }
    let probing = fake.defer_next_state();
    fake.emit(if handled {
        json!({
            "type": "response",
            "command": "prompt",
            "success": true,
            "data": { "disposition": "handled" },
        })
    } else {
        json!({ "type": "agent_settled" })
    });
    probing.await.unwrap();
    fake.defer_next_lifecycle("prompt");
    pi.steer(&thread, &turn_id, STEER_ID, text).await;
    (fake, pi, thread, turn_id)
}

#[tokio::test]
async fn ignores_stale_idle_probes_when_a_steered_prompt_starts() {
    for handled in [false, true] {
        let (fake, mut pi, ..) =
            steer_past_an_open_probe(handled, "Continue after settlement").await;
        let steered = fake.take_request("prompt").await;
        fake.resolve_deferred_state(idle());
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
        fake.emit(json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "text_end",
                "contentIndex": 0,
                "content": "Recovered",
            },
        }));
        fake.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "Recovered" }],
                "stopReason": "stop",
            },
        }));
        let message = pi
            .take_event(|event| {
                let item = &event["turnItem"];
                event["type"] == "turn_item.updated"
                    && item["type"] == "assistant_message"
                    && item["streaming"] == false
            })
            .await;
        assert_eq!(message["turnItem"]["text"], "Recovered");
        fake.respond(&steered, json!({ "disposition": "started" }));
        fake.queue_state(idle());
        fake.emit(json!({ "type": "agent_settled" }));
        fake.take_request("get_state").await;
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn ignores_stale_idle_probes_when_a_steered_prompt_ends_at_once() {
    for accepted in [true, false] {
        let (fake, mut pi, ..) = steer_past_an_open_probe(true, "Continue after settlement").await;
        let steered = fake.take_request("prompt").await;
        fake.resolve_deferred_state(idle());
        let mut answer = json!({
            "type": "response",
            "id": steered["id"],
            "command": "prompt",
            "success": accepted,
            "data": { "disposition": "handled" },
        });
        if !accepted {
            answer["error"] = json!("Input refused");
        }
        fake.emit(answer);
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

#[tokio::test]
async fn ignores_stale_idle_probes_while_a_steered_compact_is_open() {
    for (handled, queued, accepted) in [
        (true, false, true),
        (true, false, false),
        (false, false, true),
        (false, false, false),
        (true, true, true),
        (true, true, false),
    ] {
        let (fake, mut pi, thread, turn_id) = steer_past_an_open_probe(handled, "/compact").await;
        fake.take_request("compact").await;
        fake.resolve_deferred_state(idle());
        if queued {
            pi.steer(&thread, &turn_id, STEER_ID, "/compact").await;
            fake.take_request("compact").await;
            for acknowledged in [false, true] {
                if acknowledged {
                    fake.emit(json!({
                        "type": "response",
                        "command": "compact",
                        "success": true,
                    }));
                    fake.take_request("get_state").await;
                }
                let session = pi.session();
                let turn = session.active_turn().unwrap();
                assert_eq!(turn.fields().settle_probe_generation, 2);
                // A current probe waits before the notice.
                assert!(session.offer_to_pump(PumpEvent::SettleProbe {
                    provider_turn_id: turn_id.clone(),
                    settle_after_agent_activity: false,
                    settle_probe_generation: 2,
                    attempt: 1,
                    data: Some(idle()),
                }));
                fake.notify("Compact acknowledgment still pending");
                let barrier = take_notice_or_terminal(&mut pi).await;
                assert_eq!(barrier["type"], "turn_item.updated");
                assert_eq!(pi.runtime.provider_session()["status"], "running");
            }
        }
        let mut answer = json!({ "type": "response", "command": "compact", "success": accepted });
        if !accepted {
            answer["error"] = json!("Compact refused");
        }
        fake.emit(answer);
        assert_eq!(pi.terminal_status().await, "completed");
    }
}

// `handleSessionEvent` `compaction_start`: a second start stops the open row.
#[tokio::test]
async fn stops_the_open_compaction_row_when_another_starts() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    start_compaction(&fake, "manual");
    let first = pi.take_item("compaction").await;
    // `initialNextItemOrdinal`: a turn numbers its items from its own ordinal.
    assert_eq!(first["ordinal"], 101);
    start_compaction(&fake, "manual");
    let stopped = pi.take_item("compaction").await;
    assert_eq!(stopped["id"], first["id"]);
    assert_eq!(stopped["status"], "cancelled");
    let second = pi.take_item("compaction").await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(second["status"], "running");
}

// `handleSessionEvent` `compaction_end`: compacting to retry clears the failure that led to it.
#[tokio::test]
async fn completes_a_turn_that_compacts_to_retry_a_failed_request() {
    let fake = FakePi::start().await;
    let (mut pi, _) = open_working_turn(&fake, OpenRuntime::default()).await;
    start_retry(&fake, 5, 5, 48_000, "context overflow");
    pi.take_item("error").await;
    exhaust_retry(&fake, 5, "context overflow");
    pi.take_item_with("error", "failed").await;
    start_compaction(&fake, "overflow");
    pi.take_item("compaction").await;
    fake.emit(super::patched(
        compacted("overflow", 200_000, 3_400),
        json!({ "willRetry": true }),
    ));
    pi.take_item_with("compaction", "completed").await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "agent_settled" }));
    let terminal = pi.take_type("turn.terminal").await;
    assert_eq!(terminal["status"], "completed");
}

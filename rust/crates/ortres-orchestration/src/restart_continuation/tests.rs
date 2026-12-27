use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;
use crate::effect_worker::test_support::{FakeSettings, FakeThreads, Recovered, records};
use crate::provider_commit_batch::BoxError;
use crate::restart_background_note::{
    ErrorTurnItemRef, ProviderTurnState, continuation_start_retry_delay_ms,
};
use crate::run_execution_service::RunExecutionCause;

/// 2026-10-03T12:00:00.000Z
const NOW: i64 = 1_791_028_800_000;

const NOW_ISO: &str = "2026-10-03T12:00:00.000Z";

/// The prompt as the TypeScript test spells it.
const CUT_PROMPT: &str = "Continue where you left off. Your last turn was cut short, so a command or other action it started may have finished or may still be running. Before you repeat one that changes state, confirm it did not take effect and is not still running; if you cannot tell, say so instead of repeating it.";

/// `makeProjection`.
pub(crate) fn make_projection() -> Value {
    json!({
        "thread": {
            "id": "thread:restart",
            "projectId": "restart-project",
            "providerInstanceId": "codex",
            "archivedAt": null,
            "deletedAt": null,
            "lineage": { "parentThreadId": null, "relationshipToParent": null },
            "forkedFrom": null,
        },
        "runs": [{
            "id": "run:restart",
            "threadId": "thread:restart",
            "ordinal": 1,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-6" },
            "providerThreadId": "provider-thread:restart",
            "userMessageId": "message:restart",
            "activeAttemptId": "attempt:restart",
            "status": "running",
            "requestedAt": "2026-10-03T12:00:00.000Z",
            "startedAt": "2026-10-03T12:00:00.000Z",
            "completedAt": null,
        }],
        "providerThreads": [{
            "id": "provider-thread:restart",
            "appThreadId": "thread:restart",
            "ownerNodeId": null,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": "session:restart",
            "nativeThreadRef": {
                "driver": "codex",
                "nativeId": "native-thread",
                "strength": "strong",
            },
            "status": "active",
        }],
        "providerSessions": [{
            "id": "session:restart",
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "running",
        }],
        "providerTurns": [{
            "id": "turn:restart",
            "providerThreadId": "provider-thread:restart",
            "runAttemptId": "attempt:restart",
            "status": "running",
        }],
    })
}

/// `{ ...projection.runs[0], ...changes }`.
fn run_with(changes: Value) -> Value {
    spread(&make_projection()["runs"][0], changes)
}

/// `cutMidTurn`.
fn cut_mid_turn(extra: Value) -> Value {
    let mut projection = make_projection();
    let cut = run_with(json!({
        "status": "cancelled",
        "completedAt": NOW_ISO,
        "userMessageId": "message:user",
    }));
    projection["runs"] = json!([spread(&cut, extra)]);
    projection["providerTurns"][0]["status"] = json!("cancelled");
    projection
}

fn add_run(projection: &mut Value, run: Value) {
    projection["runs"].as_array_mut().unwrap().push(run);
}

/// The id of `restartContinuationRun(projection, now)`.
fn continued_run(projection: &Value) -> Option<String> {
    restart_continuation_run(&records(projection), NOW)
        .map(|run| run["id"].as_str().unwrap().to_owned())
}

async fn continue_with(
    threads: &FakeThreads,
    settings: &dyn RunExecutionServerSettings,
    source_run_id: &str,
    process_loss_count: Option<i64>,
) -> Result<(), ThreadCallError> {
    let now: Clock = Arc::new(|| NOW);
    continue_restarted_run(
        RestartContinuationServices {
            threads,
            settings,
            now: &now,
        },
        ContinueRestartedRunInput {
            thread_id: "thread:restart",
            source_run_id,
            process_loss_count,
            cause: None,
        },
    )
    .await
}

/// `continueRestartedRun({ threadId, sourceRunId, … })` with the setting on.
async fn continue_run(
    threads: &FakeThreads,
    process_loss_count: Option<i64>,
) -> Result<(), ThreadCallError> {
    continue_with(
        threads,
        &FakeSettings::continuing(true),
        "run:restart",
        process_loss_count,
    )
    .await
}

/// `continuationDispatches`.
async fn continuation_dispatches(projection: &Value, source_run_id: &str) -> Vec<Value> {
    let threads = FakeThreads::of(records(projection));
    continue_with(
        &threads,
        &FakeSettings::continuing(true),
        source_run_id,
        None,
    )
    .await
    .unwrap();
    let mut commands = threads.commands();
    commands.retain(|command| command["type"] == "message.dispatch");
    commands
}

/// `continuationTexts`.
async fn continuation_texts(projection: &Value) -> Vec<String> {
    continuation_dispatches(projection, "run:restart")
        .await
        .iter()
        .map(|command| command["text"].as_str().unwrap().to_owned())
        .collect()
}

/// Threads that keep the message a dispatch wrote, so that the next read sees it.
fn remembering_threads(projection: &Arc<Mutex<Value>>) -> FakeThreads {
    let read = projection.clone();
    let written = projection.clone();
    FakeThreads::reading(move |_, _, _| Ok(records(&read.lock().unwrap()))).answering(
        move |command| {
            written.lock().unwrap()["messages"] = json!([{ "id": command["messageId"] }]);
            Ok(())
        },
    )
}

#[test]
fn requires_matching_saved_native_state_for_an_unfinished_root_run() {
    let projection = make_projection();
    assert_eq!(continued_run(&projection).as_deref(), Some("run:restart"));
    fn invalid(change: impl FnOnce(&mut Value)) -> Option<String> {
        let mut projection = make_projection();
        change(&mut projection);
        continued_run(&projection)
    }
    assert_eq!(
        invalid(|p| p["thread"]["archivedAt"] = json!(NOW_ISO)),
        None
    );
    assert_eq!(invalid(|p| p["thread"]["deletedAt"] = json!(NOW_ISO)), None);
    assert_eq!(
        invalid(|p| p["thread"]["providerInstanceId"] = json!("other")),
        None
    );
    assert_eq!(
        invalid(|p| p["providerThreads"][0]["nativeThreadRef"] = Value::Null),
        None
    );
    assert_eq!(
        invalid(|p| p["providerSessions"][0]["providerInstanceId"] = json!("other")),
        None
    );
    assert_eq!(invalid(|p| p["providerTurns"] = json!([])), None);
    for status in [
        "queued",
        "preparing",
        "starting",
        "waiting",
        "completed",
        "cancelled",
        "failed",
        "interrupted",
    ] {
        assert_eq!(
            invalid(|p| p["runs"][0]["status"] = json!(status)),
            None,
            "{status}"
        );
    }
}

#[test]
fn continues_a_live_turn_whose_session_the_adapter_never_marked_running() {
    let continued = |status: &str| {
        let mut projection = make_projection();
        projection["providerSessions"][0]["status"] = json!(status);
        continued_run(&projection)
    };
    for status in ["starting", "ready", "running", "waiting"] {
        assert_eq!(
            continued(status).as_deref(),
            Some("run:restart"),
            "{status}"
        );
    }
    for status in ["stopped", "error"] {
        assert_eq!(continued(status), None, "{status}");
    }
}

#[test]
fn does_not_continue_settled_root_runs_with_restart_cancelled_background_work() {
    for project_id in ["project:scratch", "restart-project"] {
        for status in ["completed", "waiting"] {
            let mut projection = make_projection();
            projection["thread"]["projectId"] = json!(project_id);
            projection["runs"][0]["status"] = json!(status);
            projection["runs"][0]["restartCancelledBackgroundWork"] =
                json!([{ "kind": "shell", "label": "sleep 25" }]);
            projection["providerThreads"][0]["status"] = json!("idle");
            projection["providerSessions"][0]["status"] = json!("stopped");
            projection["providerTurns"] = json!([]);
            assert_eq!(continued_run(&projection), None, "{project_id} {status}");
        }
    }
}

#[tokio::test]
async fn wakes_a_settled_run_whose_awaited_monitor_the_restart_cancelled_with_the_note_as_its_prompt()
 {
    for status in ["completed", "waiting", "cancelled"] {
        let mut projection = make_projection();
        projection["runs"][0]["status"] = json!(status);
        projection["runs"][0]["restartCancelledBackgroundWork"] = json!([
            { "kind": "monitor", "label": "Watch CI run 42", "awaited": true },
            { "kind": "shell", "label": "vp run dev" },
        ]);
        projection["providerTurns"][0]["status"] = json!("completed");
        let threads = FakeThreads::of(records(&projection));
        continue_run(&threads, None).await.unwrap();
        let commands = threads.commands();
        assert_eq!(commands.len(), 1, "{status}");
        assert_eq!(commands[0]["type"], "message.dispatch", "{status}");
        assert_eq!(
            commands[0]["restartContinuationOfRunId"], "run:restart",
            "{status}"
        );
        let text = commands[0]["text"].as_str().unwrap();
        assert!(
            text.contains("- monitor: Watch CI run 42"),
            "{status}: {text}"
        );
        assert!(text.contains("- shell: vp run dev"), "{status}: {text}");
    }
}

#[tokio::test]
async fn does_not_duplicate_delivery_and_yields_to_newer_user_work_or_opt_out() {
    let mut cancelled = make_projection();
    cancelled["runs"][0]["status"] = json!("cancelled");
    let projection = Arc::new(Mutex::new(cancelled));
    let threads = remembering_threads(&projection);
    continue_run(&threads, None).await.unwrap();
    continue_run(&threads, None).await.unwrap();
    let commands = threads.commands();
    assert_eq!(commands.len(), 1);
    assert!(
        commands[0]["commandId"]
            .as_str()
            .unwrap()
            .ends_with("run:restart")
    );
    assert_eq!(commands[0]["restartContinuationOfRunId"], "run:restart");

    {
        let mut projection = projection.lock().unwrap();
        projection["messages"] = json!([]);
        let mut newer = projection["runs"][0].clone();
        newer["id"] = json!("run:user-newer");
        newer["ordinal"] = json!(2);
        newer["status"] = json!("completed");
        add_run(&mut projection, newer);
    }
    continue_run(&threads, None).await.unwrap();
    assert_eq!(threads.commands().len(), 1);

    projection.lock().unwrap()["runs"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    continue_with(
        &threads,
        &FakeSettings::continuing(false),
        "run:restart",
        None,
    )
    .await
    .unwrap();
    assert_eq!(threads.commands().len(), 1);
}

fn background_subagent_item() -> Value {
    json!({
        "id": "turn-item:background-subagent",
        "runId": "run:restart",
        "nodeId": null,
        "providerThreadId": "provider-thread:restart",
        "providerInstanceId": "codex",
        "type": "subagent",
        "subagentId": "subagent:background",
        "title": "Background reviewer",
        "status": "running",
    })
}

#[test]
fn does_not_wake_a_settled_run_for_work_left_by_a_session_that_already_stopped() {
    let mut projection = make_projection();
    projection["runs"][0]["status"] = json!("completed");
    projection["providerThreads"][0]["status"] = json!("idle");
    projection["turnItems"] = json!([background_subagent_item()]);
    assert_eq!(continued_run(&projection).as_deref(), Some("run:restart"));
    for status in ["stopped", "error"] {
        projection["providerSessions"][0]["status"] = json!(status);
        assert_eq!(continued_run(&projection), None, "{status}");
    }
}

#[tokio::test]
async fn wakes_a_run_whose_subagents_own_shell_the_restart_cut_past_a_wake_it_cut_first() {
    let cut_wake = run_with(json!({
        "id": "run:wake",
        "ordinal": 2,
        "status": "starting",
        "startedAt": null,
    }));
    let with_shell = |parent_task_id: Option<&str>| {
        let mut projection = make_projection();
        projection["runs"][0]["status"] = json!("waiting");
        add_run(&mut projection, cut_wake.clone());
        projection["providerThreads"][0]["status"] = json!("idle");
        let mut task = json!({
            "kind": "command",
            "taskId": "shell:1",
            "description": "sleep 150",
        });
        if let Some(parent_task_id) = parent_task_id {
            task["parentTaskId"] = json!(parent_task_id);
        }
        projection["providerThreads"][0]["pendingBackgroundTasks"] = json!([task]);
        projection["providerTurns"][0]["status"] = json!("completed");
        projection
    };
    assert_eq!(
        continued_run(&with_shell(Some("agent:1"))).as_deref(),
        Some("run:restart")
    );
    assert_eq!(continued_run(&with_shell(None)), None);

    let after_wake = |wake_status: &str| {
        let mut projection = make_projection();
        projection["runs"] = json!([
            run_with(json!({
                "status": "completed",
                "completedAt": NOW_ISO,
                "restartCancelledBackgroundWork": [{
                    "kind": "subagent",
                    "label": "sleep 150 (subagent agent:1)",
                    "id": "agent:1",
                }],
            })),
            spread(
                &cut_wake,
                json!({ "status": wake_status, "completedAt": NOW_ISO })
            ),
        ]);
        projection["providerTurns"][0]["status"] = json!("completed");
        projection
    };
    let texts = continuation_texts(&after_wake("cancelled")).await;
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("- subagent: sleep 150 (subagent agent:1)"));
    let stopped = continuation_texts(&after_wake("interrupted")).await;
    assert_eq!(stopped.len(), 0);
}

fn queued_follow_up() -> Value {
    json!({
        "id": "run:queued",
        "ordinal": 2,
        "providerInstanceId": "codex",
        "providerThreadId": "provider-thread:restart",
        "userMessageId": "message:queued",
        "status": "queued",
        "queueHeld": true,
    })
}

#[tokio::test]
async fn continues_a_cut_run_past_queued_follow_ups_which_stay_held() {
    let mut live = make_projection();
    add_run(&mut live, queued_follow_up());
    assert_eq!(continued_run(&live).as_deref(), Some("run:restart"));
    let mut cut = cut_mid_turn(json!({}));
    add_run(&mut cut, queued_follow_up());
    assert_eq!(continuation_texts(&cut).await, [CUT_PROMPT]);
}

#[tokio::test]
async fn continues_a_resumed_queued_run_that_ran_after_an_earlier_continuation() {
    let finished_continuation = json!({
        "id": "run:earlier-continuation",
        "ordinal": 3,
        "providerInstanceId": "codex",
        "providerThreadId": "provider-thread:restart",
        "userMessageId": "message:earlier-continuation",
        "status": "completed",
        "startedAt": "2026-10-03T10:00:00.000Z",
        "completedAt": "2026-10-03T10:00:00.000Z",
    });
    let mut live = make_projection();
    add_run(&mut live, finished_continuation.clone());
    assert_eq!(continued_run(&live).as_deref(), Some("run:restart"));
    let mut cut = cut_mid_turn(json!({ "completedAt": "2026-10-03T10:05:00.000Z" }));
    add_run(&mut cut, finished_continuation);
    assert_eq!(continuation_texts(&cut).await, [CUT_PROMPT]);
}

#[test]
fn backs_off_twice_from_a_continuation_the_provider_never_took_then_lets_it_fail() {
    let failed_start = |id: &str, of: &str| {
        run_with(json!({
            "id": id,
            "activeAttemptId": format!("attempt:{id}"),
            "status": "failed",
            "restartContinuationOfRunId": of,
        }))
    };
    let runs: Vec<_> = [
        run_with(json!({ "status": "cancelled" })),
        failed_start("run:retry-1", "run:restart"),
        failed_start("run:retry-2", "run:retry-1"),
        failed_start("run:retry-3", "run:retry-2"),
    ]
    .iter()
    .map(|run| restart_background_note_run(run).unwrap())
    .collect();
    let turns = vec![provider_turn_state(&make_projection()["providerTurns"][0])];
    let delay = |run: usize, failure_class: &str, turns: &[ProviderTurnState]| {
        let items: Vec<_> = runs[1..]
            .iter()
            .map(|run| ErrorTurnItemRef {
                id: format!("error:{}", run.id),
                run_id: Some(run.id.clone()),
                node_id: run.root_node_id.clone(),
                status: "failed".to_owned(),
                ordinal: 1,
                updated_at: NOW_ISO.to_owned(),
                failure_class: Some(failure_class.to_owned()),
            })
            .collect();
        continuation_start_retry_delay_ms(&runs[run], &runs, turns, &items)
    };
    assert_eq!(
        [1, 2, 3].map(|run| delay(run, "provider_error", &turns)),
        [Some(60_000), Some(180_000), None]
    );
    for failure_class in ["usage_limit", "permission_error", "validation_error"] {
        assert_eq!(delay(1, failure_class, &turns), None, "{failure_class}");
    }
    // Once the provider took the prompt, starting again would repeat the turn.
    let taken = vec![provider_turn_state(&spread(
        &make_projection()["providerTurns"][0],
        json!({ "runAttemptId": "attempt:run:retry-1", "status": "failed" }),
    ))];
    assert_eq!(delay(1, "provider_error", &taken), None);
}

#[tokio::test]
async fn continues_again_after_a_continuation_fails_before_its_prompt() {
    let mut cut = cut_mid_turn(json!({}));
    let failed_start = spread(
        &cut["runs"][0],
        json!({
            "id": "run:failed-start",
            "ordinal": 2,
            "activeAttemptId": "attempt:failed-start",
            "status": "failed",
            "restartContinuationOfRunId": "run:restart",
        }),
    );
    add_run(&mut cut, failed_start);
    let sources: Vec<_> = continuation_dispatches(&cut, "run:failed-start")
        .await
        .iter()
        .map(|command| command["restartContinuationOfRunId"].clone())
        .collect();
    assert_eq!(sources, [json!("run:failed-start")]);
}

#[tokio::test]
async fn a_parents_stop_on_the_tasks_run_blocks_the_child_only_while_the_task_is_open() {
    for (status, result, expected) in [
        ("running", Value::Null, 0),
        ("completed", json!("Done."), 1),
    ] {
        let mut child = cut_mid_turn(json!({}));
        child["thread"]["lineage"] =
            json!({ "parentThreadId": "thread:parent", "relationshipToParent": "subagent" });
        child["thread"]["forkedFrom"] = json!({ "type": "node", "nodeId": "node:task" });
        let parent = json!({
            "thread": { "id": "thread:parent" },
            "subagents": [{
                "id": "node:task",
                "runId": "run:parent",
                "origin": "app_owned",
                "status": status,
                "result": result,
            }],
            "turnItems": [{
                "id": "turn-item:stop",
                "runId": "run:parent",
                "type": "run_interrupt_request",
            }],
        });
        let threads = FakeThreads::reading(move |thread_id, _, _| {
            Ok(records(if thread_id == "thread:parent" {
                &parent
            } else {
                &child
            }))
        });
        continue_run(&threads, None).await.unwrap();
        assert_eq!(threads.commands().len(), expected, "{status}");
    }
}

#[tokio::test]
async fn does_not_continue_a_run_the_user_asked_to_stop_before_the_restart() {
    let mut cut = cut_mid_turn(json!({}));
    cut["turnItems"] = json!([{
        "id": "turn-item:interrupt",
        "runId": "run:restart",
        "type": "run_interrupt_request",
    }]);
    assert_eq!(continuation_texts(&cut).await, Vec::<String>::new());
}

#[tokio::test]
async fn does_not_continue_a_cut_compact_or_logout_turn() {
    let cut_with_message = |text: &str| {
        let mut cut = cut_mid_turn(json!({}));
        cut["messages"] = json!([{ "id": "message:user", "text": text, "attachments": [] }]);
        cut
    };
    for text in ["/compact", " /LOGOUT "] {
        let texts = continuation_texts(&cut_with_message(text)).await;
        assert_eq!(texts, Vec::<String>::new(), "{text}");
    }
    let texts = continuation_texts(&cut_with_message("/compact later")).await;
    assert_eq!(texts.len(), 1);
}

#[tokio::test]
async fn carries_the_note_forward_when_its_continuation_was_cut_before_reaching_the_provider() {
    let mut projection = make_projection();
    projection["runs"] = json!([
        run_with(json!({
            "id": "run:original",
            "status": "completed",
            "activeAttemptId": "attempt:original",
            "restartCancelledBackgroundWork": [
                { "kind": "shell", "label": "sleep 25 && echo DONE" },
            ],
        })),
        run_with(json!({
            "ordinal": 2,
            "status": "cancelled",
            "restartContinuationOfRunId": "run:original",
        })),
    ]);
    projection["providerTurns"][0]["runAttemptId"] = json!("attempt:original");
    projection["providerTurns"][0]["status"] = json!("completed");
    let texts = continuation_texts(&projection).await;
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("sleep 25 && echo DONE"));
    assert!(!texts[0].contains("Continue where"));
}

#[tokio::test]
async fn a_request_allows_continuation_by_its_kind_status_and_capability() {
    for row in [
        ("user_input", "pending", "live", false),
        ("user_input", "expired", "not_resumable", false),
        ("user_input", "cancelled", "not_resumable", false),
        ("command", "pending", "live", false),
        ("command", "expired", "not_resumable", false),
        ("user_input", "resolved", "live", true),
        ("command", "cancelled", "live", true),
        ("user_input", "pending", "message", true),
        ("dynamic_tool_call", "pending", "live", true),
        ("auth_refresh", "pending", "live", true),
    ] {
        let (kind, status, capability, should_continue) = row;
        let response_capability = match capability {
            "live" => json!({ "type": capability, "providerSessionId": "session:restart" }),
            "not_resumable" => {
                json!({ "type": capability, "reason": "The server restarted." })
            }
            _ => json!({ "type": capability }),
        };
        let requests = json!([{
            "id": "request:restart",
            "nodeId": "node:restart-question",
            "providerTurnId": "turn:restart",
            "kind": kind,
            "status": status,
            "responseCapability": response_capability,
        }]);
        let mut live = make_projection();
        live["runtimeRequests"] = requests.clone();
        assert_eq!(continued_run(&live).is_some(), should_continue, "{row:?}");
        let mut cut = cut_mid_turn(json!({}));
        cut["runtimeRequests"] = requests;
        assert_eq!(
            continuation_texts(&cut).await.len(),
            usize::from(should_continue),
            "{row:?}"
        );
    }
}

#[tokio::test]
async fn does_not_wake_a_snoozed_or_settled_thread_but_continues_once_a_snooze_elapsed() {
    for (key, value) in [
        ("snoozedUntil", "2026-10-04T12:00:00.000Z"),
        ("settledOverride", "settled"),
    ] {
        let mut live = make_projection();
        live["thread"][key] = json!(value);
        assert_eq!(continued_run(&live), None, "{key}");
        let mut cut = cut_mid_turn(json!({}));
        cut["thread"][key] = json!(value);
        assert_eq!(
            continuation_texts(&cut).await,
            Vec::<String>::new(),
            "{key}"
        );
    }
    let mut live = make_projection();
    live["thread"]["snoozedUntil"] = json!("2026-10-03T11:59:00.000Z");
    assert_eq!(continued_run(&live).as_deref(), Some("run:restart"));
}

#[tokio::test]
async fn does_not_continue_a_run_waiting_on_a_secret_the_restart_closed() {
    let completed_at = "2026-10-03T10:05:00.000Z";
    let secret = |secret_status: &str, at: Option<&str>| {
        json!([{
            "type": "secret_request",
            "runId": "run:restart",
            "secretStatus": secret_status,
            "completedAt": at,
        }])
    };
    let mut live = make_projection();
    live["turnItems"] = secret("pending", None);
    assert_eq!(continued_run(&live), None);
    let mut cut = cut_mid_turn(json!({ "completedAt": completed_at }));
    cut["turnItems"] = secret("cancelled", Some(completed_at));
    assert_eq!(continuation_texts(&cut).await, Vec::<String>::new());
    cut["turnItems"] = secret("cancelled", Some("2026-10-03T10:04:59.000Z"));
    assert_eq!(continuation_texts(&cut).await.len(), 1);
}

#[tokio::test]
async fn does_not_continue_when_the_provider_turn_ended_before_the_app_run_settled() {
    for status in ["completed", "failed", "interrupted"] {
        let mut cut = cut_mid_turn(json!({}));
        cut["providerTurns"][0]["status"] = json!(status);
        assert_eq!(
            continuation_texts(&cut).await,
            Vec::<String>::new(),
            "{status}"
        );
    }
}

#[test]
fn does_not_continue_a_settled_run_whose_only_open_subagent_is_a_remote_delegated_task() {
    for status in ["completed", "waiting"] {
        let mut projection = make_projection();
        projection["runs"][0]["status"] = json!(status);
        projection["providerTurns"][0]["status"] = json!("completed");
        projection["turnItems"] = json!([{
            "id": "item:remote-delegated",
            "threadId": "thread:restart",
            "runId": "run:restart",
            "nodeId": "task:remote",
            "providerThreadId": "provider-thread:restart",
            "type": "subagent",
            "subagentId": "task:remote",
            "origin": "app_owned",
            "driver": "codex",
            "providerInstanceId": "codex",
            "childThreadId": null,
            "remoteChild": {
                "environmentId": "env:box",
                "threadId": "thread:remote-child",
                "label": "Box",
            },
            "status": "running",
            "title": "Remote task",
            "prompt": "Check remote tests",
            "result": null,
        }]);
        assert_eq!(continued_run(&projection), None, "{status}");
    }
}

fn recovered_source() -> Recovered {
    Recovered {
        thread_id: "thread:restart".to_owned(),
        source_run_id: Some("run:restart".to_owned()),
        completed_run_id: None,
    }
}

#[tokio::test]
async fn a_second_call_after_the_message_exists_dispatches_nothing_and_still_recovers_the_task() {
    let projection = Arc::new(Mutex::new(cut_mid_turn(json!({}))));
    let threads = remembering_threads(&projection);
    continue_run(&threads, None).await.unwrap();
    continue_run(&threads, None).await.unwrap();
    let commands = threads.commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0]["commandId"],
        "command:restart-continuation:run:restart"
    );
    assert_eq!(
        threads.recovered(),
        [recovered_source(), recovered_source()]
    );
}

#[tokio::test]
async fn a_refused_dispatch_still_recovers_the_task_and_a_failed_one_does_not() {
    let cause = || RunExecutionCause(json!({ "message": "refused" }));
    for (error, refused) in [
        (
            ThreadCallError::ProviderInstanceDisabled {
                project_id: "restart-project".to_owned(),
                instance_id: "codex".to_owned(),
            },
            true,
        ),
        (ThreadCallError::RuntimeModeAboveCeiling(cause()), true),
        (ThreadCallError::Failed(cause()), false),
    ] {
        let answer = error.clone();
        let threads = FakeThreads::of(records(&cut_mid_turn(json!({}))))
            .answering(move |_| Err(answer.clone()));
        let outcome = continue_run(&threads, None).await;
        assert_eq!(threads.commands().len(), 1, "{error:?}");
        if refused {
            assert_eq!(outcome, Ok(()), "{error:?}");
            assert_eq!(threads.recovered(), [recovered_source()], "{error:?}");
        } else {
            assert_eq!(outcome, Err(error.clone()), "{error:?}");
            assert!(threads.recovered().is_empty(), "{error:?}");
        }
    }
}

/// `run:restart` as the third continuation in a row, the first of them asked for at `first_at`.
fn continuation_chain(first_at: &str) -> Value {
    let link = |id: &str, ordinal: i64, of: Option<&str>, at: &str| {
        let mut run = run_with(json!({
            "id": id,
            "ordinal": ordinal,
            "activeAttemptId": format!("attempt:{id}"),
            "status": "cancelled",
            "requestedAt": at,
            "startedAt": at,
            "completedAt": at,
        }));
        if let Some(of) = of {
            run["restartContinuationOfRunId"] = json!(of);
        }
        run
    };
    let mut projection = cut_mid_turn(json!({}));
    projection["runs"] = json!([
        link("run:original", 1, None, "2026-10-03T11:00:00.000Z"),
        link("run:first", 2, Some("run:original"), first_at),
        link(
            "run:second",
            3,
            Some("run:first"),
            "2026-10-03T11:58:00.000Z"
        ),
        link("run:restart", 4, Some("run:second"), NOW_ISO),
    ]);
    projection["providerTurns"] = json!([]);
    projection
}

#[tokio::test]
async fn stops_after_three_continuations_in_a_row_within_five_minutes() {
    let within = "2026-10-03T11:56:00.000Z";
    let spread_out = "2026-10-03T11:54:00.000Z";
    for (first_at, process_loss_count, expected) in [
        (within, None, 0),
        (spread_out, None, 1),
        (within, Some(3), 1),
        (within, Some(4), 0),
    ] {
        let threads = FakeThreads::of(records(&continuation_chain(first_at)));
        continue_run(&threads, process_loss_count).await.unwrap();
        assert_eq!(
            threads.commands().len(),
            expected,
            "{first_at} {process_loss_count:?}"
        );
    }
}

struct UnreadableSettings;

impl RunExecutionServerSettings for UnreadableSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async {
            let error: BoxError = Arc::new(std::io::Error::other("unreadable settings"));
            Err(error)
        })
    }
}

#[tokio::test]
async fn unreadable_settings_dispatch_nothing_and_still_recover_the_task() {
    let threads = FakeThreads::of(records(&cut_mid_turn(json!({}))));
    continue_with(&threads, &UnreadableSettings, "run:restart", None)
        .await
        .unwrap();
    assert_eq!(threads.commands(), Vec::<Value>::new());
    assert_eq!(threads.recovered(), [recovered_source()]);
}

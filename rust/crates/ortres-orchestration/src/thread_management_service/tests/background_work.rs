use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::fixture::{FakeOrchestrator, FakeRuntime, FakeSessions, Setup, World, records, turns};
use crate::dispatch_mode_limit::{DispatchModeLimitValue, ProviderInteractionMode, RuntimeMode};
use crate::orchestrator::with_dispatch_mode_limit;
use crate::thread_management_service::{
    AwaitBackgroundTasksInput, AwaitedBackgroundTasks, BackgroundWaitReason, StopWorkflowError,
    StopWorkflowInput, StopWorkflowReason,
};

const THREAD: &str = "thread:background-wait";
const PROVIDER_THREAD: &str = "provider-thread:background-wait";
const TASK: &str = "subagent:workflow";

fn thread() -> Value {
    json!({
        "thread": {
            "id": THREAD,
            "deletedAt": null,
            "activeProviderThreadId": PROVIDER_THREAD,
            "runtimeMode": "full-access",
            "interactionMode": "default",
        },
        "runs": [{ "id": "run", "providerThreadId": PROVIDER_THREAD }],
        "providerThreads": [{
            "id": PROVIDER_THREAD,
            "driver": "claudeAgent",
            "providerInstanceId": "claudeAgent",
            "providerSessionId": "provider-session:background-wait",
            "appThreadId": THREAD,
        }],
        "subagents": [{
            "id": TASK,
            "threadId": THREAD,
            "runId": "run",
            "workflow": {},
            "status": "running",
            "origin": "provider_native",
            "driver": "claudeAgent",
            "providerInstanceId": "claudeAgent",
            "providerThreadId": null,
            "nativeTaskRef": { "nativeId": "native-task" },
        }],
    })
}

fn world(thread: Value, runtime: Option<FakeRuntime>) -> (World, Option<Arc<FakeRuntime>>) {
    let runtime = runtime.map(Arc::new);
    let setup = Setup {
        orchestrator: FakeOrchestrator::default().with_thread(records(thread)),
        sessions: FakeSessions {
            runtime: runtime.clone(),
            ..FakeSessions::default()
        },
        ..Setup::default()
    };
    (setup.build(), runtime)
}

type Marked = Result<AwaitedBackgroundTasks, BackgroundWaitReason>;

/// What the request answers, and the calls that the provider saw.
async fn await_tasks(
    runtime: Option<FakeRuntime>,
    task_ids: &[&str],
    awaited: bool,
) -> (Marked, Vec<(Value, Value)>) {
    let (world, runtime) = world(thread(), runtime);
    let input = AwaitBackgroundTasksInput {
        thread_id: THREAD.to_owned(),
        task_ids: task_ids.iter().map(|&id| id.to_owned()).collect(),
        awaited,
    };
    let marked = world.threads.await_background_tasks(&input).await;
    let calls = runtime.map_or_else(Vec::new, |runtime| runtime.calls.lock().unwrap().clone());
    (marked.map_err(|error| error.reason), calls)
}

fn tests_run() -> Option<FakeRuntime> {
    Some(FakeRuntime {
        running: vec!["tests"],
        ..FakeRuntime::default()
    })
}

fn tasks(matched: &[&str], unmatched: &[&str]) -> AwaitedBackgroundTasks {
    let owned = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect();
    AwaitedBackgroundTasks {
        matched: owned(matched),
        unmatched: owned(unmatched),
    }
}

#[tokio::test]
async fn marks_background_work_awaited_on_the_threads_active_provider_thread_with_state_live() {
    let (marked, calls) = await_tasks(tests_run(), &["tests", "finished"], true).await;
    assert_eq!(marked, Ok(tasks(&["tests"], &["finished"])));
    assert_eq!(calls, [(json!(PROVIDER_THREAD), json!(true))]);
}

#[tokio::test]
async fn marks_background_work_awaited_on_the_threads_active_provider_thread_with_state_no_match() {
    let (marked, calls) = await_tasks(tests_run(), &["finished"], true).await;
    assert_eq!(marked, Err(BackgroundWaitReason::Unmatched));
    assert_eq!(calls, [(json!(PROVIDER_THREAD), json!(true))]);
}

#[tokio::test]
async fn marks_background_work_awaited_on_the_threads_active_provider_thread_with_state_no_match_clear()
 {
    let (marked, calls) = await_tasks(tests_run(), &["finished"], false).await;
    assert_eq!(marked, Ok(tasks(&[], &["finished"])));
    assert_eq!(calls, [(json!(PROVIDER_THREAD), json!(false))]);
}

#[tokio::test]
async fn marks_background_work_awaited_on_the_threads_active_provider_thread_with_state_no_session()
{
    let (marked, calls) = await_tasks(None, &["tests", "finished"], true).await;
    assert_eq!(marked, Err(BackgroundWaitReason::Unavailable));
    assert!(calls.is_empty());
}

#[tokio::test]
async fn marks_background_work_awaited_on_the_threads_active_provider_thread_with_state_unsupported_runtime()
 {
    let runtime = FakeRuntime {
        supports_tasks: false,
        ..FakeRuntime::default()
    };
    let (marked, calls) = await_tasks(Some(runtime), &["tests", "finished"], true).await;
    assert_eq!(marked, Err(BackgroundWaitReason::Unsupported));
    assert!(calls.is_empty());
}

fn workflow() -> StopWorkflowInput {
    StopWorkflowInput {
        thread_id: THREAD.to_owned(),
        subagent_id: TASK.to_owned(),
    }
}

/// Why the workflow of a thread with this change was not stopped.
async fn refusal(
    change: impl FnOnce(&mut Value),
    runtime: Option<FakeRuntime>,
) -> StopWorkflowError {
    let mut thread = thread();
    change(&mut thread);
    let (world, _) = world(thread, runtime);
    let stopped = world.threads.stop_workflow(&workflow()).await;
    stopped.unwrap_err()
}

#[tokio::test]
async fn a_workflow_stops_through_the_session_that_runs_it() {
    let (world, runtime) = world(thread(), Some(FakeRuntime::default()));
    let stopped = world.threads.stop_workflow(&workflow()).await;
    stopped.unwrap();
    assert_eq!(
        *runtime.unwrap().calls.lock().unwrap(),
        [(json!(PROVIDER_THREAD), json!("native-task"))]
    );
}

#[tokio::test]
async fn a_workflow_that_cannot_be_stopped_says_why() {
    let live = || Some(FakeRuntime::default());
    let ended = |thread: &mut Value| thread["subagents"][0]["status"] = json!("completed");
    let error = refusal(ended, live()).await;
    assert_eq!(
        error.to_value(),
        json!({
            "_tag": "OrchestrationV2StopWorkflowError",
            "threadId": THREAD,
            "subagentId": TASK,
            "reason": "not-running",
        })
    );
    assert_eq!(error.to_string(), "This workflow is no longer running.");
    let app_owned = |thread: &mut Value| thread["subagents"][0]["origin"] = json!("app_owned");
    assert_eq!(
        refusal(app_owned, live()).await.reason,
        StopWorkflowReason::Unsupported
    );
    let deleted = |thread: &mut Value| thread["thread"]["deletedAt"] = json!("2026-01-01");
    assert_eq!(
        refusal(deleted, live()).await.reason,
        StopWorkflowReason::Unavailable
    );
    let nameless = |thread: &mut Value| thread["subagents"][0]["nativeTaskRef"] = Value::Null;
    assert_eq!(
        refusal(nameless, live()).await.reason,
        StopWorkflowReason::Unavailable
    );
    assert_eq!(
        refusal(|_| (), None).await.reason,
        StopWorkflowReason::Unavailable
    );
}

#[tokio::test]
async fn a_provider_that_never_answers_a_stop_gives_the_thread_lock_back() {
    let runtime = FakeRuntime {
        stop_hangs: true,
        ..FakeRuntime::default()
    };
    let (world, _) = world(thread(), Some(runtime));
    let threads = Arc::clone(&world.threads);
    let stopping = tokio::spawn(async move { threads.stop_workflow(&workflow()).await });
    turns().await;
    let lock = &world.threads.services.thread_dispatch;
    assert_eq!(lock.active_keys(), [THREAD]);
    world.clock.set(15_000);
    let error = stopping.await.unwrap().unwrap_err();
    assert_eq!(
        error.to_value(),
        json!({
            "_tag": "OrchestrationV2StopWorkflowError",
            "threadId": THREAD,
            "subagentId": TASK,
            "reason": "stop-failed",
            "cause": {
                "name": "TimeoutError",
                "message": "Operation timed out after '15s'",
            },
        })
    );
    assert!(lock.active_keys().is_empty());
}

#[tokio::test]
async fn a_caller_held_to_a_lower_mode_cannot_stop_the_workflow_of_a_thread_above_it() {
    let (world, runtime) = world(thread(), Some(FakeRuntime::default()));
    let refused = Arc::new(Mutex::new(None));
    let limit = DispatchModeLimitValue {
        runtime_mode: RuntimeMode::ApprovalRequired,
        interaction_mode: ProviderInteractionMode::Default,
        refused: Some(Arc::clone(&refused)),
    };
    let input = workflow();
    let stopped = with_dispatch_mode_limit(limit, world.threads.stop_workflow(&input)).await;
    assert_eq!(stopped.unwrap_err().reason, StopWorkflowReason::Unavailable);
    assert_eq!(refused.lock().unwrap().as_ref().unwrap().thread_id, THREAD);
    assert!(runtime.unwrap().calls.lock().unwrap().is_empty());
}

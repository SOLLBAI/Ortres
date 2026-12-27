use std::sync::Arc;
use std::sync::atomic::Ordering;

use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::thread_records::ProjectionRecordFilter;
use pretty_assertions::assert_eq;
use rusqlite::ffi;
use serde_json::{Value, json};

use super::fixture::{
    FakeAgentScope, FakeOrchestrator, FakeSessions, Setup, accepted, records, turns,
};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::world::World;
use crate::thread_management_service::errors::ForceStopThreadError;

const THREAD: &str = "thread:thread-management:force-stop";
const OTHER: &str = "thread:thread-management:force-stop:other";
const RUN: &str = "run:thread-management:force-stop";
const PROVIDER_THREAD: &str = "provider-thread:force-stop";

fn thread(status: &str) -> FakeOrchestrator {
    FakeOrchestrator::default().with_thread(records(json!({
        "thread": { "id": THREAD, "deletedAt": null },
        "runs": [
            { "id": RUN, "ordinal": 1, "status": status, "activeAttemptId": "attempt" },
            // A queued follow-up neither supersedes the request nor becomes the target.
            { "id": "run:queued-follow-up", "ordinal": 2, "status": "queued" },
        ],
        "providerThreads": [{
            "id": PROVIDER_THREAD,
            "appThreadId": THREAD,
            "providerSessionId": "provider-session:force-stop",
        }],
        "providerTurns": [{
            "id": "provider-turn:force-stop",
            "providerThreadId": PROVIDER_THREAD,
            "runAttemptId": "attempt",
            "status": status,
        }],
    })))
}

/// Force stops the thread and checks what became of its turn and its session.
async fn force_stop(status: &str, sessions: FakeSessions, kills: bool, expected: (Value, &[&str])) {
    let (teardowns, detached) = (
        Arc::clone(&sessions.teardowns),
        Arc::clone(&sessions.detached),
    );
    let world = Setup {
        orchestrator: thread(status),
        sessions,
        agent_scope: Arc::new(FakeAgentScope {
            kills,
            ..FakeAgentScope::default()
        }),
        ..Setup::default()
    }
    .build();
    let threads = Arc::clone(&world.threads);
    let stopping = tokio::spawn(async move { threads.force_stop_thread(THREAD, Some(RUN)).await });
    turns().await;
    world.clock.set(10_000);
    let (result, teardown) = expected;
    assert_eq!(stopping.await.unwrap().unwrap().to_value(), result);
    let orchestrator = &world.threads.services.orchestrator;
    assert_eq!(
        *orchestrator.dispatched.lock().unwrap(),
        [json!({
            "type": "thread.background-work.settle",
            "commandId": format!("server:force-stop:{RUN}:0"),
            "threadId": THREAD,
            "providerThreadId": PROVIDER_THREAD,
            "providerTurnId": "provider-turn:force-stop",
            "reason": "Force stopped by user",
        })]
    );
    if teardown.last() == Some(&"detach") {
        detached.notified().await;
    }
    assert_eq!(*teardowns.lock().unwrap(), teardown);
}

#[tokio::test]
async fn force_stop_kills_the_threads_own_agent_and_ends_its_turn() {
    let sessions = FakeSessions {
        released: Some(true),
        ..FakeSessions::default()
    };
    let result = json!({ "outcome": "killed", "sharedWithThreadIds": [] });
    force_stop("running", sessions, true, (result, &["release"])).await;
}

fn shared_process() -> FakeSessions {
    FakeSessions {
        others: vec![OTHER.to_owned()],
        released: Some(true),
        ..FakeSessions::default()
    }
}

#[tokio::test]
async fn force_stop_keeps_a_process_another_working_thread_shares_and_only_ends_this_turn() {
    let result = json!({ "outcome": "shared", "sharedWithThreadIds": [OTHER] });
    force_stop("running", shared_process(), false, (result, &["detach"])).await;
}

#[tokio::test]
async fn force_stop_still_settles_a_finished_runs_background_work_in_a_shared_process() {
    let result = json!({ "outcome": "shared", "sharedWithThreadIds": [OTHER] });
    force_stop("completed", shared_process(), false, (result, &["detach"])).await;
}

#[tokio::test]
async fn force_stop_detaches_when_a_sibling_starts_a_turn_just_before_the_session_is_released() {
    let sessions = FakeSessions {
        released: Some(false),
        ..FakeSessions::default()
    };
    let result = json!({ "outcome": "shared", "sharedWithThreadIds": [] });
    force_stop("running", sessions, false, (result, &["release", "detach"])).await;
}

#[tokio::test]
async fn force_stop_reports_a_teardown_that_has_not_finished_in_time_as_still_releasing() {
    let result = json!({ "outcome": "releasing", "sharedWithThreadIds": [] });
    force_stop(
        "running",
        FakeSessions::default(),
        false,
        (result, &["release"]),
    )
    .await;
}

#[tokio::test]
async fn force_stop_refuses_once_a_newer_run_has_started_before_killing_anything() {
    let agent_scope = Arc::new(FakeAgentScope::default());
    let world = Setup {
        orchestrator: FakeOrchestrator::default().with_thread(records(json!({
            "thread": { "id": THREAD, "deletedAt": null },
            "runs": [
                { "id": "run:stopped", "ordinal": 1, "status": "running" },
                { "id": "run:newer", "ordinal": 2, "status": "running" },
            ],
        }))),
        agent_scope: Arc::clone(&agent_scope),
        ..Setup::default()
    }
    .build();
    let stopped = world.threads.force_stop_thread(THREAD, Some("run:stopped"));
    let error = stopped.await.unwrap_err();
    assert!(error.superseded);
    assert_eq!(
        error.to_value(),
        json!({
            "_tag": "OrchestrationV2ForceStopThreadError",
            "threadId": THREAD,
            "reason": "superseded",
        })
    );
    assert!(!agent_scope.asked.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_teardown_goes_on_when_its_caller_leaves_and_ends_with_the_service() {
    let sessions = FakeSessions::default();
    let (teardowns, dropped) = (
        Arc::clone(&sessions.teardowns),
        Arc::clone(&sessions.release_dropped),
    );
    let world = Setup {
        orchestrator: thread("running"),
        sessions,
        ..Setup::default()
    }
    .build();
    let threads = Arc::clone(&world.threads);
    let stopping = tokio::spawn(async move { threads.force_stop_thread(THREAD, None).await });
    turns().await;
    stopping.abort();
    assert!(stopping.await.unwrap_err().is_cancelled());
    turns().await;
    assert_eq!(*teardowns.lock().unwrap(), ["release"]);
    assert!(!dropped.load(Ordering::SeqCst));
    drop(world);
    turns().await;
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_follow_up_that_started_on_the_session_keeps_it_without_a_detach() {
    // Settling the stopped run promotes the follow-up.
    let world = Setup {
        orchestrator: FakeOrchestrator {
            dispatch: Box::new(|orchestrator, _| {
                orchestrator.change(|records| {
                    records.runs[0]["status"] = json!("interrupted");
                    records.runs[1]["status"] = json!("starting");
                    records.runs[1]["providerThreadId"] = json!(PROVIDER_THREAD);
                });
                Ok(accepted())
            }),
            ..thread("running")
        },
        sessions: FakeSessions {
            released: Some(false),
            ..FakeSessions::default()
        },
        ..Setup::default()
    }
    .build();
    let stopped = world.threads.force_stop_thread(THREAD, Some(RUN));
    assert_eq!(stopped.await.unwrap().outcome.as_str(), "released");
}

#[tokio::test]
async fn a_thread_that_cannot_be_read_is_named_under_the_refusal() {
    let world = World::new().await;
    let read =
        world
            .orchestrator
            .get_thread_records(THREAD, &[], ProjectionRecordFilter::default());
    let missing = read.await.unwrap_err();
    let io = rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_IOERR), None);
    let failed = OrchestratorError::Projection {
        thread_id: THREAD.to_owned(),
        cause: Some(ControlReadError::read(THREAD, ReadCause::Sql(io)).into()),
    };
    for (error, cause) in [
        (
            missing,
            json!({
                "name": "ProjectionStoreThreadNotFoundError",
                "message": format!("No orchestration projection exists for thread {THREAD}."),
            }),
        ),
        (
            failed,
            json!({
                "name": "ProjectionStoreReadError",
                "message": format!("Failed to read orchestration projection for thread {THREAD}."),
                "cause": { "name": "Error", "message": "disk I/O error" },
            }),
        ),
    ] {
        assert_eq!(
            ForceStopThreadError::failed(THREAD, error).to_value(),
            json!({
                "_tag": "OrchestrationV2ForceStopThreadError",
                "threadId": THREAD,
                "cause": {
                    "name": "OrchestratorProjectionError",
                    "message":
                        format!("Failed to load orchestration projection for thread {THREAD}."),
                    "cause": cause,
                },
            })
        );
    }
}

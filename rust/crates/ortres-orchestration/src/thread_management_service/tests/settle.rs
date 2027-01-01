use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::fixture::{FakeEvents, FakeOrchestrator, accepted, over, records, signalled, turns};
use crate::dispatch_mode_limit::{DispatchModeLimitValue, ProviderInteractionMode, RuntimeMode};
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::mode_limit::{dispatch_mode_limit, with_dispatch_mode_limit};
use crate::orchestrator::prelude::text;
use crate::thread_management_service::{
    ArchiveThreadResult, SettleAfterRunInput, SettleThreadInput, SettleThreadResult,
};

const PROJECT: &str = "project:thread-management:settle-after-run";
const THREAD: &str = "thread:thread-management:settle-after-run";
const RUN: &str = "run:thread-management:settle-after-run";
const FOLLOW_UP: &str = "run:thread-management:settle-after-run:follow-up";

fn after_run() -> SettleAfterRunInput {
    SettleAfterRunInput {
        project_id: PROJECT.to_owned(),
        thread_id: THREAD.to_owned(),
        run_id: RUN.to_owned(),
    }
}

fn next_run(follow_up: &str, status: &str) -> Value {
    let started_at = (follow_up == "stopped-delegated").then_some("2026-01-01T00:00:00.000Z");
    json!({
        "id": FOLLOW_UP,
        "ordinal": 2,
        "status": status,
        "userMessageId": "follow-up",
        "startedAt": started_at,
    })
}

fn thread(status: &str, follow_up: &str) -> FakeOrchestrator {
    let moved = follow_up == "promoted-to-steer";
    let mut wake = json!({
        "id": "follow-up",
        "runId": if moved { RUN } else { FOLLOW_UP },
        "role": "user",
    });
    if follow_up.ends_with("notification") {
        wake["notification"] = json!({});
    }
    if follow_up.ends_with("delegated") {
        wake["delegatedCompletion"] = json!({});
    }
    let mut messages = vec![
        json!({ "id": "original", "runId": RUN, "role": "user" }),
        wake,
        json!({ "id": "reply", "runId": FOLLOW_UP, "role": "assistant" }),
    ];
    if follow_up == "steered-notification" {
        messages.push(json!({ "id": "user-steer", "runId": FOLLOW_UP, "role": "user" }));
    }
    FakeOrchestrator {
        events: FakeEvents::of(None),
        ..FakeOrchestrator::default()
    }
    .with_thread(records(json!({
        "thread": { "id": THREAD, "projectId": PROJECT, "deletedAt": null },
        "runs": [{ "id": RUN, "ordinal": 1, "status": status, "userMessageId": "original" }],
        "messages": messages,
    })))
}

async fn settles_after(status: &str, follow_up: &'static str) -> bool {
    let sequence = Arc::new(AtomicI64::new(0));
    let replay_rejected = Arc::new(Notify::new());
    let mut orchestrator = thread(status, follow_up);
    orchestrator.sequence = {
        let (sequence, reads) = (Arc::clone(&sequence), AtomicI64::new(0));
        Box::new(move || {
            if follow_up == "replayed-notification" && reads.fetch_add(1, Ordering::SeqCst) == 2 {
                sequence.store(1, Ordering::SeqCst);
            }
            f64::from(i32::try_from(sequence.load(Ordering::SeqCst)).unwrap())
        })
    };
    orchestrator.dispatch = {
        // The notification starts after the completed run was observed, before settlement commits.
        let raced = AtomicBool::new(false);
        let rejected = Mutex::new(None);
        let replay_rejected = Arc::clone(&replay_rejected);
        Box::new(move |orchestrator, command| {
            let command_id = text(command, "commandId").unwrap().to_owned();
            let command_type = text(command, "type").unwrap().to_owned();
            if follow_up != "none" && !raced.swap(true, Ordering::SeqCst) {
                orchestrator.change(|records| records.runs.push(next_run(follow_up, "running")));
                *rejected.lock().unwrap() = Some(command_id.clone());
                return Err(OrchestratorError::Dispatch {
                    command_id,
                    command_type,
                    cause: Some("Thread is still running".into()),
                });
            }
            if follow_up == "replayed-notification"
                && rejected.lock().unwrap().as_ref() == Some(&command_id)
            {
                replay_rejected.notify_one();
                return Err(OrchestratorError::CommandPreviouslyRejected {
                    command_id,
                    command_type,
                    detail: "Thread is still running".to_owned(),
                });
            }
            Ok(accepted())
        })
    };
    let threads = over(orchestrator).threads;
    let mut settling = {
        let threads = Arc::clone(&threads);
        tokio::spawn(async move { threads.settle_after_run(&after_run()).await })
    };
    let orchestrator = &threads.services.orchestrator;
    if follow_up != "none" {
        signalled(&orchestrator.events.subscribed, &mut settling).await;
        assert!(orchestrator.dispatched_types().is_empty());
        let ended = next_run(
            follow_up,
            match follow_up {
                "failed-notification" => "failed",
                "held-notification" => "queued",
                "promoted-to-steer" | "cancelled-delegated" | "stopped-delegated" => "cancelled",
                _ => "completed",
            },
        );
        orchestrator.change(|records| records.runs[1] = ended.clone());
        orchestrator.events.offer("run.updated", ended.clone());
        if follow_up == "replayed-notification" {
            signalled(&replay_rejected, &mut settling).await;
            assert!(orchestrator.dispatched_types().is_empty());
            sequence.store(2, Ordering::SeqCst);
            orchestrator.events.offer("run.updated", ended);
        }
    }
    settling.await.unwrap().unwrap();
    let dispatched = orchestrator.dispatched_types();
    assert!(dispatched.is_empty() || dispatched == ["thread.settle"]);
    !dispatched.is_empty()
}

#[tokio::test]
async fn settle_after_run_handles_status_with_follow_up() {
    for (status, follow_up, settles) in [
        ("completed", "none", true),
        ("failed", "none", false),
        ("interrupted", "none", false),
        ("completed", "notification", true),
        ("completed", "replayed-notification", true),
        ("completed", "delegated", true),
        ("completed", "failed-notification", false),
        ("completed", "held-notification", true),
        ("completed", "user", false),
        ("completed", "steered-notification", false),
        // Send now cancels the queued run; its message joins the run that asked to settle.
        ("completed", "promoted-to-steer", true),
        // A delegated-completion wake cancelled unstarted because the turn already took the result.
        ("completed", "cancelled-delegated", true),
        ("completed", "stopped-delegated", false),
    ] {
        assert_eq!(
            settles_after(status, follow_up).await,
            settles,
            "{status} with {follow_up} follow-up"
        );
    }
}

// The agent reads a message steered in after it asked to settle and ends on a question.
#[tokio::test]
async fn archive_after_run_archives_only_a_completed_turn() {
    for (status, archives) in [
        ("completed", true),
        ("failed", false),
        ("interrupted", false),
    ] {
        let orchestrator = thread(status, "none");
        let world = over(orchestrator);
        world.clock.set(60_000);
        world.threads.archive_after_run(&after_run()).await.unwrap();
        let dispatched = world.threads.services.orchestrator.dispatched_types();
        let expected: &[&str] = if archives { &["thread.archive"] } else { &[] };
        assert_eq!(dispatched.as_slice(), expected);
    }
}

#[tokio::test]
async fn settle_after_run_keeps_the_thread_open_after_a_steer_read_once_the_settle_was_requested() {
    for input_intent in ["steer", "promoted_queued_to_steer"] {
        let orchestrator = thread("completed", "none");
        orchestrator.change(|records| {
            records.turn_items = vec![json!({
                "runId": RUN,
                "type": "user_message",
                "inputIntent": input_intent,
                "status": "completed",
                "createdAt": "1970-01-01T00:01:30.000Z",
                "completedAt": "1970-01-01T00:01:30.000Z",
            })];
        });
        let world = over(orchestrator);
        let orchestrator = &world.threads.services.orchestrator;
        // One read after the settle was requested keeps the thread open; one read before does not.
        for (requested_at, dispatched) in [(60_000, &[][..]), (90_001, &["thread.settle"])] {
            world.clock.set(requested_at);
            let settled = world.threads.settle_after_run(&after_run()).await;
            settled.unwrap();
            assert_eq!(
                orchestrator.dispatched_types(),
                dispatched,
                "{input_intent}"
            );
        }
    }
}

#[tokio::test]
async fn a_watch_started_after_the_settle_was_requested_keeps_the_thread_open() {
    for (started_at, settles) in [
        ("1970-01-01T00:00:59.999Z", true),
        ("1970-01-01T00:01:00.000Z", false),
    ] {
        let orchestrator = thread("completed", "none");
        orchestrator.change(|records| {
            records.thread["pullRequests"] = json!([{
                "projectId": PROJECT,
                "repositoryKey": "github.com/acme/app",
                "reference": "https://github.com/acme/app/pull/1",
                "number": 1,
                "url": "https://github.com/acme/app/pull/1",
                "source": "created",
                "linkedAt": "1970-01-01T00:00:00.000Z",
                "watch": { "startedAt": started_at },
            }]);
        });
        let world = over(orchestrator);
        world.clock.set(60_000);
        let settled = world.threads.settle_after_run(&after_run()).await;
        settled.unwrap();
        let orchestrator = &world.threads.services.orchestrator;
        assert_eq!(!orchestrator.dispatched_types().is_empty(), settles);
    }
}

fn settle(by_own_agent: bool) -> SettleThreadInput {
    SettleThreadInput {
        thread_id: THREAD.to_owned(),
        command_id: "command:settle".to_owned(),
        by_own_agent,
    }
}

#[tokio::test]
async fn an_agent_settles_its_own_thread_once_its_turn_ends() {
    let mut orchestrator = thread("running", "none");
    orchestrator.events = FakeEvents::of(Some("run.updated"));
    orchestrator.shell = Some(json!({
        "id": THREAD,
        "projectId": PROJECT,
        "activeRunId": RUN,
    }));
    let threads = over(orchestrator).threads;
    let orchestrator = &threads.services.orchestrator;

    let by_a_user = threads.settle_thread(&settle(false)).await.unwrap();
    assert_eq!(by_a_user.to_value(), json!({ "sequence": 1 }));

    let own = threads.settle_thread(&settle(true)).await.unwrap();
    assert_eq!(own, SettleThreadResult::SettlesWhenTurnEnds);
    assert_eq!(own.to_value(), json!({ "settlesWhenTurnEnds": true }));
    turns().await;
    let listens = orchestrator.events.subscribed.notified().now_or_never();
    assert!(listens.is_some(), "nothing waits for the turn");
    assert_eq!(orchestrator.dispatched_types(), ["thread.settle"]);

    // The scope ends what still waits for the turn.
    let management = Arc::downgrade(&threads.management);
    drop(threads);
    turns().await;
    assert_eq!(management.strong_count(), 0);
}

#[tokio::test]
async fn an_agent_archives_its_own_thread_once_its_turn_ends() {
    let mut orchestrator = thread("running", "none");
    orchestrator.events = FakeEvents::of(Some("run.updated"));
    orchestrator.shell = Some(json!({
        "id": THREAD,
        "projectId": PROJECT,
        "activeRunId": RUN,
    }));
    let threads = over(orchestrator).threads;
    let orchestrator = &threads.services.orchestrator;

    let by_a_user = threads.archive_thread(&settle(false)).await.unwrap();
    assert_eq!(by_a_user.to_value(), json!({ "sequence": 1 }));

    let own = threads.archive_thread(&settle(true)).await.unwrap();
    assert_eq!(own, ArchiveThreadResult::ArchivesWhenTurnEnds);
    assert_eq!(own.to_value(), json!({ "archivesWhenTurnEnds": true }));
    turns().await;
    let listens = orchestrator.events.subscribed.notified().now_or_never();
    assert!(listens.is_some(), "nothing waits for the turn");
    assert_eq!(orchestrator.dispatched_types(), ["thread.archive"]);

    // The scope ends what still waits for the turn.
    let management = Arc::downgrade(&threads.management);
    drop(threads);
    turns().await;
    assert_eq!(management.strong_count(), 0);
}

#[tokio::test]
async fn the_settle_that_waits_for_the_turn_keeps_the_callers_mode_limit() {
    let mut orchestrator = thread("completed", "none");
    orchestrator.shell = Some(json!({
        "id": THREAD,
        "projectId": PROJECT,
        "activeRunId": RUN,
    }));
    let limits = Arc::new(Mutex::new(Vec::new()));
    orchestrator.dispatch = {
        let limits = Arc::clone(&limits);
        Box::new(move |_, _| {
            let limit = dispatch_mode_limit().map(|limit| limit.runtime_mode);
            limits.lock().unwrap().push(limit);
            Ok(accepted())
        })
    };
    let threads = over(orchestrator).threads;
    let limit = DispatchModeLimitValue {
        runtime_mode: RuntimeMode::ApprovalRequired,
        interaction_mode: ProviderInteractionMode::Default,
        refused: None,
    };
    let input = settle(true);
    let settling = with_dispatch_mode_limit(limit, threads.settle_thread(&input));
    settling.await.unwrap();
    turns().await;
    assert_eq!(
        *limits.lock().unwrap(),
        [Some(RuntimeMode::ApprovalRequired)]
    );
}

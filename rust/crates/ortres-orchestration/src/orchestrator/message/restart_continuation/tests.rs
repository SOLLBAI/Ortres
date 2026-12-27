#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    agent, ask_to_stop, busy, change_run, change_thread, change_turn, run_of, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, message, on, queue};
use crate::provider_runtime_recovery_service::RecoveryTrigger;

const SOURCE: &str = "run:thread:a:ordinal:1";

/// What the server sends once it runs again.
fn continuation(id: &str, source: &str) -> Value {
    let fields = json!({
        "text": "Continue where you left off.",
        "notification": {
            "source": {"kind": "system"},
            "outcome": "updated",
            "summary": "Ortres restarted and resumed this turn",
            "detail": "Continue where you left off.",
        },
        "restartContinuationOfRunId": source,
    });
    message("a", id, agent("server", fields))
}

async fn run_count(world: &World) -> usize {
    list(&world.projection("a").await, "runs").len()
}

#[tokio::test]
async fn admits_restart_continuations_once_and_rejects_a_stale_continuation_behind_newer_work() {
    let world = busy(codex()).await;
    let original = change_run(
        &world,
        1,
        json!({"status": "cancelled", "completedAt": world.iso()}),
    )
    .await;
    let cut_wake = json!({"id": "cut-wake", "ordinal": 2, "startedAt": null});
    let cut_wake = json!({
        "type": "run.created",
        "threadId": "a",
        "runId": "cut-wake",
        "payload": spread(&original, cut_wake),
    });
    world.write(vec![cut_wake]).await;

    let command = continuation("automatic", SOURCE);
    world.dispatch(&command).await.unwrap();
    world.dispatch(&command).await.unwrap();
    let admitted = world.projection("a").await;
    assert_eq!(list(&admitted, "runs").len(), 3);
    let continued = run_of(&world, "automatic").await;
    assert_eq!(continued["ordinal"], 3);
    assert_eq!(continued["restartContinuationOfRunId"], SOURCE);
    let items: Vec<&Value> = list(&admitted, "turnItems")
        .iter()
        .filter(|item| item["runId"] == continued["id"])
        .collect();
    assert!(!items.iter().any(|item| item["type"] == "user_message"));
    let told = items.iter().any(|item| {
        item["type"] == "notification"
            && item["summary"] == "Ortres restarted and resumed this turn"
            && item["detail"] == "Continue where you left off."
    });
    assert!(told);

    let stale = continuation("stale-race", SOURCE);
    world.dispatch(&stale).await.unwrap();
    let raced = world.projection("a").await;
    assert_eq!(list(&raced, "runs").len(), 3);
    assert_eq!(
        find(list(&raced, "messages"), Some("message:stale-race")),
        None
    );
}

/// `{status, kind, admitted}` of the TypeScript case.
#[tokio::test]
async fn admits_a_restart_continuation_of_a_run_that_lost_background_work() {
    for (status, kind, admitted) in [
        ("failed", "shell", false),
        ("completed", "shell", false),
        ("waiting", "shell", false),
        ("cancelled", "shell", false),
        ("completed", "watchdog-monitor", false),
        ("failed", "awaited-monitor", false),
        ("completed", "awaited-monitor", true),
        ("waiting", "awaited-monitor", true),
        ("cancelled", "awaited-monitor", true),
    ] {
        let world = busy(codex()).await;
        change_run(
            &world,
            1,
            json!({"status": status, "completedAt": world.iso()}),
        )
        .await;
        let lost = match kind {
            "shell" => json!({"kind": "shell", "label": "sleep 25"}),
            "watchdog-monitor" => json!({"kind": "monitor", "label": "sleep 25"}),
            _ => json!({"kind": "monitor", "label": "sleep 25", "awaited": true}),
        };
        let cancelled = json!({
            "type": "run.background-work-cancelled",
            "threadId": "a",
            "runId": SOURCE,
            "payload": {"runId": SOURCE, "restartCancelledBackgroundWork": [lost]},
        });
        world.write(vec![cancelled]).await;
        let command = continuation("continuation", SOURCE);
        world.dispatch(&command).await.unwrap();
        assert_eq!(world.run("a", 1).await["status"], status);
        let expected = if admitted { 2 } else { 1 };
        assert_eq!(run_count(&world).await, expected, "{status} {kind}");
    }
}

/// The TypeScript case sends the retry from a backed off effect; here it is sent at once.
#[tokio::test]
async fn restarts_a_continuation_that_failed_before_its_prompt_unless_stopped() {
    for stopped in [false, true] {
        let world = busy(codex()).await;
        let ended = |status: &str| json!({"status": status, "completedAt": world.iso()});
        change_run(&world, 1, ended("cancelled")).await;
        let first = continuation("continuation", SOURCE);
        world.dispatch(&first).await.unwrap();
        let first = run_of(&world, "continuation").await;
        let queued = queue("a", "queued", json!({}));
        world.dispatch(&queued).await.unwrap();
        world
            .failed("a", 2, json!({"class": "provider_error", "code": null}))
            .await;
        if stopped {
            ask_to_stop(&world, 2).await;
        }
        let retry = continuation("retry", required(&first, "id"));
        world.dispatch(&retry).await.unwrap();
        let expected = if stopped { 3 } else { 4 };
        assert_eq!(run_count(&world).await, expected, "stopped: {stopped}");
    }
}

/// A stored stop stands in for `thread.stop`.
#[tokio::test]
async fn thread_stop_keeps_a_restart_continuation_of_the_stopped_run_from_starting() {
    let world = busy(codex()).await;
    let ended = json!({"status": "cancelled", "startedAt": null, "completedAt": world.iso()});
    change_run(&world, 1, ended).await;
    ask_to_stop(&world, 1).await;
    let command = continuation("continuation", SOURCE);
    let result = world.dispatch(&command).await.unwrap();
    assert_eq!(World::event_types(&result), ["thread.metadata-updated"]);
    assert_eq!(run_count(&world).await, 1);
}

/// The thread was skipped by the restart before, so its continuation runs for the second time.
#[tokio::test]
async fn a_stop_between_the_recovery_and_the_worker_keeps_the_thread_stopped() {
    for (quits, stops) in [(false, true), (true, true), (false, false)] {
        let world = working(codex()).await;
        assert!(world.worked().await.is_empty());
        world.restarted_without("a").await;
        if quits {
            world.recovered(RecoveryTrigger::Shutdown).await;
        }
        world.recovered(RecoveryTrigger::Startup).await;
        assert_eq!(world.run("a", 1).await["status"], "cancelled");
        if stops {
            let stop = on("a", "thread.stop", json!({}));
            world.dispatch(&stop).await.unwrap();
        }
        let commands = world.worked().await;
        assert_eq!(commands.is_empty(), stops, "quits: {quits}");
        // What a worker that read the thread before the Stop still sends.
        world.dispatch(&continuation("late", SOURCE)).await.unwrap();
        let runs = if stops { 1 } else { 2 };
        assert_eq!(run_count(&world).await, runs, "quits: {quits}");
    }
}

#[tokio::test]
async fn a_thread_that_changed_since_the_restart_is_not_continued() {
    let world = working(codex()).await;
    let now = world.iso();
    world.ended("a", 1, "cancelled").await;
    let thread = world.thread("a").await;
    for change in [
        json!({"archivedAt": now}),
        json!({"providerInstanceId": "codex_alternate"}),
    ] {
        let id = format!("{change}");
        change_thread(&world, change).await;
        world.dispatch(&continuation(&id, SOURCE)).await.unwrap();
        assert_eq!(run_count(&world).await, 1, "{id}");
        change_thread(&world, thread.clone()).await;
    }
    let gone = continuation("gone", "run:gone");
    world.dispatch(&gone).await.unwrap();
    assert_eq!(run_count(&world).await, 1);
    let continued = continuation("continued", SOURCE);
    world.dispatch(&continued).await.unwrap();
    assert_eq!(run_count(&world).await, 2);
}

/// A turn without an attempt took the prompt of a continuation without one, so there is nothing
/// left to send.
#[tokio::test]
async fn a_turn_without_an_attempt_belongs_to_a_continuation_without_one() {
    for (attempt_id, runs) in [(Value::Null, 1), (json!("attempt:other"), 2)] {
        let world = working(codex()).await;
        change_turn(&world, json!({"runAttemptId": attempt_id})).await;
        let failed = json!({
            "status": "failed",
            "activeAttemptId": null,
            "completedAt": world.iso(),
            "restartContinuationOfRunId": "run:before",
        });
        change_run(&world, 1, failed).await;
        let retry = continuation("retry", SOURCE);
        world.dispatch(&retry).await.unwrap();
        assert_eq!(run_count(&world).await, runs, "{attempt_id}");
    }
}

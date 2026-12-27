#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::FutureExt;
use futures::future::join;
use serde_json::{Value, json};

use crate::orchestrator::CancelDelegatedTaskInput;
use crate::orchestrator::delegation::tasks::{child_of, request, task_id, working};
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, claude, on, queue};
use crate::provider_runtime_recovery_service::RecoveryTrigger;

/// How far a command gets, in turns of the runtime, before something else happens.
const POINTS: usize = 60;

/// Thread `a` whose run delegated `task:x`, and the run of the child that works on it.
async fn delegating(fields: Value) -> (World, Value) {
    let (world, run) = working().await;
    let always = json!({"completionWake": "always"});
    let command = request(&run, "x", spread(&always, fields));
    world.dispatch(&command).await.unwrap();
    world.attached(&child_of("x"), 1, json!({})).await;
    let run = world.running(&child_of("x"), 1).await;
    (world, run)
}

impl World {
    /// Ends `run` without waiting for the reactions, once others had `turns` of the runtime.
    async fn ends_after(&self, turns: usize, run: &Value) {
        for _ in 0..turns {
            tokio::task::yield_now().await;
        }
        let end = json!({"status": "completed", "completedAt": self.iso()});
        self.write_unsettled(vec![json!({
            "type": "run.updated",
            "threadId": run["threadId"],
            "runId": run["id"],
            "providerInstanceId": run["providerInstanceId"],
            "payload": spread(run, end),
        })])
        .await;
    }

    async fn restarted(&self) {
        self.advance(1000);
        let recovered = self.ends(self.orchestrator.recover_delegated_tasks()).await;
        recovered.unwrap();
        self.settled().await;
    }

    async fn x(&self) -> Value {
        self.task(&task_id("task:x")).await
    }

    /// The wake that run 1 of `a` holds.
    async fn reserved(&self) -> Value {
        self.run("a", 1).await["delegatedCompletion"]["delivery"].clone()
    }
}

#[tokio::test]
async fn a_stop_while_a_result_is_offered_keeps_the_parent_asleep() {
    let mut offered = 0;
    for turns in 0..POINTS {
        let (world, child_run) = delegating(json!({})).await;
        let parent = world.run("a", 1).await;
        let stop = on("a", "thread.stop", json!({}));
        let stopped = async {
            for _ in 0..turns {
                tokio::task::yield_now().await;
            }
            world.orchestrator.dispatch(&stop).await.unwrap();
        };
        join(world.ends_after(0, &child_run), stopped).await;
        world.settled().await;
        let wakes = world.take_continuations();
        offered += wakes.len();
        // The worker may take an offer from before the stop; its message must not start a turn.
        for wake in wakes {
            let completion = wake.delegated_completion.unwrap();
            let fields = json!({
                "createdBy": "agent",
                "creationSource": "server",
                "messageId": completion.message_id,
                "delegatedCompletion": {
                    "parentRunId": parent["id"],
                    "generation": completion.generation,
                    "taskIds": [task_id("task:x")],
                },
            });
            world.refused(&queue("a", "late", fields)).await;
        }
        world.ended("a", 1, "interrupted").await;
        world.restarted().await;
        assert!(world.take_continuations().is_empty(), "after {turns} turns");
        assert_eq!(world.reserved().await, Value::Null, "after {turns} turns");
        let runs = world.projection("a").await["runs"].take();
        assert_eq!(runs.as_array().unwrap().len(), 1, "after {turns} turns");
        assert_ne!(world.x().await["status"], "running", "after {turns} turns");
    }
    assert!((1..POINTS).contains(&offered), "{offered} offers");
}

#[tokio::test]
async fn a_task_that_ends_while_it_is_cancelled_ends_once() {
    let mut statuses = Vec::new();
    for turns in 0..POINTS {
        let (world, child_run) = delegating(json!({})).await;
        world.ended("a", 1, "completed").await;
        let task = task_id("task:x");
        let stop = on(&child_of("x"), "thread.stop", json!({}));
        let cancel = world
            .orchestrator
            .cancel_delegated_task(CancelDelegatedTaskInput {
                parent_thread_id: "a",
                task_id: task.as_str().unwrap(),
                command: &stop,
                stop_descendants: Box::new(|_| Box::pin(async { Ok(()) })),
            });
        // The end comes first in half of the cases.
        let (cancel_at, end_at) = (
            POINTS.saturating_sub(2 * turns),
            (2 * turns).saturating_sub(POINTS),
        );
        let cancel = async {
            for _ in 0..cancel_at {
                tokio::task::yield_now().await;
            }
            cancel.await
        };
        let both = join(cancel.boxed(), world.ends_after(end_at, &child_run).boxed());
        world.ends(both).await.0.unwrap();
        world.settled().await;
        let ended = world.x().await;
        assert_ne!(ended["status"], "running", "after {turns} turns");
        let wakes = world.take_continuations().len();
        assert!(wakes <= 1, "{wakes} wakes after {turns} turns");
        let told = ended["completionDelivery"]["state"] == "claimed";
        assert_eq!(told, wakes == 1, "after {turns} turns: {ended}");
        world.restarted().await;
        assert_eq!(world.x().await, ended, "after {turns} turns");
        statuses.push(ended["status"].clone());
    }
    for status in ["completed", "interrupted"] {
        assert!(statuses.contains(&json!(status)), "never {status}");
    }
}

#[tokio::test]
async fn a_restart_offers_the_wake_that_was_stored_but_not_offered() {
    let (world, child_run) = delegating(json!({})).await;
    world.ended("a", 1, "completed").await;
    world.ends_after(0, &child_run).await;
    world.settled().await;
    // Offers live in memory only, so a server that ends here loses this one.
    assert_eq!(world.take_continuations().len(), 1);
    let (reserved, task) = (world.reserved().await, world.x().await);
    assert_eq!(task["completionDelivery"]["state"], "claimed");

    world.restarted().await;
    let wakes = world.take_continuations();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].thread_id, "a");
    let completion = wakes[0].delegated_completion.as_ref().unwrap();
    assert_eq!(reserved["messageId"], json!(completion.message_id));
    assert_eq!(reserved["generation"], json!(completion.generation));
    assert_eq!(world.reserved().await, reserved);
    assert_eq!(world.x().await, task);
}

#[tokio::test]
async fn a_result_for_an_archived_or_deleted_parent_is_kept_without_a_wake() {
    for field in ["archivedAt", "deletedAt"] {
        let (world, child_run) = delegating(json!({})).await;
        world.ended("a", 1, "completed").await;
        world.set_thread("a", json!({field: world.iso()})).await;
        world.ends_after(0, &child_run).await;
        world.settled().await;
        world.restarted().await;
        assert!(world.take_continuations().is_empty(), "{field}");
        assert_eq!(world.reserved().await, Value::Null, "{field}");
        assert_eq!(world.x().await["status"], "completed", "{field}");
    }
}

#[tokio::test]
async fn a_child_whose_session_cannot_be_released_still_tells_its_parent() {
    for is_broken in [false, true] {
        let (world, child_run) = delegating(json!({"modelSelection": claude()})).await;
        world.ended("a", 1, "completed").await;
        if is_broken {
            let child = child_of("x");
            world
                .sql(&format!(
                    "UPDATE orchestration_v2_projection_provider_sessions
                     SET payload_json = 'broken' WHERE thread_id = '{child}'"
                ))
                .await;
        }
        world.ends_after(0, &child_run).await;
        world.settled().await;
        let released = world
            .rows(
                "SELECT command_id FROM orchestration_command_receipts
                 WHERE command_id LIKE 'command:system:delegated-task-release:%'",
            )
            .await;
        assert_eq!(released.is_empty(), is_broken, "{released:?}");
        assert_eq!(world.x().await["status"], "completed");
        assert_eq!(world.take_continuations().len(), 1);
    }
}

#[tokio::test]
async fn a_child_that_a_restart_skipped_tells_its_parent_once_its_continuation_ends() {
    for quits in [false, true] {
        let (world, child_run) = delegating(json!({})).await;
        let child = child_of("x");
        world.ended("a", 1, "completed").await;
        assert!(world.worked().await.is_empty());
        world.restarted_without(&child).await;
        world.restarted().await;
        assert_eq!(world.x().await["status"], "running");

        if quits {
            world.recovered(RecoveryTrigger::Shutdown).await;
        }
        world.recovered(RecoveryTrigger::Startup).await;
        assert_eq!(world.run(&child, 1).await["status"], "cancelled");
        world.restarted().await;
        let waits = world.x().await;
        assert_eq!(waits["status"], "running", "quits: {quits}");
        assert_eq!(waits["result"], Value::Null, "quits: {quits}");

        let commands = world.worked().await;
        assert_eq!(commands.len(), 1, "quits: {quits}");
        assert_eq!(commands[0]["restartContinuationOfRunId"], child_run["id"]);
        world.dispatch(&commands[0]).await.unwrap();
        world.attached(&child, 2, json!({})).await;
        let continued = world.running(&child, 2).await;
        world.restarted().await;
        assert_eq!(world.x().await["status"], "running", "quits: {quits}");
        assert!(world.take_continuations().is_empty(), "quits: {quits}");

        world.ends_after(0, &continued).await;
        world.settled().await;
        assert_eq!(world.x().await["status"], "completed", "quits: {quits}");
        assert_eq!(world.take_continuations().len(), 1, "quits: {quits}");
    }
}

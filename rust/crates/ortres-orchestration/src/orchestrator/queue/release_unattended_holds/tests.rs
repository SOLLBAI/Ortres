#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::queue::queued::agent;
use crate::orchestrator::world::{World, create, message, on};

async fn sends(world: &World, thread_id: &str, id: &str) {
    let command = message(thread_id, id, agent());
    world.dispatch(&command).await.unwrap();
    assert_eq!(world.run_of(thread_id, id).await["status"], "starting");
}

async fn queues(world: &World, id: &str, fields: Value) {
    world
        .queued("a", id, fields, json!({"queueHeld": true}))
        .await;
}

/// Thread `a` after a failure that held what waits.
async fn held() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    sends(&world, "a", "active").await;
    queues(&world, "issue", agent()).await;
    queues(&world, "user", json!({})).await;
    let failure = json!({"class": "provider_error", "code": "provider_failed"});
    world.failed("a", 1, failure).await;
    world
}

#[tokio::test]
async fn releases_held_agent_messages_once_a_later_run_completes_not_the_users() {
    let world = held().await;
    // Delivery bookkeeping rewrites an older run; the thread has not moved on.
    let active = world.run_of("a", "active").await;
    let completed = json!({"status": "completed"});
    sends(&world, "a", "tick").await;
    world.set_run(&active, completed).await;
    assert_eq!(world.run_of("a", "issue").await["queueHeld"], true);
    world.end("a", "tick", "completed").await;
    assert_eq!(world.run_of("a", "issue").await["status"], "starting");
    let user = world.run_of("a", "user").await;
    assert_eq!(user["status"], "queued");
    assert_eq!(user["queueHeld"], true);

    // A run that finishes despite a stop request does not release what the stop held.
    queues(&world, "after-stop", agent()).await;
    let issue = world.run_of("a", "issue").await;
    world.stop_requested("a", &issue).await;
    world.end("a", "issue", "completed").await;
    assert_eq!(world.run_of("a", "after-stop").await["queueHeld"], true);
    sends(&world, "a", "probe").await;
    world.end("a", "probe", "completed").await;
    assert_eq!(world.run_of("a", "after-stop").await["status"], "starting");
    assert_eq!(world.run_of("a", "user").await["queueHeld"], true);
}

#[tokio::test]
async fn a_message_of_a_scheduled_task_waits_for_nobody() {
    let world = held().await;
    queues(&world, "scheduled", json!({"scheduledTaskId": "task"})).await;
    let issue = world.run_of("a", "issue").await;
    let cancel = on("a", "queued-run.cancel", json!({"runId": issue["id"]}));
    world.dispatch(&cancel).await.unwrap();
    sends(&world, "a", "tick").await;
    world.end("a", "tick", "completed").await;
    assert_eq!(world.run_of("a", "scheduled").await["status"], "starting");
}

#[tokio::test]
async fn keeps_held_agent_messages_while_the_threads_worktree_setup_is_unresolved() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    sends(&world, "a", "setup").await;
    queues(&world, "issue", agent()).await;
    let setup = world.run_of("a", "setup").await;
    let failed = json!({
        "status": "failed",
        "workspacePreparation": {"type": "worktree", "baseRef": "main"},
        "startedAt": null,
        "completedAt": world.iso(),
    });
    // The failed setup never produced the thread's worktree.
    world.set_run(&setup, failed).await;
    world
        .set_thread("a", json!({"worktreePath": "/work/tree"}))
        .await;
    sends(&world, "a", "tick").await;
    world.set_thread("a", json!({"worktreePath": null})).await;
    world.end("a", "tick", "completed").await;
    assert_eq!(world.run_of("a", "issue").await["queueHeld"], true);
    let refused = world.refused(&on("a", "queue.resume", json!({}))).await;
    let refused = format!("{refused:?}");
    assert!(refused.contains("Retry worktree setup"), "{refused}");
    assert_eq!(world.run_of("a", "issue").await["queueHeld"], true);
}

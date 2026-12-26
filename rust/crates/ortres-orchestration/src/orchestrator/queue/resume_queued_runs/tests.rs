#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use crate::orchestrator::queue::queued::agent;
use crate::orchestrator::world::{World, create, message, on};

/// A thread with a queue that the server left before it started the next run.
async fn waiting(world: &World, thread_id: &str) {
    let [active, first, second] =
        ["active", "first", "second"].map(|id| format!("{thread_id}-{id}"));
    world.dispatch(&create(thread_id, json!({}))).await.unwrap();
    let sent = message(thread_id, &active, json!({}));
    world.dispatch(&sent).await.unwrap();
    // The reaction to the end of the run finds a held queue, and starts nothing.
    let held = json!({"queueHeld": true});
    for id in [&first, &second] {
        world.queued(thread_id, id, agent(), held.clone()).await;
    }
    world.end(thread_id, &active, "interrupted").await;
    for id in [&first, &second] {
        let run = world.run_of(thread_id, id).await;
        world.set_run(&run, json!({"queueHeld": false})).await;
    }
}

#[tokio::test]
async fn starts_one_run_on_every_thread_that_waits() {
    let world = World::new().await;
    for thread_id in ["a", "b", "archived"] {
        waiting(&world, thread_id).await;
    }
    let archived = json!({"archivedAt": world.iso()});
    world.set_thread("archived", archived).await;
    world.dispatch(&create("idle", json!({}))).await.unwrap();
    assert_eq!(world.resume().await, 2);
    assert_eq!(
        world.queue_of("a").await,
        [
            "a-active interrupted",
            "a-first starting",
            "a-second queued"
        ]
    );
    assert_eq!(
        world.queue_of("b").await,
        [
            "b-active interrupted",
            "b-first starting",
            "b-second queued"
        ]
    );
    let archived = world.run_of("archived", "archived-first").await;
    assert_eq!(archived["status"], "queued");
    // The server went down again before a provider took them.
    assert_eq!(world.resume().await, 0);
    assert_eq!(world.starts().await.len(), 5);
}

#[tokio::test]
async fn one_threads_failure_does_not_keep_the_others_from_starting() {
    let world = World::new().await;
    for thread_id in ["a", "b"] {
        waiting(&world, thread_id).await;
    }
    world
        .sql(
            "CREATE TRIGGER broken BEFORE UPDATE ON orchestration_v2_projection_runs
             WHEN NEW.thread_id = 'a'
             BEGIN SELECT RAISE(ABORT, 'broken'); END",
        )
        .await;
    assert_eq!(world.resume().await, 1);
    assert_eq!(world.run_of("a", "a-first").await["status"], "queued");
    assert_eq!(world.run_of("b", "b-first").await["status"], "starting");
    world.sql("DROP TRIGGER broken").await;
    assert_eq!(world.resume().await, 1);
    assert_eq!(world.run_of("a", "a-first").await["status"], "starting");
}

/// The answer to a held queue is the user's, not a restart's.
#[tokio::test]
async fn a_restart_leaves_a_held_queue_alone() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    let held = json!({"queueHeld": true});
    world.queued("a", "queued", json!({}), held).await;
    world.end("a", "active", "interrupted").await;
    assert_eq!(world.resume().await, 0);
    assert_eq!(
        world.queue_of("a").await,
        ["active interrupted", "queued queued held"]
    );
    let resume = on("a", "queue.resume", json!({}));
    world.dispatch(&resume).await.unwrap();
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
}

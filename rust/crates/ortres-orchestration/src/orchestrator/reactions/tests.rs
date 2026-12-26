#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use crate::orchestrator::world::{World, create, message};

/// Every run the thread ever had would be read, when only queued steers and the running run
/// matter.
#[tokio::test]
async fn a_running_provider_turn_update_reads_only_the_threads_queued_and_running_runs() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world.ended("a", 1, "completed").await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    world.running("a", 2).await;
    let turn = world.projection("a").await["providerTurns"][1].take();
    assert_eq!(turn["status"], "running");
    world
        .sql(
            "UPDATE orchestration_v2_projection_runs SET payload_json = '{\"obsolete\":true}'
             WHERE status = 'completed'",
        )
        .await;
    let orchestrator = &world.orchestrator.orchestrator;
    orchestrator
        .deliver_deferred_steers("a", &turn)
        .await
        .unwrap();
}

/// A long send or delegated bookkeeping can hold a thread's lock for long.
#[tokio::test]
async fn a_reaction_that_waits_for_one_thread_does_not_hold_up_another() {
    let world = World::new().await;
    for thread_id in ["busy", "idle"] {
        world.dispatch(&create(thread_id, json!({}))).await.unwrap();
        let message = message(thread_id, thread_id, json!({}));
        world.dispatch(&message).await.unwrap();
    }
    let reactions = &world.orchestrator.reactions;
    let ends = ["busy", "idle"].map(async |thread_id| {
        let run = world.run(thread_id, 1).await;
        let payload = crate::orchestrator::helpers::spread(
            &run,
            json!({"status": "cancelled", "completedAt": world.iso()}),
        );
        json!({"type": "run.updated", "threadId": thread_id, "runId": run["id"], "payload": payload})
    });
    let [busy, idle] = ends;
    let ended = vec![busy.await, idle.await];
    world
        .thread_dispatch
        .with_lock("busy".to_owned(), async {
            world.write_unsettled(ended).await;
            world.turns().await;
            assert_eq!(reactions.running(), 1);
        })
        .await;
    world.settled().await;
    assert_eq!(reactions.running(), 0);
}

#[tokio::test]
async fn dropping_the_orchestrator_ends_its_reactions() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sink = world.sink.clone();
    let watched = std::sync::Arc::downgrade(&world.orchestrator.orchestrator);
    drop(world);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(watched.upgrade().is_none());
    drop(sink);
}

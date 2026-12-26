#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    change_thread, declined, records, steered, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, on};

/// The TypeScript case `stop-before-decline`.
#[tokio::test]
async fn persists_a_declined_steer_without_blocking_the_worker_stop_before_decline() {
    let world = working(codex()).await;
    steered(&world, "declined", json!({})).await;
    let run = json!({"runId": "run:thread:a:ordinal:1", "holdQueue": true});
    let stop = on("a", "run.interrupt", run);
    world.dispatch(&stop).await.unwrap();
    let follow_up = declined(&world, "declined").await;
    let result = world.dispatch(&follow_up).await.unwrap();
    assert_eq!(World::event_types(&result), ["thread.metadata-updated"]);
    assert_eq!(list(&world.projection("a").await, "runs").len(), 1);
}

#[tokio::test]
async fn drops_a_declined_steer_that_no_longer_applies() {
    let world = working(codex()).await;
    steered(&world, "declined", json!({})).await;
    let follow_up = declined(&world, "declined").await;
    let orchestrator = &world.orchestrator.orchestrator;
    let applies = async |fields: Value| {
        let records = records(&world).await;
        let command = spread(&follow_up, fields);
        let applies = orchestrator.steer_follow_up_applies(&command, &records);
        applies.await.unwrap()
    };
    assert!(applies(json!({})).await);
    assert!(!applies(json!({"messageId": "message:other"})).await);
    assert!(!applies(json!({"steerFollowUpOfRunId": "run:gone"})).await);
    assert!(!applies(json!({"dispatchMode": {"type": "start_immediately"}})).await);
    let archived_at = world.iso();
    change_thread(&world, json!({"archivedAt": archived_at})).await;
    assert!(!applies(json!({})).await);
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    ask_to_stop, change_thread, records, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, queue};

/// A steer that the turn of run 1 declined. The run's own prompt stands in for the steer.
fn declined(fields: Value) -> Value {
    let command = queue(
        "a",
        "1",
        json!({
            "commandId": "declined",
            "steerFollowUpOfRunId": "run:thread:a:ordinal:1",
            "steerFollowUpAfterRunOrdinal": 1,
        }),
    );
    spread(&command, fields)
}

/// The TypeScript case `stop-before-decline`, with a stored stop.
#[tokio::test]
async fn persists_a_declined_steer_without_blocking_the_worker_stop_before_decline() {
    let world = working(codex()).await;
    ask_to_stop(&world, 1).await;
    let result = world.dispatch(&declined(json!({}))).await.unwrap();
    assert_eq!(World::event_types(&result), ["thread.metadata-updated"]);
    assert_eq!(list(&world.projection("a").await, "runs").len(), 1);
}

#[tokio::test]
async fn drops_a_declined_steer_that_no_longer_applies() {
    let world = working(codex()).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let applies = async |fields: Value| {
        let records = records(&world).await;
        let command = declined(fields);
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

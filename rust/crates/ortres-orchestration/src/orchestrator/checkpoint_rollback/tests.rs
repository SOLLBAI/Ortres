#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use crate::orchestrator::delegation::tasks::{refusal, working};
use crate::orchestrator::world::{message, on};

/// The provider's current conversation never held the turn, so it would forget other turns.
#[tokio::test]
async fn a_rollback_to_a_turn_of_an_earlier_conversation_leaves_nothing_behind() {
    let (world, _) = working().await;
    world.ended("a", 1, "completed").await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    world.running("a", 2).await;
    world.ended("a", 2, "completed").await;
    let projection = world.projection("a").await;
    let mut turn = world.row("a", "providerTurns", &json!("turn:a:1")).await;
    let current = turn["providerThreadId"].as_str().unwrap().to_owned();
    turn["providerThreadId"] = json!("provider-thread:earlier");
    world
        .write(vec![json!({
            "type": "provider-turn.updated",
            "threadId": "a",
            "payload": turn,
        })])
        .await;

    let before = world.sequence("a").await;
    let checkpoint = &projection["checkpoints"][0];
    let fields = json!({
        "scopeId": checkpoint["scopeId"],
        "checkpointId": checkpoint["id"],
        "restoreFiles": false,
    });
    let rollback = on("a", "checkpoint.rollback", fields);
    let refused = refusal(&world, &rollback).await;
    let reason = format!(
        "Cannot roll back provider thread {current} to checkpoint checkpoint:a:1: target provider \
         turn turn:a:1 belongs to provider thread provider-thread:earlier."
    );
    assert!(refused.contains(&reason), "{refused}");
    assert_eq!(world.sequence("a").await, before);
    assert!(world.effects("checkpoint.rollback:a").await.is_empty());
    let thread = world.thread("a").await;
    assert_eq!(thread.get("rollbackRequestId"), None);
}

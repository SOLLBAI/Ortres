#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::errors::CeilingRefusal;
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, WorldOptions, create, message, on};

const VISITED_AT: &str = "2026-07-24T01:00:00.000Z";

fn supervised() -> Value {
    json!({"runtimeMode": "approval-required", "interactionMode": "default"})
}

fn full_access() -> Value {
    json!({"runtimeMode": "full-access", "interactionMode": "default"})
}

fn visit() -> Value {
    on("a", "thread.visit", json!({"visitedAt": VISITED_AT}))
}

/// What `thread.runtime-mode.set` stores, or an import or an older build leaves behind a policy.
async fn set_mode(world: &World, runtime_mode: &str) {
    let thread = spread(
        &world.thread("a").await,
        json!({"runtimeMode": runtime_mode}),
    );
    let updated =
        json!({"type": "thread.runtime-mode-updated", "threadId": "a", "payload": thread});
    world.write(vec![updated]).await;
}

async fn with_ceiling() -> World {
    World::with(WorldOptions {
        max_runtime_mode: Some("auto-accept-edits"),
        ..WorldOptions::default()
    })
    .await
}

#[tokio::test]
async fn refuses_a_limited_command_on_a_thread_its_user_raised_and_records_nothing() {
    let world = World::new().await;
    world.dispatch(&create("a", supervised())).await.unwrap();
    set_mode(&world, "full-access").await;
    let refused = world.dispatch_limited(&supervised(), &visit()).await;
    let refused = refused.unwrap_err();
    assert!(
        matches!(refused, OrchestratorError::ThreadAboveModeLimit { .. }),
        "{refused}"
    );
    assert_eq!(world.thread("a").await["lastVisitedAt"], Value::Null);

    set_mode(&world, "approval-required").await;
    world
        .dispatch_limited(&supervised(), &visit())
        .await
        .unwrap();
    assert_eq!(world.thread("a").await["lastVisitedAt"], VISITED_AT);
}

#[tokio::test]
async fn refuses_the_users_own_thread_above_the_ceiling() {
    let world = with_ceiling().await;
    let refused = world.refused(&create("a", full_access())).await;
    let OrchestratorError::RuntimeModeAboveCeiling { refused: kind, .. } = &refused else {
        panic!("{refused}");
    };
    assert_eq!(*kind, CeilingRefusal::Mode);
    assert_eq!(
        refused.to_string(),
        "Acme limits threads to Auto-accept edits."
    );
    assert_eq!(world.shell("a").await, None);
    // The refusal has no receipt, so the same command goes through with a lower mode.
    world.dispatch(&create("a", supervised())).await.unwrap();
}

#[tokio::test]
async fn narrows_a_callers_limit_to_the_ceiling_inside_the_lock() {
    let world = with_ceiling().await;
    world.dispatch(&create("a", supervised())).await.unwrap();
    set_mode(&world, "full-access").await;
    let refused = world.dispatch_limited(&full_access(), &visit()).await;
    let refused = refused.unwrap_err();
    assert!(
        matches!(refused, OrchestratorError::ThreadAboveModeLimit { .. }),
        "{refused}"
    );
    assert_eq!(world.thread("a").await["lastVisitedAt"], Value::Null);
}

#[tokio::test]
async fn refuses_turns_on_a_thread_above_the_ceiling_until_its_mode_is_lowered() {
    let world = with_ceiling().await;
    world.dispatch(&create("a", supervised())).await.unwrap();
    set_mode(&world, "full-access").await;
    let first = message("a", "first", json!({}));
    let refused = world.refused(&first).await;
    let OrchestratorError::RuntimeModeAboveCeiling { refused: kind, .. } = &refused else {
        panic!("{refused}");
    };
    assert_eq!(*kind, CeilingRefusal::Turn);
    assert_eq!(
        refused.to_string(),
        "Acme limits threads to Auto-accept edits. Switch this thread's mode to continue."
    );
    assert!(list(&world.projection("a").await, "runs").is_empty());

    // The user's own housekeeping and the way back down stay open.
    world.dispatch(&visit()).await.unwrap();
    set_mode(&world, "approval-required").await;
    // Refusals record no receipt, so the same command goes through once the mode is lowered.
    world.dispatch(&first).await.unwrap();
    assert_eq!(list(&world.projection("a").await, "runs").len(), 1);
}

#[tokio::test]
async fn takes_a_limited_command_on_a_thread_with_half_an_emoji() {
    let world = World::new().await;
    world.dispatch(&create("a", supervised())).await.unwrap();
    world
        .sql(
            r#"UPDATE orchestration_v2_projection_threads
               SET payload_json = replace(payload_json, '"title":"', '"title":"\ud83d')"#,
        )
        .await;
    let stop = on("a", "thread.stop", json!({}));
    world.dispatch_limited(&supervised(), &stop).await.unwrap();
    world
        .dispatch_limited(&supervised(), &visit())
        .await
        .unwrap();
    assert_eq!(world.thread("a").await["lastVisitedAt"], VISITED_AT);
}

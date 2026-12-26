#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use super::AcceptDelegatedCompletionDelivery;
use crate::orchestrator::helpers::{list, text};
use crate::orchestrator::world::{World, create, message};

/// Thread `a` whose active run told the provider about the task `first`.
async fn told(tasks: &[(&str, &str, &str)]) -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    world.attached("a", 1, json!({})).await;
    let run = world.running("a", 1).await;
    world.delegated(&run, &["first"], tasks).await;
    world.delivery(&run, &["first"]).await;
    world
}

/// The provider took the wake. Stores what follows, and answers the parent run.
async fn accept(world: &World) -> Option<String> {
    let orchestrator = &world.orchestrator.orchestrator;
    let projection = orchestrator.read_command_projection("a", None).await;
    let projection = projection.unwrap();
    let mut events = Vec::new();
    let accepted = orchestrator
        .accept_delegated_completion_delivery(AcceptDelegatedCompletionDelivery {
            command: &json!({"commandId": "accept", "type": "notification.delivery.accept"}),
            events: &mut events,
            projection: &projection,
            message_id: "message:delivery",
            now: &world.iso(),
        })
        .await
        .unwrap();
    assert_eq!(accepted.is_none(), events.is_empty());
    // The same command may accept twice in a test, so the store gives these events new ids.
    for event in &mut events {
        event.as_object_mut().unwrap().remove("id");
    }
    if !events.is_empty() {
        world.write(events).await;
    }
    accepted
}

async fn cohort(world: &World) -> Value {
    world.run_of("a", "active").await["delegatedCompletion"].clone()
}

async fn state(world: &World, task_id: &str) -> Value {
    let task = world.row("a", "subagents", &json!(task_id)).await;
    task["completionDelivery"].clone()
}

#[tokio::test]
async fn acceptance_batches_pending_siblings_without_acknowledging_their_results() {
    let world = told(&[
        ("first", "claimed", "always"),
        ("second", "pending", "always"),
        ("third", "pending", "always"),
    ])
    .await;
    let parent = world.run_of("a", "active").await;
    let accepted = accept(&world).await;
    assert_eq!(accepted.as_deref(), text(&parent, "id"));
    assert_eq!(state(&world, "first").await["state"], "delivered");
    let next = cohort(&world).await;
    assert_eq!(next["delivery"]["taskIds"], json!(["second", "third"]));
    assert_eq!(next["delivery"]["generation"], 2);
    assert_eq!(next["nextGeneration"], 3);
    assert_ne!(next["delivery"]["messageId"], "message:delivery");
    let claimed = json!({"state": "claimed", "observedByRunId": null});
    for id in ["second", "third"] {
        assert_eq!(state(&world, id).await, claimed);
    }
    assert_eq!(accept(&world).await, None);
    assert_eq!(cohort(&world).await, next);
}

#[tokio::test]
async fn acceptance_batches_a_settled_only_sibling_once_its_spawning_run_ended() {
    let world = told(&[
        ("first", "claimed", "always"),
        ("sibling", "pending", "settled_only"),
    ])
    .await;
    world.end("a", "active", "cancelled").await;
    accept(&world).await;
    let next = cohort(&world).await;
    assert_eq!(next["delivery"]["taskIds"], json!(["sibling"]));
    assert_eq!(state(&world, "sibling").await["state"], "claimed");
}

/// The run that asked for it may still wait for the result itself.
#[tokio::test]
async fn a_settled_only_sibling_waits_for_its_live_spawning_run() {
    let world = told(&[
        ("first", "claimed", "always"),
        ("sibling", "pending", "settled_only"),
    ])
    .await;
    assert!(accept(&world).await.is_some());
    let next = cohort(&world).await;
    assert_eq!(next["delivery"], Value::Null);
    assert_eq!(next["nextGeneration"], 2);
    assert_eq!(state(&world, "sibling").await["state"], "pending");
}

#[tokio::test]
async fn an_archived_thread_reserves_no_further_wake() {
    let world = told(&[
        ("first", "claimed", "always"),
        ("second", "pending", "always"),
    ])
    .await;
    let archived = json!({"archivedAt": world.iso()});
    world.set_thread("a", archived).await;
    accept(&world).await;
    assert_eq!(state(&world, "first").await["state"], "delivered");
    assert_eq!(state(&world, "second").await["state"], "pending");
    assert_eq!(cohort(&world).await["delivery"], Value::Null);
}

#[tokio::test]
async fn a_closed_cohort_accepts_nothing() {
    let world = told(&[("first", "claimed", "always")]).await;
    let run = world.run_of("a", "active").await;
    let mut closed = cohort(&world).await;
    closed["disposition"] = json!("stopped");
    let closed = json!({"delegatedCompletion": closed});
    world.set_run(&run, closed).await;
    assert_eq!(accept(&world).await, None);
    let projection = world.projection("a").await;
    assert_eq!(list(&projection, "subagents").len(), 1);
    assert_eq!(state(&world, "first").await["state"], "claimed");
}

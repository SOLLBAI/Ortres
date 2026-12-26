#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::world::{World, create, on};

#[tokio::test]
async fn commits_the_recorded_creation_and_replays_its_receipt_without_planning_again() {
    let world = World::new().await;
    let recorded: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/golden/orchestration_writes/thread-create-acp.json"
    ))
    .unwrap();
    let command = &recorded["command"];
    let first = world.dispatch(command).await.unwrap();
    let replay = world.dispatch(command).await.unwrap();
    assert_eq!(World::event_types(&first), ["thread.created"]);
    let event = &first.stored_events[0]["event"];
    let now = &event["occurredAt"];
    let payload = spread(
        &recorded["event"]["payload"],
        json!({"createdAt": now, "updatedAt": now}),
    );
    let expected = spread(
        &recorded["event"],
        json!({"id": event["id"], "occurredAt": now, "payload": payload}),
    );
    assert_eq!(*event, expected);
    assert_eq!(replay.stored_events, first.stored_events);
    assert_eq!(replay.sequence, first.sequence);
}

async fn rejects_thread_create_for_an_existing_id(deleted: bool) {
    let world = World::new().await;
    let native = json!({"ref": {"driver": "codex", "nativeId": "native", "strength": "strong"}});
    let original = create("a", json!({"importedNativeThread": native}));
    world.dispatch(&original).await.unwrap();
    if deleted {
        let delete = on("a", "thread.delete", json!({}));
        world.dispatch(&delete).await.unwrap();
    }
    let before = world.thread("a").await;
    assert!(before["activeProviderThreadId"].is_string());
    assert_eq!(!before["deletedAt"].is_null(), deleted);
    let sequence = world.sequence("a").await;

    let duplicate = create(
        "a",
        json!({"commandId": "duplicate", "title": "Replacement"}),
    );
    let refused = world.refused(&duplicate).await;
    assert!(matches!(
        refused,
        OrchestratorError::ThreadAlreadyExists { .. }
    ));
    assert_eq!(
        refused.to_string(),
        "Thread a already exists. Use a new thread id."
    );
    assert_eq!(world.thread("a").await, before);
    assert_eq!(world.sequence("a").await, sequence);

    let retried = world.refused(&duplicate).await;
    let OrchestratorError::CommandPreviouslyRejected { detail, .. } = retried else {
        panic!("{retried}");
    };
    assert_eq!(detail, refused.to_string());
}

#[tokio::test]
async fn rejects_thread_create_for_a_live_id() {
    rejects_thread_create_for_an_existing_id(false).await;
}

#[tokio::test]
async fn rejects_thread_create_for_a_deleted_id() {
    rejects_thread_create_for_an_existing_id(true).await;
}

#[tokio::test]
async fn replays_a_thread_create_receipt_without_changing_the_thread() {
    let world = World::new().await;
    let command = create("a", json!({}));
    let original = world.dispatch(&command).await.unwrap();
    let before = world.thread("a").await;
    let replayed = world.dispatch(&command).await.unwrap();
    // Marked so callers can distinguish an idempotent replay from a new create.
    assert!(replayed.replayed && !original.replayed);
    assert_eq!(replayed.sequence, original.sequence);
    assert_eq!(replayed.stored_events, original.stored_events);
    assert_eq!(world.thread("a").await, before);
    assert_eq!(world.sequence("a").await, original.sequence);
}

/// `thread.create` with an initial message is one transaction: the thread, and its first run.
#[tokio::test]
async fn a_thread_created_with_a_message_starts_its_first_run() {
    let world = World::new().await;
    let initial_message = json!({"messageId": "message:1", "text": "Fix it", "attachments": []});
    let command = create("a", json!({"initialMessage": initial_message}));
    let result = world.dispatch(&command).await.unwrap();
    assert_eq!(World::event_types(&result)[0], "thread.created");
    let run = world.run("a", 1).await;
    assert_eq!(text(&run, "status"), Some("starting"));
    assert_eq!(run["userMessageId"], "message:1");
    let effects = world.effects("create:a").await;
    assert!(!effects.is_empty());
}

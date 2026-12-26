#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, on};

/// Thread `a` as `thread.archive` leaves it, without that command.
async fn archived(world: &World) -> Value {
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let thread = world.thread("a").await;
    let thread = spread(&thread, json!({"archivedAt": world.iso()}));
    let event = json!({"type": "thread.archived", "threadId": "a", "payload": thread});
    world.write(vec![event]).await;
    world.thread("a").await
}

#[tokio::test]
async fn unarchiving_clears_the_archive_time_and_touches_the_thread() {
    let world = World::new().await;
    let before = archived(&world).await;

    let result = world
        .dispatch(&on("a", "thread.unarchive", json!({})))
        .await
        .unwrap();

    assert_eq!(World::event_types(&result), ["thread.unarchived"]);
    let event = &result.stored_events[0]["event"];
    assert_eq!(event["providerInstanceId"], "codex");
    let now = world.iso();
    assert_eq!(event["occurredAt"], json!(now));
    assert_eq!(
        event["payload"],
        spread(&before, json!({"archivedAt": null, "updatedAt": now}))
    );
    assert_eq!(world.thread("a").await, event["payload"]);
    assert!(world.effects("thread.unarchive:a").await.is_empty());
}

#[tokio::test]
async fn refuses_to_unarchive_a_thread_that_is_not_archived() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sequence = world.sequence("a").await;

    let command = on("a", "thread.unarchive", json!({}));
    let refused = world.refused(&command).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is not archived.".to_owned())
    );
    assert_eq!(world.sequence("a").await, sequence);
}

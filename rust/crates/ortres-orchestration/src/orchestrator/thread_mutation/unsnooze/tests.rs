#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on};

const SNOOZED_UNTIL: &str = "2099-07-25T09:00:00.000Z";

/// Thread `a` as `thread.snooze` leaves it, without that command.
async fn snooze(world: &World) -> Value {
    let thread = world.thread("a").await;
    let changes = json!({"snoozedUntil": SNOOZED_UNTIL, "snoozedAt": world.iso()});
    let payload = spread(&thread, changes);
    let event = json!({"type": "thread.snoozed", "threadId": "a", "payload": payload});
    world.write(vec![event]).await;
    world.thread("a").await
}

fn wake(command_id: &str) -> Value {
    on(
        "a",
        "thread.unsnooze",
        json!({"commandId": command_id, "reason": "user"}),
    )
}

/// The `thread.unsnooze` steps of "carries snooze, settle and title state through the V2 shell
/// projection" and of the recorded "snoozes and wakes".
#[tokio::test]
async fn wakes_a_snoozed_thread_once() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let before = snooze(&world).await;

    let result = world.dispatch(&wake("wake")).await.unwrap();

    assert_eq!(World::event_types(&result), ["thread.unsnoozed"]);
    let now = world.iso();
    let awake = result.stored_events[0]["event"]["payload"].clone();
    let expected = json!({
        "snoozedUntil": null,
        "snoozedAt": null,
        "lastSnoozeWakeAt": now,
        "updatedAt": now,
    });
    assert_eq!(awake, spread(&before, expected));
    assert!(world.effects("wake").await.is_empty());

    let again = world.dispatch(&wake("wake-again")).await.unwrap();
    assert_eq!(World::event_types(&again), ["thread.unsnoozed"]);
    assert_eq!(again.stored_events[0]["event"]["payload"], awake);
}

/// A thread that was never snoozed gets no `lastSnoozeWakeAt`.
#[tokio::test]
async fn leaves_a_thread_that_never_snoozed_as_it_was() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let before = world.thread("a").await;

    let result = world.dispatch(&wake("wake")).await.unwrap();

    let after = &result.stored_events[0]["event"]["payload"];
    let expected = json!({"snoozedUntil": null, "snoozedAt": null});
    assert_eq!(*after, spread(&before, expected));
}

/// The `thread.unsnooze` step of "only user messages block snooze with a queued %s run".
#[tokio::test]
async fn waking_keeps_the_runs_as_they_were() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    snooze(&world).await;
    let runs = world.projection("a").await["runs"].clone();

    world.dispatch(&wake("wake")).await.unwrap();

    assert_eq!(world.thread("a").await["snoozedUntil"], Value::Null);
    assert_eq!(world.projection("a").await["runs"], runs);
}

#[tokio::test]
async fn refuses_to_unsnooze_an_archived_thread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let thread = world.thread("a").await;
    let payload = spread(&thread, json!({"archivedAt": world.iso()}));
    let event = json!({"type": "thread.archived", "threadId": "a", "payload": payload});
    world.write(vec![event]).await;
    let sequence = world.sequence("a").await;

    let refused = world.refused(&wake("wake")).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is archived.".to_owned())
    );
    assert_eq!(world.sequence("a").await, sequence);
}

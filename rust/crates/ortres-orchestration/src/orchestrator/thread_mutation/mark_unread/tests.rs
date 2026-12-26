#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on};

/// Thread `a` with a completed run, snoozed for `minutes`. Answers when the run completed.
async fn completed_and_snoozed(world: &World, minutes: i64) -> (i64, String) {
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.run("a", 1).await;
    let completed_at = world.clock_millis() + 1000;
    let now = format_iso_millis(completed_at);
    let ended = spread(&run, json!({"status": "completed", "completedAt": now}));
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": ended,
    });
    world.write(vec![event]).await;
    let until = format_iso_millis(world.clock_millis() + 1000 + minutes * 60_000);
    let fields = json!({"snoozedUntil": until});
    world
        .dispatch(&on("a", "thread.snooze", fields))
        .await
        .unwrap();
    (completed_at, until)
}

fn visit(visited_at: &str) -> Value {
    on("a", "thread.visit", json!({"visitedAt": visited_at}))
}

fn mark_unread() -> Value {
    on("a", "thread.mark-unread", json!({}))
}

/// "mark unread retires an expired snooze so a dismissed wake stays dismissed".
#[tokio::test]
async fn retires_an_expired_snooze() {
    let world = World::new().await;
    let (completed_at, until) = completed_and_snoozed(&world, 1).await;
    world.advance(120_000);
    world.dispatch(&visit(&until)).await.unwrap();
    let dismissed = world.thread("a").await;
    assert_eq!(dismissed["lastVisitedAt"], until);

    world.dispatch(&mark_unread()).await.unwrap();
    let expected = json!({
        "lastVisitedAt": format_iso_millis(completed_at - 1),
        "snoozedUntil": null,
        "snoozedAt": null,
        "lastSnoozeWakeAt": until,
    });
    assert_eq!(world.thread("a").await, spread(&dismissed, expected));
}

/// "mark unread leaves a future snooze untouched".
#[tokio::test]
async fn leaves_a_future_snooze() {
    let world = World::new().await;
    let (completed_at, _) = completed_and_snoozed(&world, 60).await;
    world.advance(60_000);
    let now = world.iso();
    world.dispatch(&visit(&now)).await.unwrap();
    let visited = world.thread("a").await;
    assert!(visited["snoozedUntil"].is_string());

    world.dispatch(&mark_unread()).await.unwrap();
    let expected = json!({"lastVisitedAt": format_iso_millis(completed_at - 1)});
    assert_eq!(world.thread("a").await, spread(&visited, expected));
}

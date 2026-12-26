#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::stop::test_fixture::{items, queued, runs, working};
use crate::orchestrator::world::{World, on};

fn unresponsive(run: &Value, id: &str) -> Value {
    let fields = json!({
        "commandId": id,
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": "turn:a:1",
    });
    on("a", "thread.interrupt.unresponsive", fields)
}

/// `ThreadStop`: "an unanswered Stop is flagged until Force stop ends the run with its own reason".
#[tokio::test]
async fn an_unanswered_stop_is_flagged_until_force_stop_ends_the_run_with_its_own_reason() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    queued(&world, "a", json!({})).await;
    // Nothing was asked of the provider yet.
    let early = world.dispatch(&unresponsive(&run, "early")).await.unwrap();
    assert!(early.stored_events.is_empty());

    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    world.dispatch(&unresponsive(&run, "first")).await.unwrap();
    let flagged = world.projection("a").await;
    let requests = items(&flagged, "run_interrupt_request");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["unresponsiveAt"], json!(world.iso()));
    assert_eq!(runs(&world, "a").await, ["running", "queued:held"]);
    let twice = world.dispatch(&unresponsive(&run, "twice")).await.unwrap();
    assert!(twice.stored_events.is_empty());

    let settle = json!({
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": "turn:a:1",
        "reason": "Force stopped by user",
    });
    let settle = on("a", "thread.background-work.settle", settle);
    world.dispatch(&settle).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
    let settled = world.projection("a").await;
    let results = items(&settled, "run_interrupt_result");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["message"], "Force stopped by user");

    // A provider confirming late changes nothing once the run has ended.
    let late = world.dispatch(&unresponsive(&run, "late")).await.unwrap();
    assert!(late.stored_events.is_empty());
}

#[tokio::test]
async fn a_turn_that_is_not_there_changes_nothing() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    let mut command = unresponsive(&run, "unknown");
    command["providerTurnId"] = json!("turn:unknown");
    let unknown = world.dispatch(&command).await.unwrap();
    assert!(unknown.stored_events.is_empty());
}

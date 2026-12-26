#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on, queue};

/// Thread `a` whose turn asks for a secret, and the run.
async fn asked() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.running("a", 1).await;
    let open = record(&run, "open", json!({}));
    world.dispatch(&open).await.unwrap();
    (world, run)
}

/// `secret_request.record` of `card:secret` as `run` asks for it.
fn record(run: &Value, id: &str, fields: Value) -> Value {
    let command = on(
        "a",
        "secret_request.record",
        json!({
            "commandId": format!("record:{id}"),
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "turnItemId": "card:secret",
            "label": "Booking details",
            "reason": "To check the passenger in.",
            "secretStatus": "pending",
        }),
    );
    spread(&command, fields)
}

async fn card(world: &World) -> Value {
    world.row("a", "turnItems", &json!("card:secret")).await
}

async fn cause(world: &World, command: &Value) -> String {
    match world.refused(command).await {
        OrchestratorError::Dispatch {
            cause: Some(cause), ..
        } => cause.to_string(),
        error => panic!("{error}"),
    }
}

/// `run` under a new root and attempt, as a steer that restarts the turn leaves it.
async fn steered(world: &World, run: &Value) {
    let attempt = world.row("a", "attempts", &run["activeAttemptId"]).await;
    let restarted = json!({
        "id": "attempt:steered",
        "attemptOrdinal": 2,
        "rootNodeId": "node:steered",
        "providerTurnId": null,
        "reason": "steering_restart",
        "status": "pending",
        "startedAt": null,
    });
    world
        .write(vec![json!({
            "type": "run-attempt.created",
            "threadId": "a",
            "runId": run["id"],
            "payload": spread(&attempt, restarted),
        })])
        .await;
    let fields = json!({
        "rootNodeId": "node:steered",
        "activeAttemptId": "attempt:steered",
        "status": "starting",
    });
    world.set_run(run, fields).await;
}

/// A pending card must stay closable: the call that opened it only ever carries the card's own
/// node, so rejecting that node wedges the card open for ever.
#[tokio::test]
async fn closes_a_secret_card_recorded_under_an_earlier_root_after_a_steering_restart() {
    let (world, run) = asked().await;
    let opened = card(&world).await;
    assert_eq!(opened["secretStatus"], "pending");
    assert_eq!(opened["status"], "waiting");
    assert_eq!(opened["providerTurnId"], "turn:a:1");

    // The user steers while the card waits: the run's root moves to a new attempt.
    steered(&world, &run).await;

    // The waiting call only carries the card's own node; closing must still work.
    let close = record(&run, "close", json!({"secretStatus": "cancelled"}));
    world.dispatch(&close).await.unwrap();
    let cancelled = card(&world).await;
    assert_eq!(cancelled["secretStatus"], "cancelled");
    assert_eq!(cancelled["status"], "cancelled");
    // Closing through the card's own node keeps the identity it was asked with, even though the
    // run's active attempt has no provider turn of its own.
    assert_eq!(cancelled["nodeId"], run["rootNodeId"]);
    assert_eq!(cancelled["providerTurnId"], "turn:a:1");
    assert_eq!(cancelled["ordinal"], opened["ordinal"]);
    assert_eq!(cancelled["startedAt"], opened["startedAt"]);

    // A new card may not be opened under the stale root.
    let stale = record(&run, "stale-open", json!({"turnItemId": "card:stale"}));
    let expected = format!(
        "Node {} is not the root of run {}.",
        run["rootNodeId"].as_str().unwrap(),
        run["id"].as_str().unwrap()
    );
    assert_eq!(cause(&world, &stale).await, expected);
}

#[tokio::test]
async fn an_answered_card_keeps_its_first_answer() {
    let (world, run) = asked().await;
    let asked_again = record(&run, "retry", json!({"label": "Another label"}));
    let before = card(&world).await;
    world.dispatch(&asked_again).await.unwrap();
    assert_eq!(card(&world).await, before);

    let saved = record(&run, "saved", json!({"secretStatus": "saved"}));
    world.dispatch(&saved).await.unwrap();
    let answered = card(&world).await;
    assert_eq!(answered["status"], "completed");
    assert_eq!(answered["completedAt"], world.iso());
    for (id, status) in [("late", "declined"), ("reopen", "pending")] {
        let late = record(&run, id, json!({"secretStatus": status}));
        world.dispatch(&late).await.unwrap();
        assert_eq!(card(&world).await, answered, "{id}");
    }
}

#[tokio::test]
async fn only_a_saved_secret_brings_a_snoozed_thread_back() {
    for (status, wakes) in [("saved", true), ("declined", false)] {
        let (world, run) = asked().await;
        let snoozed = json!({"snoozedUntil": "2027-01-01T00:00:00.000Z", "snoozedAt": world.iso()});
        world.set_thread("a", snoozed).await;
        let answer = record(&run, status, json!({"secretStatus": status}));
        let answered = world.dispatch(&answer).await.unwrap();
        let mut expected = vec!["turn-item.updated"];
        if wakes {
            expected.insert(0, "thread.unsnoozed");
        }
        assert_eq!(World::event_types(&answered), expected);
        let thread = world.thread("a").await;
        assert_eq!(thread["snoozedUntil"].is_null(), wakes);
        assert_eq!(thread["snoozedAt"].is_null(), wakes);
    }
}

#[tokio::test]
async fn refuses_a_card_of_another_run() {
    let (world, run) = asked().await;
    let missing = record(&run, "missing", json!({"runId": "none"}));
    assert_eq!(cause(&world, &missing).await, "Run none was not found.");
    world.dispatch(&queue("a", "2", json!({}))).await.unwrap();
    let other = world.run("a", 2).await;
    let taken = record(&other, "taken", json!({"secretStatus": "saved"}));
    assert_eq!(
        cause(&world, &taken).await,
        "Secret request card:secret belongs to another run."
    );
    assert_eq!(card(&world).await["secretStatus"], "pending");
}

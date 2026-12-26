#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use super::progress_after_turn;
use crate::orchestrator::helpers::{DELEGATED_CHILD_RUN_WINDOW, spread};
use crate::orchestrator::world::{World, create, message};

/// A thread with one finished run, and the run.
async fn finished_child() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    let run = world.ended("a", 1, "completed").await;
    (world, run)
}

/// Stores `count` runs after `run`, each changed by `fields`.
async fn add_runs(world: &World, run: &Value, count: u32, fields: &Value) {
    let runs = (2..2 + count).map(|ordinal| {
        let id = format!("run:{ordinal}");
        let times = json!({"id": id, "ordinal": ordinal, "completedAt": world.iso()});
        let run = spread(&spread(run, times), fields.clone());
        json!({"type": "run.created", "threadId": "a", "runId": id, "payload": run})
    });
    world.write(runs.collect()).await;
}

#[tokio::test]
async fn reads_every_run_when_the_result_ended_before_the_window() {
    let (world, run) = finished_child().await;
    let rolled_back = json!({"status": "rolled_back"});
    add_runs(&world, &run, DELEGATED_CHILD_RUN_WINDOW + 1, &rolled_back).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let read = orchestrator.read_delegated_child_controls("a", &[]).await;
    let read = read.unwrap();
    assert_eq!(read.progress["state"], "result_available");
    assert_eq!(read.progress["resultRun"]["id"], run["id"]);
    assert_eq!(read.controls.runs_floor, None);
}

#[tokio::test]
async fn reads_the_message_of_a_held_run() {
    let (world, run) = finished_child().await;
    let held =
        json!({"status": "queued", "queueHeld": true, "completedAt": null, "startedAt": null});
    add_runs(&world, &run, 1, &held).await;
    let mut message = world.projection("a").await["messages"][0].take();
    message["id"] = json!("message:held");
    message["runId"] = json!("run:2");
    let updated = json!({"type": "message.updated", "threadId": "a", "payload": message});
    world.write(vec![updated]).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let read = orchestrator.read_delegated_child_controls("a", &[]).await;
    let read = read.unwrap();
    assert_eq!(read.progress["onlyAwaitsUserRun"], true);
}

#[tokio::test]
async fn a_waiting_run_has_ended_its_turn() {
    let (world, run) = finished_child().await;
    let waiting = spread(&run, json!({"status": "waiting"}));
    let updated =
        json!({"type": "run.updated", "threadId": "a", "runId": run["id"], "payload": waiting});
    world.write(vec![updated]).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let child = orchestrator.read_all_delegated_child_controls("a").await;
    let child = child.unwrap().records;
    let progress = progress_after_turn(&child);
    assert_eq!(progress["resultRun"]["id"], run["id"]);
}

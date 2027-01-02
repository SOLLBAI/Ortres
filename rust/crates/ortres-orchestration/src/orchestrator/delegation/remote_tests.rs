#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use super::tasks::{refusal, remote_child, remote_request, task_id, working};
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, message};

fn on_task(command_type: &str, id: &str, fields: Value) -> Value {
    let command = json!({
        "type": command_type,
        "commandId": id,
        "parentThreadId": "a",
        "taskId": task_id("remote:x"),
    });
    spread(&command, fields)
}

fn report(id: &str, fields: Value) -> Value {
    let end = json!({"status": "completed", "result": "Late"});
    on_task("delegated_task.remote.complete", id, spread(&end, fields))
}

fn stop(id: &str) -> Value {
    on_task("delegated_task.remote.stop", id, json!({}))
}

/// `a` whose remote task `x` has its result, stored without the delivery to `a`.
async fn finished(remote: Value) -> (World, Value) {
    let (world, run) = working().await;
    let asked = remote_request(&run, "x", json!({}));
    world.dispatch(&asked).await.unwrap();
    let id = task_id("remote:x");
    let end = json!({
        "status": "completed",
        "result": "Done",
        "completedAt": world.iso(),
        "remoteChild": spread(&remote_child(), remote),
    });
    let payload = spread(&world.task(&id).await, end);
    let event = json!({
        "type": "subagent.updated",
        "threadId": "a",
        "runId": run["id"],
        "nodeId": id,
        "payload": payload,
    });
    world.write(vec![event]).await;
    (world, run)
}

async fn owed(world: &World) -> (Value, Value) {
    let task = world.task(&task_id("remote:x")).await;
    assert_eq!(task["result"], "Done");
    assert_eq!(task["status"], "completed");
    let child = &task["remoteChild"];
    (child["stoppedThere"].clone(), child["stopCount"].clone())
}

/// A stop that is owed ends only with the answer to the last one that was asked for.
#[tokio::test]
async fn an_owed_stop_is_settled_by_its_own_answer_only() {
    let (world, _) = finished(json!({"stoppedThere": true})).await;
    world.dispatch(&stop("stop:1")).await.unwrap();
    // The retry of a stop is the same stop.
    world.dispatch(&stop("stop:1")).await.unwrap();
    assert_eq!(owed(&world).await, (json!(false), json!(1)));
    world.dispatch(&stop("stop:2")).await.unwrap();
    assert_eq!(owed(&world).await, (json!(false), json!(2)));

    let stale = [
        json!({"stoppedThere": "stopped"}),
        json!({"stoppedThere": "stopped", "stopCount": 1}),
        // A run that ended by itself is not the stop that is owed.
        json!({"stoppedThere": "ran-out"}),
        json!({"stoppedThere": "ran-out", "stopCount": 2}),
    ];
    for (index, fields) in stale.into_iter().enumerate() {
        let late = report(&format!("stale:{index}"), fields.clone());
        let refused = refusal(&world, &late).await;
        assert_eq!(refused, "Command produced no domain events.", "{fields}");
        assert_eq!(owed(&world).await, (json!(false), json!(2)));
    }

    let current = json!({"stoppedThere": "stopped", "stopCount": 2});
    world
        .dispatch(&report("current", current.clone()))
        .await
        .unwrap();
    assert_eq!(owed(&world).await, (json!(true), json!(2)));
    let repeated = refusal(&world, &report("repeated", current)).await;
    assert_eq!(repeated, "Command produced no domain events.");
}

/// A Stop here read the task before its result landed.
#[tokio::test]
async fn a_stop_that_loses_the_race_to_the_result_is_owed() {
    let (world, _) = finished(json!({})).await;
    let stopped = json!({"status": "interrupted", "result": "Stopped with its parent."});
    world.dispatch(&report("lost", stopped)).await.unwrap();
    assert_eq!(owed(&world).await, (json!(false), json!(1)));
}

/// A cancel confirmed here already told the parent; only a task that ends on its own wakes it.
#[tokio::test]
async fn a_cancel_from_here_records_the_task_without_waking_the_parent() {
    let (world, run) = working().await;
    for id in ["x", "y"] {
        world
            .dispatch(&remote_request(&run, id, json!({})))
            .await
            .unwrap();
    }
    world.ended("a", 1, "completed").await;
    world.settled().await;
    let cancelled = on_task(
        "delegated_task.remote.complete",
        "cancel-x",
        json!({"status": "cancelled", "result": "Cancelled.", "stoppedThere": "stopped"}),
    );
    world.dispatch(&cancelled).await.unwrap();
    let task = world.task(&task_id("remote:x")).await;
    assert_eq!(task["status"], "cancelled");
    assert_eq!(task["completionDelivery"]["state"], "disposed");
    assert!(world.take_continuations().is_empty());

    let done = json!({
        "type": "delegated_task.remote.complete",
        "commandId": "done-y",
        "parentThreadId": "a",
        "taskId": task_id("remote:y"),
        "status": "completed",
        "result": "Done",
    });
    world.dispatch(&done).await.unwrap();
    world.settled().await;
    let task = world.task(&task_id("remote:y")).await;
    assert_eq!(task["status"], "completed");
    assert_eq!(task["completionDelivery"]["state"], "claimed");
    assert_eq!(world.take_continuations().len(), 1);
}

/// A finished task there may be followed up after the parent's turn, as a child here is; any other
/// request needs a turn that works.
#[tokio::test]
async fn a_remote_follow_up_belongs_to_the_run_that_worked_last() {
    let (world, run) = finished(json!({})).await;
    world.ended("a", 1, "completed").await;
    let elsewhere = json!({"remoteChild": spread(&remote_child(), json!({"threadId": "other"}))});
    let not_active = format!("Parent run {} is not active.", run["id"].as_str().unwrap());
    let refused = refusal(&world, &remote_request(&run, "other", elsewhere)).await;
    assert_eq!(refused, not_active);

    let again = remote_request(&run, "again", json!({"title": "Once more"}));
    world.dispatch(&again).await.unwrap();
    let task = world.task(&task_id("remote:again")).await;
    assert_eq!(task["runId"], run["id"]);
    assert_eq!(task["status"], "running");
    assert_eq!(task["childThreadId"], Value::Null);
    assert_eq!(task["remoteChild"], remote_child());
    assert_eq!(world.shell("on-the-box").await, None);

    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    let late = remote_request(&run, "late", json!({}));
    assert_eq!(refusal(&world, &late).await, not_active);
}

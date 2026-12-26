#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::world::{World, create, message};

/// Thread `a` with an active run that delegated `tasks`, and `told` in its wake.
async fn parent(told: &[&str], tasks: &[(&str, &str, &str)]) -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    world.attached("a", 1, json!({})).await;
    let run = world.running("a", 1).await;
    world.delegated(&run, told, tasks).await;
    let run = world.run("a", 1).await;
    (world, run)
}

fn command(verb: &str, id: &str, task_id: &str, fields: Value) -> Value {
    let mut command = json!({
        "type": format!("delegated_task.completion-delivery.{verb}"),
        "commandId": id,
        "parentThreadId": "a",
        "taskId": task_id,
    });
    for (field, value) in fields.as_object().unwrap() {
        command[field] = value.clone();
    }
    command
}

fn acknowledge(id: &str, task_id: &str, run: &Value) -> Value {
    let observer = json!({"observedByRunId": run["id"]});
    command("acknowledge", id, task_id, observer)
}

/// The task that the command stored.
fn stored_task(result: &OrchestratorV2DispatchResult) -> Value {
    assert_eq!(World::event_types(result), ["subagent.updated"]);
    result.stored_events[0]["event"]["payload"].clone()
}

#[tokio::test]
async fn treats_repeated_acknowledge_and_dispose_with_distinct_command_ids_as_successful_no_ops() {
    let (world, run) = parent(&[], &[("task", "delivered", "always")]).await;
    let first = world.dispatch(&acknowledge("status", "task", &run)).await;
    let first = stored_task(&first.unwrap());
    let second = world.dispatch(&acknowledge("read", "task", &run)).await;
    let second = stored_task(&second.unwrap());
    let acknowledged = json!({"state": "acknowledged", "observedByRunId": run["id"]});
    assert_eq!(first["completionDelivery"], acknowledged);
    assert_eq!(second, first);

    let dispose = |id: &str| command("dispose", id, "task", json!({}));
    let first = world.dispatch(&dispose("dispose")).await.unwrap();
    let first = stored_task(&first);
    let second = world.dispatch(&dispose("dispose-again")).await.unwrap();
    assert_eq!(stored_task(&second), first);
    let disposed = json!({"state": "disposed", "observedByRunId": null});
    assert_eq!(first["completionDelivery"], disposed);
    // A result that was dropped stays dropped.
    let late = world.dispatch(&acknowledge("late", "task", &run)).await;
    assert_eq!(stored_task(&late.unwrap()), first);
}

#[tokio::test]
async fn acknowledging_a_queued_wakes_results_rewrites_it_then_cancels_it() {
    let tasks = [
        ("first", "claimed", "always"),
        ("sibling", "claimed", "always"),
    ];
    let told = ["first", "sibling"];
    let (world, run) = parent(&told, &tasks).await;
    let wake = world.delivery(&run, &told).await;
    let first = acknowledge("first", "first", &run);
    world.dispatch(&first).await.unwrap();
    let queued = world.run_of("a", "delivery").await;
    assert_eq!(queued["status"], "queued");
    let sent = world.row("a", "messages", &wake["userMessageId"]).await;
    assert_eq!(sent["delegatedCompletion"]["taskIds"], json!(["sibling"]));
    assert_eq!(sent["delegatedCompletion"]["generation"], 1);
    assert_eq!(
        sent["text"],
        "Delegated task sibling [completed]:\nchild finished"
    );

    let sibling = acknowledge("sibling", "sibling", &run);
    world.dispatch(&sibling).await.unwrap();
    assert_eq!(world.run_of("a", "delivery").await["status"], "cancelled");
    for (records, id) in [("nodes", "rootNodeId"), ("attempts", "activeAttemptId")] {
        let row = world.row("a", records, &wake[id]).await;
        assert_eq!(row["status"], "cancelled", "{records}");
    }
    let parent = world.run_of("a", "active").await;
    assert_eq!(parent["delegatedCompletion"]["delivery"], Value::Null);
}

/// Nothing is left to say, but the provider may be reading the wake.
#[tokio::test]
async fn a_wake_that_started_keeps_its_empty_delivery() {
    let (world, run) = parent(&["task"], &[("task", "claimed", "always")]).await;
    world.delivery(&run, &["task"]).await;
    world.end("a", "active", "completed").await;
    let wake = world.run_of("a", "delivery").await;
    assert_eq!(wake["status"], "starting");
    let read = acknowledge("read", "task", &run);
    world.dispatch(&read).await.unwrap();
    assert_eq!(world.run_of("a", "delivery").await, wake);
    let parent = world.run_of("a", "active").await;
    let delivery = &parent["delegatedCompletion"]["delivery"];
    assert_eq!(delivery["taskIds"], json!([]));
    assert_eq!(delivery["messageId"], "message:delivery");
}

/// The provider turn ends, or its checkpoint lands, after the command read the run.
#[tokio::test]
async fn keeps_a_run_that_settled_between_acknowledges_read_and_commit() {
    for (before, after, checkpoint_id) in [
        ("running", "failed", Value::Null),
        ("waiting", "completed", json!("checkpoint:race")),
    ] {
        let (world, run) = parent(&["task"], &[("task", "claimed", "always")]).await;
        world.set_run(&run, json!({"status": before})).await;
        let mut events = Vec::new();
        let read = acknowledge("read", "task", &run);
        // The commit changes only the cohort of the run that this answers.
        let committed = world
            .orchestrator
            .orchestrator
            .dispatch_delegated_task_completion_delivery_resolution(&read, &mut events)
            .await
            .unwrap();
        assert_eq!(committed.as_deref(), text(&run, "id"));
        let types = events.iter().map(|event| text(event, "type").unwrap());
        assert_eq!(
            types.collect::<Vec<_>>(),
            ["subagent.updated", "run.updated"]
        );
        let planned = events[1]["payload"]["delegatedCompletion"].clone();
        let settled = json!({
            "status": after,
            "completedAt": world.iso(),
            "checkpointId": checkpoint_id,
        });
        let mut ended = spread(&run, settled.clone());
        ended.as_object_mut().unwrap().remove("delegatedCompletion");
        world.set_run(&ended, json!({})).await;
        let commit = WriteWithEffectsInput {
            events,
            update_delegated_completion_only: true,
            ..WriteWithEffectsInput::default()
        };
        world.sink.write_with_effects(commit).await.unwrap();
        world.settled().await;
        let run = world.run_of("a", "active").await;
        let expected = spread(&settled, json!({"delegatedCompletion": planned}));
        for field in [
            "status",
            "completedAt",
            "checkpointId",
            "delegatedCompletion",
        ] {
            assert_eq!(run[field], expected[field], "{after} {field}");
        }
        let task = world.row("a", "subagents", &json!("task")).await;
        assert_eq!(task["completionDelivery"]["state"], "acknowledged");
    }
}

/// The parent is told once its run ends.
#[tokio::test]
async fn an_unobserved_read_answers_no_events_while_nothing_can_be_told() {
    let unobserved = |id: &str, task_id: &str| {
        command("acknowledge", id, task_id, json!({"observedByRunId": null}))
    };
    let tasks = [
        ("pending", "pending", "settled_only"),
        ("claimed", "claimed", "settled_only"),
    ];
    let (world, _) = parent(&[], &tasks).await;
    let before = world.projection("a").await;
    for id in ["pending", "claimed"] {
        let read = world.dispatch(&unobserved(id, id)).await.unwrap();
        assert!(read.stored_events.is_empty(), "{id}");
    }
    assert_eq!(world.projection("a").await, before);
}

#[tokio::test]
async fn only_a_task_that_the_app_owns_can_be_settled() {
    let (world, run) = parent(&[], &[("task", "delivered", "always")]).await;
    let missing = acknowledge("missing", "missing", &run);
    let refused = world.refused(&missing).await;
    let refused = format!("{refused:?}");
    let expected = "Delegated task missing is not an app-owned task of thread a.";
    assert!(refused.contains(expected), "{refused}");
}

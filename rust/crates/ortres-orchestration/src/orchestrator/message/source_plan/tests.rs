#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::refusal;
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, create, message, queue};

/// Stores a proposed plan of run 1 of thread `b`, changed by `fields`.
async fn propose(world: &World, id: &str, fields: Value) {
    let run = world.run("b", 1).await;
    let now = world.iso();
    let plan = json!({
        "id": id,
        "threadId": "b",
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "kind": "proposed_plan",
        "status": "active",
        "markdown": "Do it.",
        "createdAt": now,
        "updatedAt": now,
    });
    let event = json!({
        "type": "plan.updated",
        "threadId": "b",
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "payload": spread(&plan, fields),
    });
    world.write(vec![event]).await;
}

/// Thread `a` without a run, and a finished run of thread `b`.
async fn two_threads() -> World {
    let world = World::new().await;
    for thread in ["a", "b"] {
        world.dispatch(&create(thread, json!({}))).await.unwrap();
    }
    world.dispatch(&message("b", "b", json!({}))).await.unwrap();
    world
}

fn carries_out(plan_id: &str) -> Value {
    json!({"sourcePlanRef": {"threadId": "b", "planId": plan_id}})
}

async fn plan_status(world: &World, id: &str) -> Value {
    let projection = world.projection("b").await;
    find(list(&projection, "plans"), Some(id)).unwrap()["status"].clone()
}

/// The TypeScript case defers the start; the plan of another thread completes the same way.
#[tokio::test]
async fn implements_a_proposed_plan_that_the_command_projection_leaves_out() {
    let world = two_threads().await;
    propose(&world, "plan", json!({})).await;
    let deferred = spread(
        &carries_out("plan"),
        json!({"dispatchMode": {"type": "defer_start"}}),
    );
    let result = world.dispatch(&message("a", "1", deferred)).await.unwrap();
    assert!(World::event_types(&result).contains(&"plan.updated"));
    assert_eq!(plan_status(&world, "plan").await, "completed");
    let run = world.run("a", 1).await;
    assert_eq!(run["sourcePlanRef"], carries_out("plan")["sourcePlanRef"]);
}

#[tokio::test]
async fn a_queued_message_completes_the_plan_it_carries_out() {
    let world = two_threads().await;
    propose(&world, "plan", json!({})).await;
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let queued = queue("a", "2", carries_out("plan"));
    let result = world.dispatch(&queued).await.unwrap();
    assert_eq!(
        World::event_types(&result)[..3],
        ["run.created", "plan.updated", "run-attempt.created"]
    );
    assert_eq!(plan_status(&world, "plan").await, "completed");
}

#[tokio::test]
async fn refuses_a_plan_that_cannot_be_carried_out() {
    let world = two_threads().await;
    propose(&world, "done", json!({"status": "completed"})).await;
    propose(&world, "todo", json!({"kind": "todo_list", "steps": []})).await;
    propose(&world, "plan", json!({})).await;
    let refused = async |plan_id: &str| {
        let command = message("a", plan_id, carries_out(plan_id));
        refusal(&world, &command).await
    };
    assert_eq!(
        refused("gone").await,
        "Proposed plan gone does not exist on thread b."
    );
    assert_eq!(
        refused("todo").await,
        "Proposed plan todo does not exist on thread b."
    );
    assert_eq!(refused("done").await, "Proposed plan done is not active.");

    world.project("other").await;
    let elsewhere = create("c", json!({"projectId": "other"}));
    world.dispatch(&elsewhere).await.unwrap();
    let command = message("c", "c", carries_out("plan"));
    let refused = world.refused(&command).await;
    assert_eq!(
        refused.cause().unwrap().to_string(),
        "Proposed plan plan belongs to a different project."
    );
}

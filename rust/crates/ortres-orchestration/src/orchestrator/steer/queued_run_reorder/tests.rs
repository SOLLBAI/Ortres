#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::queued_run_edit::tests::{busy, cause, change_run, queued, refused};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, on};

fn reorder(name: &str, run_id: &str, before_run_id: Option<&str>) -> Value {
    let command = json!({
        "commandId": format!("reorder:{name}"),
        "runId": run_id,
        "beforeRunId": before_run_id,
    });
    on("a", "queued-run.reorder", command)
}

fn notification() -> Value {
    json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "notification": {
            "source": {"kind": "background_task"},
            "outcome": "updated",
            "summary": "Background activity updated",
        },
    })
}

/// The messages and positions of the queued runs, in the order the runs start.
async fn order(world: &World) -> Vec<(String, i64)> {
    let projection = world.projection("a").await;
    let runs = list(&projection, "runs").iter();
    let mut order: Vec<(String, i64)> = runs
        .filter(|run| run["status"] == "queued")
        .map(|run| {
            let position = run["queuePosition"].as_i64().unwrap();
            (required(run, "userMessageId").to_owned(), position)
        })
        .collect();
    order.sort_by_key(|(_, position)| *position);
    order
}

fn positions(ids: &[&str]) -> Vec<(String, i64)> {
    let messages = ids.iter().map(|id| format!("message:{id}"));
    messages.zip(1..).collect()
}

#[tokio::test]
async fn a_moved_message_goes_before_another_or_last_and_none_is_lost() {
    let world = busy().await;
    let mut runs = Vec::new();
    for id in ["one", "two", "three"] {
        runs.push(queued(&world, id, json!({}), json!({})).await);
    }
    let first = reorder("first", &runs[2], Some(&runs[0]));
    let moved = world.dispatch(&first).await.unwrap();
    assert_eq!(World::event_types(&moved), ["run.updated"; 3]);
    assert_eq!(order(&world).await, positions(&["three", "one", "two"]));
    // Only the runs that change places are stored again.
    let last = reorder("last", &runs[0], None);
    let moved = world.dispatch(&last).await.unwrap();
    assert_eq!(World::event_types(&moved), ["run.updated"; 2]);
    assert_eq!(order(&world).await, positions(&["three", "two", "one"]));

    let active = world.run("a", 1).await;
    let active_id = required(&active, "id");
    let running = refused(&world, &reorder("active", active_id, None)).await;
    assert_eq!(cause(&running), format!("Run {active_id} is not queued."));
    for (name, target) in [("before-active", active_id), ("itself", &*runs[0])] {
        let refused = refused(&world, &reorder(name, &runs[0], Some(target))).await;
        assert_eq!(
            cause(&refused),
            format!("Queue target {target} is not queued.")
        );
    }
}

/// The move of this case; what starts and ends its runs is not ported here.
#[tokio::test]
async fn starts_a_wakes_work_clock_from_the_run_that_ran_before_it() {
    let world = busy().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let wake_id = queued(&world, "early-wake", json!({}), notification()).await;
    let last = reorder("last", &run_id, None);
    world.dispatch(&last).await.unwrap();
    assert_eq!(order(&world).await, positions(&["early-wake", "queued"]));

    let wake = refused(&world, &reorder("wake", &wake_id, None)).await;
    assert_eq!(
        cause(&wake),
        "Automatic completion deliveries cannot be reordered."
    );
}

#[tokio::test]
async fn a_delegated_completion_keeps_its_place_ahead_of_the_messages() {
    let world = busy().await;
    let parent_run_id = world.run("a", 1).await["id"].clone();
    let completion = json!({
        "createdBy": "agent",
        "creationSource": "server",
        "delegatedCompletion": {
            "parentRunId": parent_run_id,
            "generation": 1,
            "taskIds": ["node:task"],
        },
    });
    let one = queued(&world, "one", json!({}), json!({})).await;
    let two = queued(&world, "two", json!({}), json!({})).await;
    let done = queued(&world, "done", json!({}), completion).await;
    let ahead = refused(&world, &reorder("ahead", &two, Some(&done))).await;
    assert_eq!(
        cause(&ahead),
        "Queued messages cannot be reordered ahead of automatic completion delivery."
    );
    let moved = refused(&world, &reorder("moved", &done, None)).await;
    assert_eq!(
        cause(&moved),
        "Automatic completion deliveries cannot be reordered."
    );
    let first = reorder("first", &two, Some(&one));
    world.dispatch(&first).await.unwrap();
    assert_eq!(order(&world).await, positions(&["done", "two", "one"]));
}

/// The move of this case; the follow-up it belongs to is not ported here.
#[tokio::test]
async fn waits_for_every_run_its_child_queued_when_a_later_one_is_moved_ahead() {
    let world = busy().await;
    let sender = json!({
        "createdBy": "agent",
        "creationSource": "mcp",
        "senderThreadId": "a",
    });
    let first = queued(&world, "final", json!({}), sender.clone()).await;
    let later = queued(&world, "later", json!({}), sender).await;
    let ahead = reorder("ahead", &later, Some(&first));
    world.dispatch(&ahead).await.unwrap();
    assert_eq!(order(&world).await, positions(&["later", "final"]));
}

/// A moved run of a held queue stays held until the user resumes the queue.
#[tokio::test]
async fn a_moved_run_stays_held() {
    let world = busy().await;
    let mut runs = Vec::new();
    for id in ["one", "two"] {
        let run_id = queued(&world, id, json!({}), json!({})).await;
        change_run(&world, &run_id, json!({"queueHeld": true})).await;
        runs.push(run_id);
    }
    let first = reorder("first", &runs[1], Some(&runs[0]));
    world.dispatch(&first).await.unwrap();
    assert_eq!(order(&world).await, positions(&["two", "one"]));
    let projection = world.projection("a").await;
    for run_id in &runs {
        let run = find(list(&projection, "runs"), Some(run_id)).unwrap();
        assert_eq!(run["queueHeld"], true);
    }
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::queued_run_edit::tests::{
    busy, cause, change_run, change_thread, queued, refused, stored, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, on};

async fn promote(world: &World, name: &str, queued_run_id: &str) -> Value {
    let command = json!({
        "commandId": format!("promote:{name}"),
        "queuedRunId": queued_run_id,
        "targetRunId": world.run("a", 1).await["id"],
    });
    on("a", "queued-message.promote-to-steer", command)
}

/// The promotion of this case, once for each state in which the turn takes no input yet; its
/// delivery is not ported here.
#[tokio::test]
async fn delivers_a_deferred_steer_for_a_run_that_takes_no_input_yet() {
    for status in ["preparing", "starting", "running"] {
        let world = busy().await;
        let target_id = world.run("a", 1).await["id"].clone();
        let fields = json!({"status": status});
        change_run(&world, target_id.as_str().unwrap(), fields).await;
        let run_id = queued(&world, "steer", json!({}), json!({})).await;
        let command = promote(&world, "parked", &run_id).await;
        let promoted = world.dispatch(&command).await.unwrap();
        assert_eq!(World::event_types(&promoted), ["run.updated"]);
        let repeated = world.dispatch(&command).await.unwrap();
        assert_eq!(repeated.sequence, promoted.sequence);
        let run = stored(&world, "runs", &run_id).await;
        assert_eq!(run["status"], "queued");
        assert_eq!(run["queuePosition"], 1);
        assert_eq!(run["steerWhenReadyRunId"], target_id);
        assert_eq!(world.effects("promote:parked").await.len(), 0);
    }
}

/// The promotion of this case; `queued_run_edit` has the edit of the parked steer.
#[tokio::test]
async fn queues_a_limited_callers_steer_into_a_turn_that_is_not_running_yet() {
    let world = busy().await;
    let run_id = queued(&world, "steer", json!({}), json!({})).await;
    change_thread(&world, json!({"runtimeMode": "approval-required"})).await;
    let supervised = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    let command = promote(&world, "limited", &run_id).await;
    let refused = world.dispatch_limited(&supervised, &command).await;
    assert_eq!(
        cause(&refused.unwrap_err()),
        "The current turn is not running yet. Try again once it is."
    );
    let kept = stored(&world, "runs", &run_id).await;
    assert_eq!(kept["status"], "queued");
    assert_eq!(kept.get("steerWhenReadyRunId"), None);
}

/// The check of this case while the turn takes no input yet; a running turn's is not ported here.
#[tokio::test]
async fn rejects_expanded_steering_input_before_commit() {
    let world = busy().await;
    let long = json!({"text": "x".repeat(120_001)});
    let run_id = queued(&world, "long", json!({}), long).await;
    let command = promote(&world, "long", &run_id).await;
    let refused = refused(&world, &command).await;
    assert_eq!(refused.tag(), "OrchestratorCommandRejectedError");
    assert_eq!(
        cause(&refused),
        "Message exceeds 120,000 characters after expanding quotes. Shorten it and try again."
    );
}

/// Steering would send a fresh message into the conversation it is meant to leave.
#[tokio::test]
async fn a_message_that_needs_its_own_turn_cannot_steer() {
    let world = working().await;
    for (id, fields, problem) in [
        (
            "fresh",
            json!({"freshContext": true}),
            "A message that starts a fresh session can't steer the current turn.",
        ),
        (
            "result",
            json!({"outputSchema": {"type": "object"}}),
            "A message that asks for a result can't steer the current turn.",
        ),
    ] {
        let run_id = queued(&world, id, fields, json!({})).await;
        let command = promote(&world, id, &run_id).await;
        assert_eq!(cause(&refused(&world, &command).await), problem);
    }
    let notification = json!({
        "source": {"kind": "background_task"},
        "outcome": "updated",
        "summary": "Background activity updated",
    });
    let wake = json!({"notification": notification});
    let run_id = queued(&world, "wake", json!({}), wake).await;
    let command = promote(&world, "wake", &run_id).await;
    assert_eq!(
        cause(&refused(&world, &command).await),
        "Automatic completion deliveries cannot be promoted to Steer."
    );
}

/// Whatever a promotion ends with, the message is still queued unless it was sent.
#[tokio::test]
async fn keeps_a_queued_message_queued_when_promoted_into_a_run_that_stop_reached() {
    for running in [false, true] {
        let world = if running {
            working().await
        } else {
            busy().await
        };
        let run_id = queued(&world, "queued", json!({"queueHeld": true}), json!({})).await;
        let fields = json!({"title": "Interrupt requested", "message": "Stopped by user"});
        world.item("a", 1, "run_interrupt_request", fields).await;
        let command = promote(&world, "stopped", &run_id).await;
        let refused = refused(&world, &command).await;
        assert_eq!(refused.tag(), "OrchestratorDispatchError");
        let run = stored(&world, "runs", &run_id).await;
        assert_eq!(run["status"], "queued");
        assert_eq!(run["queueHeld"], true);
        assert_eq!(run.get("steerWhenReadyRunId"), None);
    }
}

#[tokio::test]
async fn a_run_that_is_not_queued_or_a_thread_that_is_closed_takes_no_promotion() {
    let world = working().await;
    let run_id = queued(&world, "queued", json!({}), json!({})).await;
    let active_id = world.run("a", 1).await["id"].clone();
    let active_id = active_id.as_str().unwrap();
    for id in [active_id, "run:unknown"] {
        let command = promote(&world, id, id).await;
        assert_eq!(
            cause(&refused(&world, &command).await),
            format!("Queued run {id} is not queued.")
        );
    }
    let lost = json!({"userMessageId": "message:gone"});
    let lost_id = queued(&world, "lost", lost, json!({})).await;
    let command = promote(&world, "lost", &lost_id).await;
    assert_eq!(
        cause(&refused(&world, &command).await),
        format!("Queued run {lost_id} is missing message or execution state.")
    );
    change_thread(&world, json!({"archivedAt": world.iso()})).await;
    let command = promote(&world, "archived", &run_id).await;
    assert_eq!(
        cause(&refused(&world, &command).await),
        "Thread a is not active."
    );
}

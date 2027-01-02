#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::closure::{Effects, Events};
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, claude, codex, create, message, queue};

/// A thread on codex whose first run has the fields `run`, and a run on claude that waits.
async fn with_queued_pick(run: Value) -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let first = spread(&world.run("a", 1).await, run);
    let queued = json!({
        "id": "run:queued",
        "ordinal": 2,
        "status": "queued",
        "modelSelection": claude(),
        "providerInstanceId": "claude",
        "userMessageId": "message:2",
        "startedAt": null,
        "completedAt": null,
    });
    let queued = spread(&first, queued);
    let updated = [&first, &queued].map(
        |run| json!({"type": "run.updated", "threadId": "a", "runId": run["id"], "payload": run}),
    );
    world.write_unsettled(updated.to_vec()).await;
    (world, first["id"].clone())
}

async fn chosen_model(world: &World, command: &Value) -> Value {
    let orchestrator = &world.orchestrator.orchestrator;
    let projection = orchestrator.read_command_projection("a", None).await;
    let (mut events, mut effects) = (Events::new(), Effects::new());
    let chosen = orchestrator
        .choose_message_mode(command, projection.unwrap(), &mut events, &mut effects)
        .await;
    chosen.unwrap().unwrap().model_selection
}

/// It queued behind the run it follows, so the pick that waits there is not its own.
#[tokio::test]
async fn a_steer_follow_up_of_the_run_it_waits_for_keeps_the_threads_selection() {
    let active = json!({"status": "running"});
    let worktree_missing = json!({
        "status": "failed",
        "startedAt": null,
        "workspacePreparation": {"type": "worktree", "baseRef": "main"},
    });
    for run in [active, worktree_missing] {
        let (world, run_id) = with_queued_pick(run).await;
        let follow_up = queue("a", "3", json!({"steerFollowUpOfRunId": run_id}));
        assert_eq!(chosen_model(&world, &follow_up).await, codex());
        let plain = queue("a", "3", json!({}));
        assert_eq!(chosen_model(&world, &plain).await, claude());
    }
}

#[tokio::test]
async fn a_new_message_queues_behind_held_messages_on_an_idle_thread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.dispatch(&queue("a", "2", json!({}))).await.unwrap();
    world.dispatch(&queue("a", "3", json!({}))).await.unwrap();
    let first = world.run("a", 1).await;
    let second = world.run("a", 2).await;
    let third = world.run("a", 3).await;
    let event = |run: &Value, fields: Value| {
        let payload = spread(run, fields);
        json!({
            "type": "run.updated",
            "threadId": "a",
            "runId": run["id"],
            "providerInstanceId": run["providerInstanceId"],
            "payload": payload,
        })
    };
    world
        .write_unsettled(vec![
            event(
                &first,
                json!({"status": "interrupted", "completedAt": "2026-01-01T00:00:01.000Z"}),
            ),
            event(&second, json!({"queueHeld": true, "queuePosition": 1})),
            event(&third, json!({"queueHeld": true, "queuePosition": 2})),
        ])
        .await;

    let orchestrator = &world.orchestrator.orchestrator;
    let projection = orchestrator
        .read_command_projection("a", None)
        .await
        .unwrap();
    let (mut events, mut effects) = (Events::new(), Effects::new());
    let chosen = orchestrator
        .choose_message_mode(
            &message("a", "4", json!({})),
            projection,
            &mut events,
            &mut effects,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        chosen.queue_behind_run.as_ref().unwrap()["id"],
        second["id"]
    );
    assert_eq!(chosen.held_runs_to_release.len(), 2);
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::queue_message::tests::{
    agent, ask_to_stop, change_run, change_thread, change_turn, records, run_of, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{codex, message, queue};

const RUN: &str = "run:thread:a:ordinal:1";

/// The `direct` rows of the TypeScript case up to the start of the run.
#[tokio::test]
async fn delivers_a_deferred_steer_for_a_run_that_is_not_ready() {
    for status in ["preparing", "starting", "running"] {
        let world = working(codex()).await;
        change_run(&world, 1, json!({"status": status})).await;
        change_turn(&world, json!({"status": "pending"})).await;
        let composer = json!({"instanceId": "codex", "model": "gpt-5.5"});
        let earlier = queue("a", "earlier", json!({"modelSelection": composer}));
        world.dispatch(&earlier).await.unwrap();
        let steer = queue("a", "steer", json!({"deliveryIntent": "steer"}));
        world.dispatch(&steer).await.unwrap();
        let queued = run_of(&world, "steer").await;
        assert_eq!(queued["status"], "queued", "{status}");
        assert_eq!(queued["steerWhenReadyRunId"], RUN, "{status}");
        // It joins the run, so the model picked in the queue is not its own.
        assert_eq!(queued["modelSelection"], codex(), "{status}");
    }
}

/// The TypeScript case without the commands that edit and promote what it queued.
#[tokio::test]
async fn queues_a_limited_callers_steer_into_a_turn_that_is_not_running_yet() {
    let world = working(codex()).await;
    change_turn(&world, json!({"status": "pending"})).await;
    let steer = |id: &str| {
        let fields = json!({"dispatchMode": {"type": "steer_active", "targetRunId": RUN}});
        message("a", id, agent("mcp", fields))
    };
    // Every MCP caller carries a limit; one at full access parks its steer like the owner.
    let full = json!({"runtimeMode": "full-access", "interactionMode": "default"});
    world
        .dispatch_limited(&full, &steer("parked"))
        .await
        .unwrap();
    assert_eq!(run_of(&world, "parked").await["steerWhenReadyRunId"], RUN);

    change_thread(&world, json!({"runtimeMode": "approval-required"})).await;
    let supervised = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    world
        .dispatch_limited(&supervised, &steer("steer"))
        .await
        .unwrap();
    let queued = run_of(&world, "steer").await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued.get("steerWhenReadyRunId"), None);
}

#[tokio::test]
async fn a_steer_is_only_parked_while_its_run_waits_for_a_turn() {
    let world = working(codex()).await;
    let steers = DispatchMode::SteerActive {
        target_run_id: RUN.to_owned(),
    };
    let steer = message("a", "steer", json!({}));
    let parked = async || {
        let records = records(&world).await;
        let mut waits_for = None;
        let orchestrator = &world.orchestrator.orchestrator;
        let mode = orchestrator.park_steer(&steer, &records, steers.clone(), &mut waits_for);
        (mode.await.unwrap(), waits_for)
    };
    assert_eq!(parked().await, (steers.clone(), None));
    change_turn(&world, json!({"status": "pending"})).await;
    let waits = (DispatchMode::QueueAfterActive, Some(RUN.to_owned()));
    assert_eq!(parked().await, waits);
    ask_to_stop(&world, 1).await;
    assert_eq!(parked().await, (steers.clone(), None));
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    agent, ask_to_stop, busy, change_run, queued_messages, records, refusal, run_of, set_goal,
    working,
};
use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, create, message, queue};

const RUN: &str = "run:thread:a:ordinal:1";

#[tokio::test]
async fn refuses_unsupported_antigravity_goal_controls() {
    for control in ["", "pause", "resume", "clear", "edit"] {
        let world = World::new().await;
        let selection = json!({"instanceId": "antigravity", "model": "gemini-3-pro"});
        let created = create("a", json!({"modelSelection": selection}));
        world.dispatch(&created).await.unwrap();
        let goal = message("a", "goal", json!({"text": format!("/goal {control}")}));
        assert_eq!(
            refusal(&world, &goal).await,
            "Antigravity accepts /goal followed by an objective. Interrupt the running turn, then ask Antigravity to stop the current goal.",
            "{control}"
        );
    }
}

/// What the goal command `text` stops when it is sent in `mode`. It always waits in the queue.
async fn stops(world: &World, text: &str, mode: DispatchMode, fields: Value) -> bool {
    let command = queue("a", "goal", spread(&json!({"text": text}), fields));
    let goal_command = parse_goal_command(&command).unwrap();
    let records = records(world).await;
    let mut stop = None;
    let orchestrator = &world.orchestrator.orchestrator;
    let mode = orchestrator.choose_goal_mode(&command, &goal_command, &records, mode, &mut stop);
    assert_eq!(mode.await.unwrap(), DispatchMode::QueueAfterActive);
    let Some(stop) = stop else { return false };
    let expected = QueuedRunStop {
        run_id: RUN.to_owned(),
        reason: "Stopped to apply /goal",
        skips_held_queue: false,
    };
    assert_eq!(stop, expected);
    true
}

fn steers() -> DispatchMode {
    DispatchMode::SteerActive {
        target_run_id: RUN.to_owned(),
    }
}

/// The stop itself waits for its port, as in the cases below.
#[tokio::test]
async fn goal_dispatch_stops_the_active_turn_only_with_native_support() {
    let world = working(codex()).await;
    let auto = json!({"deliveryIntent": "auto"});
    let sent = DispatchMode::QueueAfterActive;
    assert!(stops(&world, "/goal all tests pass", sent, auto.clone()).await);
    // A send that asked to be queued only queues.
    let queued = DispatchMode::QueueAfterActive;
    assert!(!stops(&world, "/goal all tests pass", queued, json!({})).await);
    ask_to_stop(&world, 1).await;
    assert!(!stops(&world, "/goal all tests pass", steers(), auto).await);
}

#[tokio::test]
async fn stops_the_running_turn_for_a_goal_an_agent_steers_into_it() {
    let world = working(codex()).await;
    let from_an_agent = agent("server", json!({}));
    assert!(stops(&world, "/goal ship it", steers(), from_an_agent).await);
}

#[tokio::test]
async fn stops_a_turn_that_is_still_starting_when_a_goal_is_sent_into_it() {
    let world = busy(codex()).await;
    assert!(stops(&world, "/goal all tests pass", steers(), json!({})).await);
    // A waiting run only drains output.
    change_run(&world, 1, json!({"status": "waiting"})).await;
    assert!(!stops(&world, "/goal all tests pass", steers(), json!({})).await);
}

#[tokio::test]
async fn queues_a_goal_clear_without_stopping_work_when_no_goal_drives_it() {
    let world = working(codex()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    let clear = json!({"text": "/goal clear", "deliveryIntent": "auto"});
    world.dispatch(&message("a", "clear", clear)).await.unwrap();
    assert_eq!(
        queued_messages(&world).await,
        ["message:queued", "message:clear"]
    );
    assert_eq!(world.run("a", 1).await["status"], "running");
    assert_eq!(run_of(&world, "clear").await["status"], "queued");
}

#[tokio::test]
async fn stops_the_running_turn_when_a_goal_clear_ends_the_goal_driving_it() {
    let world = working(codex()).await;
    set_goal(&world, "paused").await;
    assert!(!stops(&world, "/goal clear", steers(), json!({})).await);
    set_goal(&world, "active").await;
    assert!(stops(&world, "/goal clear", steers(), json!({})).await);
}

#[tokio::test]
async fn a_goal_never_stops_a_provider_command() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let compact = message("a", "1", json!({"text": "/compact"}));
    world.dispatch(&compact).await.unwrap();
    assert!(!stops(&world, "/goal ship it", steers(), json!({})).await);
}

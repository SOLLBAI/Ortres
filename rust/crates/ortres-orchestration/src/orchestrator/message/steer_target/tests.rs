#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::queue_message::tests::{
    agent, ask_to_stop, busy, change_run, change_turn, queued_messages, records, run_of, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, claude, codex, message, queue};

const RUN: &str = "run:thread:a:ordinal:1";

fn steers() -> DispatchMode {
    DispatchMode::SteerActive {
        target_run_id: RUN.to_owned(),
    }
}

fn restarts() -> DispatchMode {
    DispatchMode::RestartActive {
        target_run_id: RUN.to_owned(),
    }
}

async fn settled(world: &World, command: &Value, mode: DispatchMode) -> DispatchMode {
    let records = records(world).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let settled = orchestrator.settle_steer_target(command, &records, mode);
    settled.await.unwrap()
}

/// The user restarts run 1 with `message:restart`.
fn restart() -> Value {
    let fields = json!({"dispatchMode": {"type": "restart_active", "targetRunId": RUN}});
    message("a", "restart", fields)
}

/// `{status, settled}` of the TypeScript case. The new turn waits while its run is not settled.
#[tokio::test]
async fn starts_a_restart_that_missed_the_turn_as_a_new_turn() {
    for (status, run_settled) in [
        ("completed", true),
        ("completed", false),
        ("interrupted", true),
        ("interrupted", false),
        ("cancelled", false),
    ] {
        let world = working(codex()).await;
        if run_settled {
            world.ended("a", 1, status).await;
        } else {
            let now = world.iso();
            change_turn(&world, json!({"status": status, "completedAt": now})).await;
        }
        world.dispatch(&restart()).await.unwrap();
        let run = run_of(&world, "restart").await;
        let expected = if run_settled { "starting" } else { "queued" };
        assert_eq!(run["status"], expected, "{status}, settled: {run_settled}");
        assert_eq!(run["ordinal"], 2);
    }
}

#[tokio::test]
async fn queues_a_restart_sent_into_a_provider_turn_that_failed_before_its_run_settled() {
    let world = working(codex()).await;
    let now = world.iso();
    change_turn(&world, json!({"status": "failed", "completedAt": now})).await;
    world.dispatch(&restart()).await.unwrap();
    assert_eq!(run_of(&world, "restart").await["status"], "queued");
    // A steer goes to the provider, which says what became of its turn.
    assert_eq!(settled(&world, &restart(), steers()).await, steers());
}

/// A stored stop and hold stand in for the interrupt.
#[tokio::test]
async fn queues_a_plain_send_behind_the_stopped_queue_and_releases_its_hold() {
    let world = working(codex()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    ask_to_stop(&world, 1).await;
    change_run(&world, 2, json!({"queueHeld": true})).await;
    // The provider has not stopped yet, so a plain send still resolves to a steer.
    let sent = message("a", "sent", json!({"deliveryIntent": "auto"}));
    world.dispatch(&sent).await.unwrap();
    assert_eq!(
        queued_messages(&world).await,
        ["message:queued", "message:sent"]
    );
    // The user sent it, so the queue they stopped runs again once the provider stops.
    for id in ["queued", "sent"] {
        assert_ne!(run_of(&world, id).await["queueHeld"], true);
    }
}

#[tokio::test]
async fn a_stopping_run_takes_no_restart_and_an_explicit_steer_goes_on_to_fail() {
    let world = working(codex()).await;
    assert_eq!(settled(&world, &restart(), restarts()).await, restarts());
    ask_to_stop(&world, 1).await;
    let restarted = settled(&world, &restart(), restarts()).await;
    assert_eq!(restarted, DispatchMode::StartImmediately);
    let steer = message("a", "steer", json!({"deliveryIntent": "steer"}));
    assert_eq!(settled(&world, &steer, steers()).await, steers());
}

fn send_from(sender: &str, id: &str) -> Value {
    let fields = json!({
        "dispatchMode": {"type": "steer_active", "targetRunId": RUN},
        "deliveryIntent": "auto",
        "senderThreadId": sender,
    });
    message("a", id, agent("mcp", fields))
}

/// The run of /compact is the first one here, so nothing is steered. Its end waits for the queue.
#[tokio::test]
async fn delivers_agent_messages_queued_behind_compact_before_a_later_one_steers() {
    let world = busy(claude()).await;
    let behind_compact = queue(
        "a",
        "BRAVO",
        agent("mcp", json!({"senderThreadId": "sender"})),
    );
    world.dispatch(&behind_compact).await.unwrap();
    world
        .dispatch(&send_from("sender", "CHARLIE"))
        .await
        .unwrap();
    assert_eq!(
        queued_messages(&world).await,
        ["message:BRAVO", "message:CHARLIE"]
    );
}

#[tokio::test]
async fn an_agents_automatic_send_steers_past_another_senders_queued_message() {
    let world = working(codex()).await;
    let first = queue(
        "a",
        "first",
        agent("mcp", json!({"senderThreadId": "sender-a"})),
    );
    world.dispatch(&first).await.unwrap();
    let urgent = send_from("sender-c", "urgent");
    assert_eq!(settled(&world, &urgent, steers()).await, steers());
    let same_sender = send_from("sender-a", "later");
    let queued = settled(&world, &same_sender, steers()).await;
    assert_eq!(queued, DispatchMode::QueueAfterActive);
    // A held message may never run, so it holds nothing back.
    change_run(&world, 2, json!({"queueHeld": true})).await;
    assert_eq!(settled(&world, &same_sender, steers()).await, steers());
}

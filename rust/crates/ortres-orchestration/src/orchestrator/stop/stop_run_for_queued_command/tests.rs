#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use super::StopRunForQueuedCommand;
use crate::effect_outbox::OrchestrationEffectRequestV2;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::prelude::{
    CancelUnsettledEffects, Effects, Events, ProjectionRecordField as Field, ProjectionRecordFilter,
};
use crate::orchestrator::stop::test_fixture::{interrupt, queued, started, stored, working};
use crate::orchestrator::world::{World, message};

/// Stops `target` for the run `queued`, without storing what comes of it.
async fn stop_for(
    world: &World,
    queued: &Value,
    target: Option<&Value>,
) -> (Option<CancelUnsettledEffects>, Events, Effects) {
    let orchestrator = &world.orchestrator.orchestrator;
    let fields = [Field::Runs, Field::Messages];
    let filter = ProjectionRecordFilter::default();
    let store = &orchestrator.projection_store;
    let projection = store
        .get_thread_records("a", &fields, filter)
        .await
        .unwrap();
    let command = message("a", "steer", json!({}));
    let (mut events, mut effects) = (Events::new(), Effects::new());
    let input = StopRunForQueuedCommand {
        command: &command,
        events: &mut events,
        effects: &mut effects,
        projection: &projection,
        queued_run_id: text(queued, "id").unwrap(),
        target_run_id: target.map(|target| text(target, "id").unwrap()),
        reason: "Stopped for a queued message",
        now: &world.iso(),
    };
    let cancels = orchestrator.stop_run_for_queued_command(input).await;
    (cancels.unwrap(), events, effects)
}

/// The run and the queue position of every `run.updated` that moves a run.
fn positions(events: &Events) -> Vec<(&Value, &Value)> {
    let moved = events.iter().filter(|event| {
        event["type"] == "run.updated" && !event["payload"]["queuePosition"].is_null()
    });
    moved
        .map(|event| (&event["runId"], &event["payload"]["queuePosition"]))
        .collect()
}

#[tokio::test]
async fn puts_its_run_first_and_interrupts_the_one_in_its_way() {
    let world = World::new().await;
    let target = working(&world, "a").await;
    let first = queued(&world, "a", json!({})).await;
    let second = queued(&world, "a", json!({})).await;
    let third = queued(&world, "a", json!({})).await;
    let (cancels, events, effects) = stop_for(&world, &third, Some(&target)).await;
    assert_eq!(cancels, None);
    let expected = [(&first["id"], &json!(2)), (&second["id"], &json!(3))];
    assert_eq!(positions(&events), expected);
    let requests = effects
        .iter()
        .filter(|event| event.command_id == "send:steer");
    let requests: Vec<&OrchestrationEffectRequestV2> =
        requests.map(|effect| &effect.request).collect();
    assert_eq!(
        json!(requests),
        json!([interrupt(&target["providerThreadId"], "turn:a:1")])
    );
    let request = events.last().unwrap();
    assert_eq!(request["payload"]["type"], "run_interrupt_request");
    assert_eq!(
        request["payload"]["message"],
        "Stopped for a queued message"
    );
}

#[tokio::test]
async fn a_run_that_starts_gives_up_its_start() {
    let world = World::new().await;
    let target = started(&world, "a").await;
    let waiting = queued(&world, "a", json!({})).await;
    let (cancels, events, _) = stop_for(&world, &waiting, Some(&target)).await;
    let cancelled = ["provider-turn.start", "provider-turn.restart"];
    assert_eq!(cancels.unwrap().effect_types, cancelled);
    let ended = events.last().unwrap();
    assert_eq!(ended["runId"], target["id"]);
    assert_eq!(ended["payload"]["status"], "interrupted");
}

#[tokio::test]
async fn without_a_target_only_the_queue_moves() {
    let world = World::new().await;
    working(&world, "a").await;
    let first = queued(&world, "a", json!({})).await;
    let second = queued(&world, "a", json!({})).await;
    let (cancels, events, effects) = stop_for(&world, &second, None).await;
    assert_eq!(cancels, None);
    assert_eq!(events.len(), 1);
    assert_eq!(positions(&events), [(&first["id"], &json!(2))]);
    assert!(effects.is_empty());
}

/// The command then waits for the turn to end.
#[tokio::test]
async fn a_run_that_cannot_be_interrupted_leaves_nothing_of_the_stop() {
    let world = World::new().await;
    let target = started(&world, "a").await;
    let waiting = queued(&world, "a", json!({})).await;
    let without_attempt = spread(&target, json!({"activeAttemptId": "gone"}));
    world
        .write(vec![stored("run.updated", &without_attempt)])
        .await;
    let (cancels, events, effects) = stop_for(&world, &waiting, Some(&target)).await;
    assert_eq!(cancels, None);
    assert!(events.is_empty());
    assert!(effects.is_empty());
}

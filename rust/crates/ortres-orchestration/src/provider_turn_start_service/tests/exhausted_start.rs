//! Runs whose starts are spent. The effect worker calls `start` up to twice here, then
//! `failStartingRun`, as `layerStartEffectWorker` with `maxAttempts: 2`.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::*;
use super::harness::*;
use crate::orchestrator::helpers::spread;

fn spent() -> Options {
    Options {
        text: "Continue".to_owned(),
        missing_provider_session: true,
        ..Options::default()
    }
}

/// The first start fails, and its effect waits for the second.
async fn first_start_fails(world: &World) {
    let failed = world.start_effect(true).await;
    assert!(
        matches!(failed, Err(StartEffectError::Start(_))),
        "{failed:?}"
    );
    assert_eq!(world.run_status(), "starting");
    assert_eq!(world.events(), Vec::<Value>::new());
}

#[tokio::test]
async fn settles_an_exhausted_start_effect_without_claiming_an_external_turn_stopped() {
    let world = World::new(spent());
    let external_turn = json!({
        "id": "still-running-provider-turn",
        "providerThreadId": PROVIDER_THREAD,
        "nodeId": "superseded-root",
        "runAttemptId": "superseded-attempt",
        "nativeTurnRef": null,
        "ordinal": 1,
        "status": "running",
        "startedAt": AT,
        "completedAt": null,
    });
    {
        let projection = &mut world.state().projection;
        let attempt = projection.attempts[0].clone();
        let previous = json!({
            "id": "superseded-attempt", "rootNodeId": "superseded-root", "status": "superseded",
        });
        let current = json!({ "attemptOrdinal": 2, "reason": "steering_restart" });
        projection.attempts = vec![spread(&attempt, previous), spread(&attempt, current)];
        projection.provider_turns = vec![external_turn.clone()];
    }
    first_start_fails(&world).await;

    assert_eq!(world.start_effect(false).await, Ok(()));
    assert_never_started(&world, "failed");
    let failure = json!({
        "class": "unknown",
        "message": "Ortres could not start this turn. Send the message again; if it keeps failing, check the server logs.",
    });
    let item = json!([{
        "type": "error", "status": "failed", "title": "Turn failed to start", "failure": failure,
    }]);
    assert_matches(&json!(world.turn_items()), &item);
    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startRootRun"), 0);
    assert_eq!(world.projection().provider_turns, [external_turn]);
}

#[tokio::test]
async fn retries_a_failed_settlement_past_the_start_budget_until_it_is_persisted() {
    let world = World::new(spent());
    world.fail("writeIfRunCurrent", 1);
    first_start_fails(&world).await;

    let failed = world.start_effect(false).await;
    let Err(StartEffectError::Settle(FailStartingRunError::Start(error))) = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(error.attempt_id, None);
    assert_eq!(world.run_status(), "starting");
    assert_eq!(world.events(), Vec::<Value>::new());

    assert_eq!(world.start_effect(false).await, Ok(()));
    assert_eq!(world.run_status(), "failed");
    assert_eq!(world.turn_items().len(), 1);
}

#[tokio::test]
async fn does_not_overwrite_stop_or_a_replacement_attempt_committed_during_the_final_start_failure_write()
 {
    for stop in [true, false] {
        let world = World::new(spent());
        world.on("writeIfRunCurrent", move |world, _| async move {
            if stop {
                world.interrupt_run();
            } else {
                world.change_run(&json!({
                    "activeAttemptId": "replacement-attempt", "rootNodeId": "replacement-root",
                }));
            }
            Go::On
        });
        first_start_fails(&world).await;
        assert_eq!(world.start_effect(false).await, Ok(()));
        assert_eq!(world.count("writeIfRunCurrent"), 1);
        assert_eq!(
            world.run_status(),
            if stop { "interrupted" } else { "starting" }
        );
        assert_eq!(world.events(), Vec::<Value>::new());
        assert_eq!(world.turn_items(), Vec::<Value>::new());
    }
}

/// Another attempt takes the run over, with its own root node.
fn replace(world: &World, attempt_id: &str, root_node_id: &str) {
    let ids = json!({ "activeAttemptId": attempt_id, "rootNodeId": root_node_id });
    world.change_run(&ids);
    let projection = &mut world.state().projection;
    let attempt = json!({ "id": attempt_id, "rootNodeId": root_node_id });
    let attempt = spread(&projection.attempts[0], attempt);
    projection.attempts.push(attempt);
    let node = spread(&projection.nodes[0], json!({ "id": root_node_id }));
    projection.nodes.push(node);
}

#[tokio::test]
async fn preserves_a_replacement_committed_after_the_final_pre_running_start_read() {
    let world = World::new(spent());
    world.on("getTurnStartContext", |world, nth| async move {
        if nth == 2 {
            replace(
                &world,
                "replacement-before-fallback",
                "replacement-root-before-fallback",
            );
        }
        Go::On
    });
    first_start_fails(&world).await;
    assert_eq!(world.start_effect(false).await, Ok(()));
    // The settlement reads again and finds another attempt.
    assert_eq!(world.count("getTurnStartContext"), 3);
    assert_eq!(world.count("writeIfRunCurrent"), 0);
    assert_eq!(
        world.run()["activeAttemptId"],
        "replacement-before-fallback"
    );
    assert_eq!(world.run_status(), "starting");
    assert_eq!(world.events(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_start_that_could_not_read_the_run_is_not_settled_for_whichever_attempt_is_current() {
    let world = World::new(spent());
    world.fail("getTurnStartContext", 1);
    let failed = world.start_effect(false).await;
    let Err(StartEffectError::Start(ProviderTurnStartExit::Failed(error))) = failed else {
        panic!("{failed:?}");
    };
    assert_eq!((error.attempt_id, error.root_node_id), (None, None));
    assert_eq!(world.run_status(), "starting");
    assert_eq!(world.count("writeIfRunCurrent"), 0);
}

#[tokio::test]
async fn a_run_whose_records_are_gone_cannot_be_settled() {
    let world = World::new(spent());
    world.state().projection.nodes.clear();
    let failed = world.start_effect(false).await;
    let missing = ProviderTurnStartRunStateMissingError {
        run_id: RUN.to_owned(),
    };
    let missing = FailStartingRunError::RunStateMissing(missing);
    assert_eq!(failed, Err(StartEffectError::Settle(missing)));
    assert_eq!(world.run_status(), "starting");
}

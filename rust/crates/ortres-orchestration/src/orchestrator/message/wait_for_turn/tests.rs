#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    ask_to_stop, busy, records, run_of, working,
};
use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, claude, codex, create, message};

const RUN: &str = "run:thread:a:ordinal:1";

fn target(mode: &str) -> Value {
    json!({"dispatchMode": {"type": mode, "targetRunId": RUN}})
}

/// Where a `mode` of `command` into run 1 ends, and what it stops for that.
async fn waits(
    world: &World,
    command: &Value,
    mode: DispatchMode,
) -> (DispatchMode, Option<QueuedRunStop>) {
    let records = records(world).await;
    let mut stop = None;
    let orchestrator = &world.orchestrator.orchestrator;
    let mode = orchestrator.wait_for_turn(command, &records, mode, &mut stop);
    (mode.await.unwrap(), stop)
}

fn restarts() -> DispatchMode {
    DispatchMode::RestartActive {
        target_run_id: RUN.to_owned(),
    }
}

fn steers() -> DispatchMode {
    DispatchMode::SteerActive {
        target_run_id: RUN.to_owned(),
    }
}

/// Both TypeScript cases of a restart up to the stop of the running turn: the stop also skips an
/// older held queue.
#[tokio::test]
async fn restarts_by_stopping_the_running_turn_when_the_provider_cannot_interrupt_restart() {
    let restart = message("a", "restart", target("restart_active"));
    let world = working(claude()).await;
    let stop = QueuedRunStop {
        run_id: RUN.to_owned(),
        reason: "Stopped to send a new message",
        skips_held_queue: true,
    };
    assert_eq!(
        waits(&world, &restart, restarts()).await,
        (DispatchMode::QueueAfterActive, Some(stop))
    );
    // A command of the provider restarts the turn as before.
    let compact = spread(&restart, json!({"text": "/compact"}));
    assert_eq!(
        waits(&world, &compact, restarts()).await,
        (restarts(), None)
    );
    ask_to_stop(&world, 1).await;
    assert_eq!(
        waits(&world, &restart, restarts()).await,
        (restarts(), None)
    );

    // Codex restarts its turn, and a turn that has not started has nothing to stop.
    for world in [working(codex()).await, busy(claude()).await] {
        assert_eq!(
            waits(&world, &restart, restarts()).await,
            (restarts(), None)
        );
    }
}

#[tokio::test]
async fn a_restart_never_stops_a_provider_command() {
    let world = World::new().await;
    let on_claude = json!({"modelSelection": claude()});
    world.dispatch(&create("a", on_claude)).await.unwrap();
    let compact = message("a", "1", json!({"text": "/compact"}));
    world.dispatch(&compact).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    let restart = message("a", "restart", target("restart_active"));
    assert_eq!(
        waits(&world, &restart, restarts()).await,
        (restarts(), None)
    );
}

#[tokio::test]
async fn a_steer_to_another_provider_waits_unless_the_provider_restarts_its_turn() {
    let to = |selection: Value| {
        let fields = spread(
            &target("steer_active"),
            json!({"modelSelection": selection}),
        );
        message("a", "2", fields)
    };
    // Before the session starts, the capabilities of the adapter answer.
    for world in [working(claude()).await, busy(claude()).await] {
        assert_eq!(
            waits(&world, &to(codex()), steers()).await,
            (DispatchMode::QueueAfterActive, None)
        );
        assert_eq!(
            waits(&world, &to(claude()), steers()).await,
            (steers(), None)
        );
    }
    let world = working(codex()).await;
    assert_eq!(
        waits(&world, &to(claude()), steers()).await,
        (steers(), None)
    );

    let world = working(claude()).await;
    world.dispatch(&to(codex())).await.unwrap();
    let queued = run_of(&world, "2").await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["providerInstanceId"], "codex");
    ask_to_stop(&world, 1).await;
    assert_eq!(
        waits(&world, &to(codex()), steers()).await,
        (steers(), None)
    );
}

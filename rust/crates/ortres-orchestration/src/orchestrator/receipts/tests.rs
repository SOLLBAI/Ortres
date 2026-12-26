#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::control_reads::ControlReadError;
use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::closure::{dispatch_error, or_die};
use crate::orchestrator::world::{World, create, message, on};

async fn two_threads() -> World {
    let world = World::new().await;
    for thread_id in ["a", "b"] {
        world.dispatch(&create(thread_id, json!({}))).await.unwrap();
    }
    world
}

fn visit(thread_id: &str, command_id: &str, visited_at: &str) -> Value {
    let fields = json!({"commandId": command_id, "visitedAt": visited_at});
    on(thread_id, "thread.visit", fields)
}

fn assert_conflict(error: &OrchestratorError, receipt: &str, command: &str) {
    let OrchestratorError::CommandIdConflict {
        receipt_thread_id,
        command_thread_id,
        ..
    } = error
    else {
        panic!("{error}");
    };
    assert_eq!(receipt_thread_id, receipt);
    assert_eq!(command_thread_id, command);
}

#[tokio::test]
async fn a_command_id_reused_concurrently_for_two_threads_succeeds_for_only_one() {
    let world = two_threads().await;
    let visited_at = "2026-07-24T01:00:00.000Z";
    let visits = [
        visit("a", "shared", visited_at),
        visit("b", "shared", visited_at),
    ];
    let results = world.race(&visits).await;
    let won = results[0].as_ref().unwrap();
    assert_conflict(results[1].as_ref().unwrap_err(), "a", "b");
    assert_eq!(world.thread("a").await["lastVisitedAt"], visited_at);
    assert_eq!(world.thread("b").await["lastVisitedAt"], Value::Null);

    // The winner's own thread still replays its receipt.
    let replay = world.dispatch(&visits[0]).await.unwrap();
    assert_eq!(replay.sequence, won.sequence);
    assert_eq!(replay.stored_events, won.stored_events);
}

#[tokio::test]
async fn a_command_id_reused_for_two_threads_succeeds_for_one_even_when_nothing_changes() {
    let world = two_threads().await;
    for thread_id in ["a", "b"] {
        let visit = visit(
            thread_id,
            &format!("visit:{thread_id}"),
            "2026-07-24T01:00:00.000Z",
        );
        world.dispatch(&visit).await.unwrap();
    }
    let stale = "2026-07-24T00:00:00.000Z";
    let visits = [visit("a", "shared", stale), visit("b", "shared", stale)];
    let results = world.race(&visits).await;
    let won = results[0].as_ref().unwrap();
    assert_eq!(won.stored_events, Vec::<Value>::new());
    assert_conflict(results[1].as_ref().unwrap_err(), "a", "b");

    let replay = world.dispatch(&visits[0]).await.unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.sequence, won.sequence);
    assert_eq!(replay.stored_events, Vec::<Value>::new());
}

#[tokio::test]
async fn persists_rejected_command_receipts_across_retries() {
    let world = World::new().await;
    let archive = on("missing", "thread.archive", json!({}));
    let first = world.refused(&archive).await;
    assert!(
        matches!(first, OrchestratorError::Projection { .. }),
        "{first}"
    );
    let retry = world.refused(&archive).await;
    assert!(
        matches!(retry, OrchestratorError::CommandPreviouslyRejected { .. }),
        "{retry}"
    );
}

#[tokio::test]
async fn keeps_the_stores_read_failure_as_the_cause_when_a_command_projection_fails() {
    let world = two_threads().await;
    let now = world.iso();
    world
        .sql(&format!(
            "INSERT INTO orchestration_v2_projection_messages
               (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at,
                payload_json)
             VALUES ('obsolete-user', 'a', NULL, NULL, 'user', 0, '{now}', '{now}',
                     '{{\"obsolete\":true}}');
             INSERT INTO orchestration_v2_projection_runtime_requests
               (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json)
             VALUES ('request:unreadable', 'b', 'node:unreadable', 'user-input', 'pending',
                     '{now}', '{{}}');"
        ))
        .await;
    for command in [
        on("a", "queue.resume", json!({})),
        on("b", "thread.delete", json!({})),
    ] {
        let failure = world.refused(&command).await;
        assert!(
            matches!(failure, OrchestratorError::Projection { .. }),
            "{failure}"
        );
        let cause = failure.cause().unwrap();
        assert!(
            matches!(cause.downcast_ref(), Some(ControlReadError::Read(_))),
            "{cause}"
        );
    }
}

/// A rejection is of the command, so the next one with another id goes through.
#[tokio::test]
async fn a_rejection_does_not_change_the_thread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sequence = world.sequence("a").await;
    let start = on("a", "queued-run.start", json!({"runId": "run:missing"}));
    let refused = world.refused(&start).await;
    assert!(
        matches!(refused, OrchestratorError::Dispatch { .. }),
        "{refused}"
    );
    assert_eq!(world.sequence("a").await, sequence);
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    assert_eq!(world.run("a", 1).await["status"], "starting");
}

/// Later writers rely on this: a command that nobody ported fails, and stores nothing.
#[tokio::test]
async fn a_command_without_a_port_fails_and_stores_no_event() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sequence = world.sequence("a").await;
    let unknown = on("a", "thread.unknown", json!({}));
    let refused = world.refused(&unknown).await;
    assert_eq!(
        refused.to_string(),
        "Failed to dispatch orchestration command thread.unknown (thread.unknown:a)."
    );
    assert!(refused.cause().is_none());
    assert_eq!(world.sequence("a").await, sequence);
}

/// TypeScript stores nothing when a command dies, so a retry with the same id runs it again.
#[tokio::test]
async fn a_command_that_ends_with_a_defect_stores_no_rejection() {
    let world = two_threads().await;
    let orchestrator = &world.orchestrator.orchestrator;
    let command = visit("a", "visit:1", "2026-05-01T00:00:00.000Z");
    let receipts = "SELECT command_id FROM orchestration_command_receipts
                    WHERE command_id = 'visit:1'";
    for (cause, stored) in [
        (or_die(&command)("The settings are gone."), 0),
        (dispatch_error(&command, "No."), 1),
    ] {
        orchestrator.reject(&command, cause).await;
        assert_eq!(world.rows(receipts).await.len(), stored);
    }
}

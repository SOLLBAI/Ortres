#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use super::QueuedRunStartError;
use crate::orchestrator::closure::is_defect;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message};

/// The user's message waited behind a settings file that could not be read for a moment.
#[tokio::test]
async fn a_defect_while_a_queued_run_starts_leaves_it_queued() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let queued = json!({"status": "queued", "startedAt": null});
    let run = spread(&world.run("a", 1).await, queued);
    let updated =
        json!({"type": "run.updated", "threadId": "a", "runId": run["id"], "payload": run});
    world.write(vec![updated]).await;
    let sequence = world.sequence("a").await;

    let started = Err(QueuedRunStartError::Defect("The settings are gone.".into()));
    let orchestrator = &world.orchestrator.orchestrator;
    let error = orchestrator.catch_failed_start("a", started, None).await;
    let error = error.unwrap_err();
    assert!(is_defect(&error), "{error:?}");
    assert_eq!(world.sequence("a").await, sequence);
    assert_eq!(world.run("a", 1).await["status"], "queued");
}

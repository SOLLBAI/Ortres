#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::queued_run_edit::tests::{cause, refused};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, create, message, on};

/// Thread `a` with a run that was asked for `schema`.
async fn asked(schema: &Value) -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let fields = json!({"outputSchema": schema});
    world.dispatch(&message("a", "1", fields)).await.unwrap();
    world
}

async fn submit(world: &World, name: &str, ordinal: i64, value: Value) -> Value {
    let run = world.run("a", ordinal).await;
    let command = json!({
        "commandId": format!("submit:{name}"),
        "runId": run["id"],
        "value": value,
    });
    on("a", "run.output.submit", command)
}

/// What the orchestrator stores; `ThreadManagementService` checks the value against the schema.
#[tokio::test]
async fn a_run_asked_for_a_result_stores_what_its_agent_submits_once_it_fits_the_schema() {
    let schema = json!({
        "type": "object",
        "properties": {"verdict": {"enum": ["merge", "fix-first"]}},
        "required": ["verdict"],
    });
    let world = asked(&schema).await;
    let value = json!({"verdict": "merge", "note": "kept"});
    let command = submit(&world, "good", 1, value.clone()).await;
    world.dispatch(&command).await.unwrap();
    let stored = world.run("a", 1).await;
    assert_eq!(stored["outputSchema"], schema);
    let output = json!({"value": value, "submittedAt": world.iso()});
    assert_eq!(stored["output"], output);
}

#[tokio::test]
async fn a_run_that_was_not_asked_for_a_result_rejects_a_submission() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run_id = world.run("a", 1).await["id"].clone();
    let command = submit(&world, "plain", 1, json!({})).await;
    assert_eq!(
        cause(&refused(&world, &command).await),
        format!(
            "Run {} was not asked for a result.",
            run_id.as_str().unwrap()
        )
    );
}

#[tokio::test]
async fn turns_down_a_result_submitted_after_a_stop_was_requested() {
    let world = asked(&json!({"type": "object"})).await;
    let fields = json!({"title": "Interrupt requested", "message": "Stopped by user"});
    world.item("a", 1, "run_interrupt_request", fields).await;
    let command = submit(&world, "stopped", 1, json!({})).await;
    assert!(cause(&refused(&world, &command).await).contains("was stopped"));
    assert_eq!(world.run("a", 1).await.get("output"), None);
}

#[tokio::test]
async fn a_completed_run_owes_its_result_once_and_any_other_ended_run_never() {
    let schema = json!({"type": "object"});
    let world = asked(&schema).await;
    world.ended("a", 1, "completed").await;
    let owed = submit(&world, "owed", 1, json!({"head": "abc"})).await;
    world.dispatch(&owed).await.unwrap();
    let again = submit(&world, "again", 1, json!({"head": "def"})).await;
    assert!(cause(&refused(&world, &again).await).ends_with("is completed and takes no result."));
    let run = world.run("a", 1).await;
    assert_eq!(run["output"]["value"], json!({"head": "abc"}));

    for status in ["failed", "cancelled", "interrupted"] {
        let world = asked(&schema).await;
        world.ended("a", 1, status).await;
        let late = submit(&world, "late", 1, json!({})).await;
        let refused = cause(&refused(&world, &late).await);
        assert!(refused.ends_with(&format!("is {status} and takes no result.")));
    }
}

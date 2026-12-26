#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::text;
use crate::orchestrator::stop::test_fixture::{
    finished, finished_by_claude, native, provider_thread, record, requests, status,
};
use crate::orchestrator::world::{World, on};

fn cause(error: &OrchestratorError) -> String {
    std::error::Error::source(error).unwrap().to_string()
}

fn stop(run: &Value, subagent_id: &str) -> Value {
    let fields = json!({
        "commandId": format!("stop:{subagent_id}"),
        "runId": run["id"],
        "subagentId": subagent_id,
    });
    on("a", "subagent.stop", fields)
}

/// `ThreadStop`: "a native child Stop only settles a confirmed %s outcome and preserves its owner
/// and sibling", its first half. The other one is in `background_work_settle`.
#[tokio::test]
async fn asks_the_provider_to_stop_a_task_of_its_own() {
    let world = World::new().await;
    let (run, session_id) = finished_by_claude(&world).await;
    native(&world, &run, "reviewer", None, json!({})).await;
    native(&world, &run, "sibling", None, json!({})).await;
    let stopped = world.dispatch(&stop(&run, "reviewer")).await.unwrap();
    assert_eq!(World::event_types(&stopped), ["subagent.updated"]);
    let expected = json!({
        "type": "provider-turn.interrupt",
        "providerSessionId": session_id,
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": "turn:a:1",
        "subagent": {"id": "reviewer", "nativeTaskId": "native:reviewer"},
    });
    assert_eq!(requests(&world, "stop:reviewer").await, [expected]);
    let after = world.projection("a").await;
    for id in ["reviewer", "sibling"] {
        assert_eq!(status(&after, "subagents", id), "running");
    }
    assert_eq!(after["runs"], json!([run]));

    let refused = world.refused(&stop(&run, "unknown")).await;
    assert_eq!(
        cause(&refused),
        "The requested native subagent cannot be stopped on this run."
    );
}

#[tokio::test]
async fn refuses_a_task_that_its_provider_cannot_stop() {
    let world = World::new().await;
    let run = finished(&world, "a").await;
    native(&world, &run, "reviewer", None, json!({})).await;
    let refused = world.refused(&stop(&run, "reviewer")).await;
    assert_eq!(
        cause(&refused),
        "The requested native subagent cannot be stopped on this run."
    );
}

#[tokio::test]
async fn refuses_a_task_whose_provider_thread_has_no_session() {
    let world = World::new().await;
    let (run, _) = finished_by_claude(&world).await;
    native(&world, &run, "reviewer", None, json!({})).await;
    provider_thread(&world, &run, json!({"providerSessionId": null})).await;
    let refused = world.refused(&stop(&run, "reviewer")).await;
    assert_eq!(
        cause(&refused),
        "The requested native subagent has no owning provider session."
    );
}

#[tokio::test]
async fn a_task_that_ended_needs_no_stop() {
    let world = World::new().await;
    let (run, _) = finished_by_claude(&world).await;
    let ended = json!({"status": "completed", "completedAt": world.iso()});
    native(&world, &run, "reviewer", None, ended).await;
    let stopped = world.dispatch(&stop(&run, "reviewer")).await.unwrap();
    assert!(stopped.stored_events.is_empty());
    assert!(requests(&world, "stop:reviewer").await.is_empty());
    let after = world.projection("a").await;
    let task = record(&after, "subagents", "reviewer");
    assert_eq!(text(task, "status"), Some("completed"));
}

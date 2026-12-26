#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::runtime_request_respond::tests::{
    ask, attach, idle, live, refusal, request, stored,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::on;

fn dismiss(name: &str, request_id: &str) -> Value {
    let fields = json!({"commandId": format!("dismiss:{name}"), "requestId": request_id});
    on("a", "thread.user-input.dismiss", fields)
}

/// The direct dismissal; `thread.settle` is not ported here.
#[tokio::test]
async fn dismisses_message_capable_questions_directly_and_while_settling() {
    let world = idle().await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    world
        .dispatch(&dismiss("question", "question"))
        .await
        .unwrap();
    let request = stored(&world, "runtimeRequests", "question").await;
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["decision"], "cancel");
    let node = stored(&world, "nodes", "node:question").await;
    assert_eq!(node["status"], "cancelled");
    let item = stored(&world, "turnItems", "item:question").await;
    assert_eq!(item["status"], "cancelled");
    let dismissed = world.projection("a").await;
    assert_eq!(dismissed["messages"], json!([]));
    assert_eq!(dismissed["runs"], json!([]));
    assert_eq!(
        refusal(&world, &dismiss("again", "question")).await,
        "This question has already been answered."
    );
}

/// The dismissal of a question in a thread with history that cannot be read any more.
#[tokio::test]
async fn dispatches_metadata_queue_resume_and_request_controls_without_hydrating_unrelated_history()
{
    let world = idle().await;
    world
        .sql(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
             VALUES ('obsolete', 'a', NULL, NULL, 'assistant', 0, 'now', 'now', '{\"obsolete\":true}')",
        )
        .await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    world
        .dispatch(&dismiss("question", "question"))
        .await
        .unwrap();
    let store = &world.orchestrator.orchestrator.projection_store;
    let response = store.get_runtime_response_context("a", "question").await;
    let response = response.unwrap();
    assert_eq!(response.request.unwrap()["status"], "resolved");
    assert_eq!(response.node.unwrap()["status"], "cancelled");
    assert_eq!(response.item.unwrap()["status"], "cancelled");
}

#[tokio::test]
async fn keeps_the_stores_read_failure_as_the_cause_when_a_command_projection_fails() {
    let world = idle().await;
    world
        .sql(
            "INSERT INTO orchestration_v2_projection_runtime_requests
             (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json)
             VALUES ('unreadable', 'a', 'node:unreadable', 'user-input', 'pending', 'now', '{}')",
        )
        .await;
    let failure = world.refused(&dismiss("unreadable", "unreadable")).await;
    assert_eq!(failure.tag(), "OrchestratorProjectionError");
    assert!(failure.cause().is_some());
}

#[tokio::test]
async fn a_request_that_a_provider_waits_for_cannot_be_dismissed() {
    let world = idle().await;
    attach(&world).await;
    ask(&world, "live", Value::Null, live()).await;
    let approval = json!({"kind": "command", "responseCapability": {"type": "message"}});
    request(&world, "approval", approval).await;
    for name in ["live", "approval"] {
        assert_eq!(
            refusal(&world, &dismiss(name, name)).await,
            "This question needs an answer. Answer it or stop the turn."
        );
    }
    assert_eq!(
        refusal(&world, &dismiss("unknown", "unknown")).await,
        "This question has already been answered."
    );
}

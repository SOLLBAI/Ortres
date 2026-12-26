#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::command_policy::ensure_queued_messages::ensure_context_handoff;
use crate::orchestrator::closure::projection_error;
use crate::orchestrator::helpers::{list, text};
use crate::orchestrator::queue::QueuedRunStartError;
use crate::orchestrator::world::{World, claude, codex, create, message};

/// Thread `a` with a run of `message:active`.
async fn started() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    world
}

/// What `ensureContextHandoff` refuses.
fn unsupported() -> QueuedRunStartError {
    let refused = ensure_context_handoff(
        "command",
        "a",
        "codex",
        false,
        false,
        false,
        false,
        "full_thread_summary",
    );
    refused.unwrap_err().into()
}

fn unreadable() -> QueuedRunStartError {
    projection_error("a")("the disk is full").into()
}

#[tokio::test]
async fn only_a_refused_handoff_gets_a_code_of_its_own() {
    for (cause, code, class) in [
        (
            unsupported(),
            "context_handoff_unsupported",
            "validation_error",
        ),
        (unreadable(), "queued_start_failed", "unknown"),
    ] {
        let world = started().await;
        let queued = world.queued("a", "queued", json!({}), json!({})).await;
        let orchestrator = &world.orchestrator.orchestrator;
        orchestrator
            .fail_queued_run_start("a", &cause, None)
            .await
            .unwrap();
        world.settled().await;
        let failure = world.failure_of("a", &queued).await;
        assert_eq!(failure["code"], code);
        assert_eq!(failure["class"], class);
        // The cause can hold text that no client may see.
        assert!(!failure.to_string().contains("the disk is full"));
        let failed = world.run_of("a", "queued").await;
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["queuePosition"], Value::Null);
        assert_eq!(failed["completedAt"], json!(world.iso()));
        for (records, id) in [("nodes", "rootNodeId"), ("attempts", "activeAttemptId")] {
            let row = world.row("a", records, &queued[id]).await;
            assert_eq!(row["status"], "failed", "{records}");
        }
    }
}

#[tokio::test]
async fn checks_a_queued_scheduled_goal_against_the_threads_current_provider_at_start() {
    let world = started().await;
    let goal = json!({"text": "/goal pause", "scheduledTaskId": "task"});
    let queued = world.queued("a", "goal", goal, json!({})).await;
    let switched = json!({"modelSelection": claude(), "providerInstanceId": "claude"});
    world.set_thread("a", switched).await;
    world.end("a", "active", "completed").await;
    world.resume().await;
    assert_eq!(world.starts().await.len(), 1);
    assert_eq!(world.run_of("a", "goal").await["status"], "failed");
    let failure = world.failure_of("a", &queued).await;
    assert_eq!(failure["code"], "queued_start_failed");
}

/// The next message would fail the same way, so a person decides.
#[tokio::test]
async fn holds_the_rest_when_the_provider_of_the_next_run_is_gone() {
    let world = started().await;
    let first = world.queued("a", "first", json!({}), json!({})).await;
    let second = world.queued("a", "second", json!({}), json!({})).await;
    let gone = json!({
        "modelSelection": {"instanceId": "missing", "model": "gone"},
        "providerInstanceId": "missing",
    });
    for (run, id) in [(&first, "first"), (&second, "second")] {
        world.set_run(run, gone.clone()).await;
        let named = world.row("a", "messages", &run["userMessageId"]).await;
        let mut named = named;
        named
            .as_object_mut()
            .unwrap()
            .remove("followsThreadSelection");
        world
            .write(vec![json!({
                "type": "message.updated",
                "threadId": "a",
                "runId": run["id"],
                "payload": named,
            })])
            .await;
        assert_eq!(world.run_of("a", id).await["status"], "queued");
    }
    world.end("a", "active", "completed").await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "first failed", "second queued held"]
    );
}

#[tokio::test]
async fn a_run_without_its_records_fails_instead_of_blocking_the_queue() {
    let world = started().await;
    let broken = world
        .queued("a", "broken", json!({}), json!({"activeAttemptId": null}))
        .await;
    world.queued("a", "next", json!({}), json!({})).await;
    world.end("a", "active", "completed").await;
    assert_eq!(world.run_of("a", "broken").await["status"], "failed");
    let failure = world.failure_of("a", &broken).await;
    assert_eq!(failure["class"], "unknown");
    assert_eq!(world.starts().await.len(), 1);
}

/// Clients whose snapshot left the hidden prompt out show it beside the error.
#[tokio::test]
async fn shows_the_prompt_of_a_steer_that_fell_back_to_the_queue() {
    let world = started().await;
    let queued = world.queued("a", "queued", json!({}), json!({})).await;
    let ordinal = queued["ordinal"].as_i64().unwrap();
    let prompt = json!({
        "messageId": "message:queued",
        "text": "Text of queued",
        "attachments": [],
        "inputIntent": "steer",
        "createdBy": "user",
        "creationSource": "web",
        "status": "pending",
        "completedAt": null,
    });
    let prompt = world.item("a", ordinal, "user_message", prompt).await;
    let before = world.sequence("a").await;
    let orchestrator = &world.orchestrator.orchestrator;
    orchestrator
        .fail_queued_run_start("a", &unreadable(), None)
        .await
        .unwrap();
    let shown = world.row("a", "turnItems", &prompt["id"]).await;
    assert_eq!(shown["status"], "failed");
    assert_eq!(shown["completedAt"], json!(world.iso()));
    let types = world
        .rows(&format!(
            "SELECT event_type FROM orchestration_events WHERE sequence > {before} ORDER BY sequence"
        ))
        .await;
    assert_eq!(
        types[..5],
        [
            "turn-item.updated",
            "run-attempt.updated",
            "node.updated",
            "turn-item.updated",
            "run.updated"
        ]
    );
}

#[tokio::test]
async fn fails_only_the_run_that_was_to_start() {
    let world = started().await;
    world.queued("a", "first", json!({}), json!({})).await;
    let chosen = world.queued("a", "chosen", json!({}), json!({})).await;
    let orchestrator = &world.orchestrator.orchestrator;
    let chosen_id = text(&chosen, "id");
    for _ in 0..2 {
        // The second time it is no longer queued, so nobody takes another run for it.
        orchestrator
            .fail_queued_run_start("a", &unreadable(), chosen_id)
            .await
            .unwrap();
    }
    assert_eq!(world.run_of("a", "first").await["status"], "queued");
    assert_eq!(world.run_of("a", "chosen").await["status"], "failed");
    let projection = world.projection("a").await;
    let errors = list(&projection, "turnItems").iter();
    assert_eq!(errors.filter(|item| item["type"] == "error").count(), 1);
    assert_eq!(chosen["modelSelection"], codex());
}

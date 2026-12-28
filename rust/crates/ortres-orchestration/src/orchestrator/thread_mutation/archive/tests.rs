#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::errors::OrchestratorError;
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, create, message, on};

/// "cancels preparing work on archive and keeps it cancelled through replay".
#[tokio::test]
async fn cancels_preparing_work_and_keeps_it_cancelled() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let deferred = json!({"dispatchMode": {"type": "defer_start"}});
    world.dispatch(&message("a", "1", deferred)).await.unwrap();
    let before = world.projection("a").await;
    assert_eq!(list(&before, "runs").len(), 1);
    assert!(list(&before, "subagents").is_empty());
    let run = before["runs"][0].clone();
    assert_eq!(run["status"], "preparing");
    let preparation = list(&before, "turnItems")
        .iter()
        .find(|item| item["type"] == "command_execution")
        .unwrap()
        .clone();
    assert_eq!(preparation["status"], "running");

    let archive = on("a", "thread.archive", json!({}));
    let first = world.dispatch(&archive).await.unwrap();
    assert_eq!(
        world.dispatch(&archive).await.unwrap().sequence,
        first.sequence
    );

    let cancelled = async || {
        let projection = world.projection("a").await;
        let ended = &projection["runs"][0];
        assert_eq!(ended["status"], "cancelled");
        assert_eq!(ended["queuePosition"], Value::Null);
        assert!(ended["completedAt"].is_string());
        for records in ["attempts", "nodes"] {
            assert_eq!(projection[records][0]["status"], "cancelled");
            assert!(projection[records][0]["completedAt"].is_string());
        }
        let item = list(&projection, "turnItems")
            .iter()
            .find(|item| item["id"] == preparation["id"])
            .unwrap();
        assert_eq!(item["status"], "cancelled");
        assert_eq!(item["title"], "Workspace preparation cancelled");
        assert_eq!(item["completedAt"], ended["completedAt"]);
        assert_eq!(item["updatedAt"], ended["completedAt"]);
    };
    assert!(world.thread("a").await["archivedAt"].is_string());
    cancelled().await;
    world.rebuild().await;
    cancelled().await;

    // Late preparation callbacks do not revive the run, even after reopening.
    let unarchive = on("a", "thread.unarchive", json!({}));
    world.dispatch(&unarchive).await.unwrap();
    let failure = json!({
        "class": "validation_error",
        "message": "Late preparation failure",
        "code": null,
        "retryable": false,
    });
    for (callback, fields) in [
        ("prepared-run.progress", json!({"phase": "setup"})),
        ("prepared-run.release", json!({})),
        ("prepared-run.fail", json!({"failure": failure})),
    ] {
        let fields = spread(&json!({"runId": run["id"]}), fields);
        let refused = world.refused(&on("a", callback, fields)).await;
        assert!(matches!(refused, OrchestratorError::Dispatch { .. }));
    }
    cancelled().await;
    world.rebuild().await;
    cancelled().await;
}

#[tokio::test]
async fn refuses_to_archive_over_a_running_delegated_task() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let now = world.iso();
    let task = json!({
        "id": "node:task",
        "threadId": "a",
        "runId": null,
        "parentNodeId": "node:parent",
        "origin": "app_owned",
        "createdBy": "agent",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerThreadId": null,
        "childThreadId": "child",
        "nativeTaskRef": null,
        "prompt": "Work",
        "title": null,
        "model": null,
        "status": "running",
        "result": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
    });
    let event = json!({"type": "subagent.updated", "threadId": "a", "payload": task});
    world.write(vec![event]).await;

    let refused = world.refused(&on("a", "thread.archive", json!({}))).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some(
            "Thread a has running delegated tasks. Wait for them or cancel them before archiving."
                .to_owned()
        )
    );
}

#[tokio::test]
async fn refuses_every_change_to_a_deleted_thread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world
        .dispatch(&on("a", "thread.delete", json!({})))
        .await
        .unwrap();

    let refused = world.refused(&on("a", "thread.archive", json!({}))).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is deleted.".to_owned())
    );
}

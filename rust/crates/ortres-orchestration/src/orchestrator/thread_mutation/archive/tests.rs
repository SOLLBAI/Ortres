#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::list;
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

    // Late preparation callbacks must not revive archived runs, even after reopen.
    let unarchive = on("a", "thread.unarchive", json!({}));
    world.dispatch(&unarchive).await.unwrap();
    let failure = json!({
        "class": "validation_error",
        "message": "Late preparation failure",
        "code": null,
        "retryable": false,
    });
    for (command_type, fields) in [
        ("prepared-run.progress", json!({"phase": "setup"})),
        ("prepared-run.release", json!({})),
        ("prepared-run.fail", json!({"failure": failure})),
    ] {
        let mut callback = on("a", command_type, fields);
        callback["runId"] = run["id"].clone();
        world.refused(&callback).await;
    }
    cancelled().await;
}

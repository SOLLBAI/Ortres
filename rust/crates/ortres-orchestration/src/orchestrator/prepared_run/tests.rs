#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::stop::test_fixture::{
    items, queued, record, requests, run as later_run, runs, status, stored,
};
use crate::orchestrator::world::{World, create, message, on};

/// A thread whose first run waits for its workspace. Answers the run.
async fn preparing(world: &World) -> Value {
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let worktree = json!({"type": "worktree", "baseRef": "main"});
    let deferred = json!({
        "dispatchMode": {"type": "defer_start", "workspaceStrategy": worktree},
    });
    world
        .dispatch(&message("a", "a-1", deferred))
        .await
        .unwrap();
    world.run("a", 1).await
}

fn prepared(step: &str, run: &Value, fields: Value) -> Value {
    let command = on(
        "a",
        &format!("prepared-run.{step}"),
        json!({"runId": run["id"]}),
    );
    spread(&command, fields)
}

fn failed(run: &Value) -> Value {
    let failure = json!({
        "class": "validation_error",
        "message": "Git could not reach the remote.",
        "code": null,
        "retryable": true,
    });
    prepared("fail", run, json!({"failure": failure}))
}

fn cause(error: &OrchestratorError) -> String {
    std::error::Error::source(error).unwrap().to_string()
}

/// What `prepared-run.progress`, `release` and `fail` answer for a run that does not wait.
async fn refuses_late_callbacks(world: &World, run: &Value) {
    let run_id = text(run, "id").unwrap();
    let sequence = world.sequence("a").await;
    for command in [
        prepared("progress", run, json!({"phase": "setup"})),
        prepared("release", run, json!({})),
        failed(run),
    ] {
        let late = spread(
            &command,
            json!({"commandId": format!("late:{}", command["type"])}),
        );
        let refused = world.refused(&late).await;
        assert!(matches!(refused, OrchestratorError::Dispatch { .. }));
        assert_eq!(
            cause(&refused),
            format!("Run {run_id} is not awaiting workspace preparation.")
        );
    }
    assert_eq!(world.sequence("a").await, sequence);
}

/// The steps of the recorded sequence "prepares a worktree before the run starts".
#[tokio::test]
async fn reports_and_releases_a_run_once_its_workspace_is_there() {
    let world = World::new().await;
    let run = preparing(&world).await;
    assert_eq!(runs(&world, "a").await, ["preparing"]);
    for (phase, title) in [
        ("worktree", "Preparing worktree"),
        ("setup", "Starting setup script"),
    ] {
        let fields = json!({"commandId": phase, "phase": phase});
        let progress = prepared("progress", &run, fields);
        let progress = world.dispatch(&progress).await.unwrap();
        assert_eq!(World::event_types(&progress), ["turn-item.updated"]);
        let projection = world.projection("a").await;
        assert_eq!(items(&projection, "command_execution")[0]["title"], title);
    }
    let thread = spread(
        &world.thread("a").await,
        json!({"worktreePath": "/work/tree"}),
    );
    world
        .write(vec![stored("thread.metadata-updated", &thread)])
        .await;
    let released = world.dispatch(&prepared("release", &run, json!({}))).await;
    assert_eq!(
        World::event_types(&released.unwrap()),
        [
            "checkpoint-scope.created",
            "node.updated",
            "turn-item.updated",
            "run.updated"
        ]
    );
    let after = world.projection("a").await;
    assert_eq!(runs(&world, "a").await, ["starting"]);
    assert_eq!(after["checkpointScopes"][0]["cwd"], "/work/tree");
    let preparation = items(&after, "command_execution")[0];
    assert_eq!(preparation["status"], "completed");
    assert_eq!(preparation["title"], "Workspace ready");
    let expected = [json!({"type": "provider-turn.start", "runId": run["id"]})];
    assert_eq!(requests(&world, "prepared-run.release:a").await, expected);
    refuses_late_callbacks(&world, &run).await;
}

/// `ThreadLaunchService`: "holds a message queued during setup when the workspace preparation %s",
/// for `fails`. The reaction that holds the queue is of another module, so the hold is written.
#[tokio::test]
async fn a_failed_preparation_ends_its_run_and_a_retry_releases_the_queue_it_held() {
    let world = World::new().await;
    let run = preparing(&world).await;
    let waiting = queued(&world, "a", json!({})).await;
    world.dispatch(&failed(&run)).await.unwrap();
    let ended = world.projection("a").await;
    assert_eq!(ended["runs"][0]["status"], "failed");
    let attempt_id = text(&run, "activeAttemptId").unwrap();
    assert_eq!(status(&ended, "attempts", attempt_id), "failed");
    let failure = &items(&ended, "error")[0]["failure"];
    assert_eq!(failure["message"], "Git could not reach the remote.");
    assert_eq!(failure["code"], "workspace_preparation_failed");
    let preparation = items(&ended, "command_execution")[0];
    assert_eq!(preparation["output"], "Git could not reach the remote.");
    assert_eq!(preparation["exitCode"], 1);
    refuses_late_callbacks(&world, &run).await;
    let held = spread(&waiting, json!({"queueHeld": true}));
    world.write(vec![stored("run.updated", &held)]).await;

    world
        .dispatch(&prepared("retry", &run, json!({})))
        .await
        .unwrap();
    assert_eq!(runs(&world, "a").await, ["preparing", "queued"]);
    let retried = world.projection("a").await;
    let queued_run_id = text(&waiting, "id").unwrap();
    assert_eq!(record(&retried, "runs", queued_run_id)["queueHeld"], false);
    assert_eq!(status(&retried, "attempts", attempt_id), "pending");
    assert_eq!(items(&retried, "error")[0]["status"], "cancelled");
    let preparation = items(&retried, "command_execution")[0];
    assert_eq!(preparation["status"], "running");
    for key in ["output", "exitCode"] {
        assert!(preparation.get(key).is_none(), "{key}");
    }
    let again = prepared("retry", &run, json!({"commandId": "again"}));
    let refused = world.refused(&again).await;
    let expected = format!(
        "Run {} has no failed workspace preparation to retry.",
        text(&run, "id").unwrap()
    );
    assert_eq!(cause(&refused), expected);
}

/// `ThreadLaunchService`: "holds a message queued during setup when the workspace preparation %s",
/// for `is interrupted`, and the late callbacks of `runtimeLayer`: "cancels preparing work on
/// archive and keeps it cancelled through replay".
#[tokio::test]
async fn a_stop_ends_the_preparation_and_no_late_callback_revives_the_run() {
    let world = World::new().await;
    let run = preparing(&world).await;
    queued(&world, "a", json!({})).await;
    let stop = json!({"runId": run["id"], "holdQueue": true});
    let stop = on("a", "run.interrupt", stop);
    world.dispatch(&stop).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
    let after = world.projection("a").await;
    assert_eq!(after["thread"]["worktreePath"], json!(null));
    let preparation = items(&after, "command_execution")[0];
    assert_eq!(preparation["status"], "interrupted");
    assert_eq!(preparation["title"], "Workspace preparation interrupted");
    refuses_late_callbacks(&world, &run).await;
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
    // It did not fail, so there is nothing to retry.
    world.refused(&prepared("retry", &run, json!({}))).await;
}

/// The worktree is ready at the moment of the stop.
#[tokio::test]
async fn a_stop_and_a_release_at_once_never_leave_a_run_that_starts() {
    for stop_first in [true, false] {
        let world = World::new().await;
        let run = preparing(&world).await;
        let stop = on("a", "thread.stop", json!({}));
        let release = prepared("release", &run, json!({}));
        let (commands, of_stop) = if stop_first {
            ([stop, release], 0)
        } else {
            ([release, stop], 1)
        };
        let results = world.race(&commands).await;
        assert!(results[of_stop].is_ok());
        assert_eq!(runs(&world, "a").await, ["interrupted"]);
        for effect in world.effects("prepared-run.release:a").await {
            assert_eq!(json!(effect.status), "cancelled");
        }
    }
}

#[tokio::test]
async fn a_retry_waits_for_the_active_run_and_leaves_the_hold_of_a_later_one() {
    let world = World::new().await;
    let run = preparing(&world).await;
    world.dispatch(&failed(&run)).await.unwrap();
    let provider_thread_id = text(&run, "providerThreadId").unwrap();
    later_run(&world, "a", 2, provider_thread_id, "starting", None).await;
    let busy = prepared("retry", &run, json!({"commandId": "busy"}));
    let refused = world.refused(&busy).await;
    assert_eq!(cause(&refused), "Another run is active on this thread.");

    queued(&world, "a", json!({})).await;
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    world
        .dispatch(&prepared("retry", &run, json!({})))
        .await
        .unwrap();
    let expected = ["preparing", "interrupted", "queued:held"];
    assert_eq!(runs(&world, "a").await, expected);
}

#[tokio::test]
async fn an_archived_thread_retries_nothing() {
    let world = World::new().await;
    let run = preparing(&world).await;
    world.dispatch(&failed(&run)).await.unwrap();
    let archived = json!({"archivedAt": world.iso()});
    let thread = spread(&world.thread("a").await, archived);
    world.write(vec![stored("thread.archived", &thread)]).await;
    world.refused(&prepared("retry", &run, json!({}))).await;
    assert_eq!(runs(&world, "a").await, ["failed"]);
}

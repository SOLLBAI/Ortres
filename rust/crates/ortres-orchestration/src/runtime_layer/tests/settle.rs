//! Automatic settlement beside a queued wake.

use pretty_assertions::assert_eq;

use super::*;
use crate::orchestrator::helpers::QUEUED_TURN_START_GRACE_MS;

async fn auto_settle(world: &World, command_id: &str) -> Value {
    let threads = &world.runtime.threads;
    let shell = threads.get_thread_shell("a").await.unwrap().unwrap();
    let fields = json!({"commandId": command_id, "snapshotAt": shell["updatedAt"]});
    on("a", "thread.auto-settle", fields)
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:4706
#[tokio::test]
async fn automatic_settlement_refuses_a_held_wake_only_within_the_queued_turn_grace() {
    let world = World::new().await;
    let tree = world.folder.directory("tree");
    world
        .dispatch(create("a", json!({"worktreePath": tree})))
        .await;
    let key = json!({"host": "github.com", "repository": "pingdotgg/t3code", "number": 7});
    let url = "https://github.com/pingdotgg/t3code/pull/7";
    let watching = json!({"watching": true, "link": {"url": url, "source": "agent"}});
    let watch = on("a", "thread.pull-request.watch", spread(&key, watching));
    world.dispatch(watch).await;
    let shell = world.runtime.threads.get_thread_shell("a").await;
    let shell = shell.unwrap().unwrap();
    let started = &shell["pullRequests"][0]["watch"];
    world.dispatch(message("a", "active", json!({}))).await;
    let wake = json!({
        "startedAt": started["startedAt"],
        "watch": spread(started, json!({"headSha": "merged", "wakes": 1})),
        "wake": {
            "messageId": "message:wake",
            "text": "Update",
            "notification": {
                "source": {"kind": "monitor"},
                "outcome": "updated",
                "summary": "#7 merged",
            },
        },
    });
    let sync = on("a", "thread.pull-request-watch.sync", spread(&key, wake));
    world.dispatch(sync).await;
    let active = world.run_of("a", "active").await;
    let wake = world.run_of("a", "wake").await;
    assert_eq!(active["status"], "starting");
    assert_eq!(wake["status"], "queued");
    assert_ne!(wake["queueHeld"], true);

    let updated = |run: &Value, fields: Value| json!({"type": "run.updated", "threadId": "a", "payload": spread(run, fields)});
    let ended = json!({"status": "completed", "completedAt": world.iso()});
    let events = vec![
        updated(&active, ended),
        updated(&wake, json!({"queueHeld": true})),
    ];
    // Startup recovery's command prefix skips the completion reaction, as after a restart.
    let recovery = Some("command:runtime-reconcile:held-wake");
    world.write_by(recovery, events, Vec::new()).await;
    let early = auto_settle(&world, "early").await;
    world.refusal(early).await;

    world.advance(QUEUED_TURN_START_GRACE_MS);
    let late = auto_settle(&world, "late").await;
    world.dispatch(late).await;
    let after = world.projection("a").await;
    assert!(!after["thread"]["settledAt"].is_null());
    assert_eq!(world.run_of("a", "wake").await["status"], "cancelled");
}

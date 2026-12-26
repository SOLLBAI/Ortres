#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, codex, create, message, on};

/// Thread `a` with a completed run, snoozed for `minutes`. Answers when the run completed.
async fn completed_and_snoozed(world: &World, minutes: i64) -> (i64, String) {
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.run("a", 1).await;
    let completed_at = world.clock_millis() + 1000;
    let now = format_iso_millis(completed_at);
    let ended = spread(&run, json!({"status": "completed", "completedAt": now}));
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": ended,
    });
    world.write(vec![event]).await;
    let until = format_iso_millis(world.clock_millis() + 1000 + minutes * 60_000);
    let fields = json!({"snoozedUntil": until});
    world
        .dispatch(&on("a", "thread.snooze", fields))
        .await
        .unwrap();
    (completed_at, until)
}

fn visit(visited_at: &str) -> Value {
    on("a", "thread.visit", json!({"visitedAt": visited_at}))
}

fn mark_unread() -> Value {
    on("a", "thread.mark-unread", json!({}))
}

/// "mark unread retires an expired snooze so a dismissed wake stays dismissed".
#[tokio::test]
async fn retires_an_expired_snooze() {
    let world = World::new().await;
    let (completed_at, until) = completed_and_snoozed(&world, 1).await;
    world.advance(120_000);
    world.dispatch(&visit(&until)).await.unwrap();
    let dismissed = world.thread("a").await;
    assert_eq!(dismissed["lastVisitedAt"], until);

    world.dispatch(&mark_unread()).await.unwrap();
    let expected = json!({
        "lastVisitedAt": format_iso_millis(completed_at - 1),
        "snoozedUntil": null,
        "snoozedAt": null,
        "lastSnoozeWakeAt": until,
    });
    assert_eq!(world.thread("a").await, spread(&dismissed, expected));
}

/// "mark unread leaves a future snooze untouched".
#[tokio::test]
async fn leaves_a_future_snooze() {
    let world = World::new().await;
    let (completed_at, _) = completed_and_snoozed(&world, 60).await;
    world.advance(60_000);
    let now = world.iso();
    world.dispatch(&visit(&now)).await.unwrap();
    let visited = world.thread("a").await;
    assert!(visited["snoozedUntil"].is_string());

    world.dispatch(&mark_unread()).await.unwrap();
    let expected = json!({"lastVisitedAt": format_iso_millis(completed_at - 1)});
    assert_eq!(world.thread("a").await, spread(&visited, expected));
}

/// "marks a never-visited thread's first completion unread".
#[tokio::test]
async fn a_first_completion_is_unread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    assert_eq!(
        world.shell("a").await.unwrap()["lastVisitedAt"],
        Value::Null
    );
    let deferred = |id: &str| {
        let fields = json!({
            "dispatchMode": {"type": "defer_start"},
            "createdBy": "agent",
            "creationSource": "mcp",
        });
        message("a", id, fields)
    };
    world.advance(1000);
    world.dispatch(&deferred("1")).await.unwrap();
    let dispatched_at = world.clock_millis();
    let run = world.run("a", 1).await;
    // `run.interrupt` is not ported yet: the run ends as it does there, in the dispatch's
    // millisecond.
    let changes = json!({
        "status": "interrupted",
        "completedAt": format_iso_millis(dispatched_at),
    });
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": spread(&run, changes),
    });
    world.write(vec![event]).await;

    let ended = world.shell("a").await.unwrap();
    let visited = format_iso_millis(dispatched_at - 1);
    assert_eq!(ended["lastVisitedAt"], visited);
    assert!(ended["latestRunCompletedAt"].as_str().unwrap() > visited.as_str());

    world.advance(1000);
    world.dispatch(&deferred("2")).await.unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["lastVisitedAt"], visited);
}

/// "carries the visited watermark through the V2 shell projection".
#[tokio::test]
async fn carries_the_visited_watermark() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let created = world.thread("a").await;
    assert_eq!(created["lastVisitedAt"], Value::Null);
    let seen = |id: &str, at: &str| {
        let fields = json!({"commandId": id, "visitedAt": at});
        on("a", "thread.visit", fields)
    };
    let stored = |id: &str| {
        format!("SELECT payload_json FROM orchestration_events WHERE command_id = '{id}'")
    };

    let visited = "2026-07-24T01:00:00.000Z";
    world.dispatch(&seen("first", visited)).await.unwrap();
    let thread = world.thread("a").await;
    assert_eq!(thread["lastVisitedAt"], visited);
    assert_eq!(thread["updatedAt"], created["updatedAt"]);
    // A visit stores read state, not a copy of the thread.
    for row in world.rows(&stored("first")).await {
        let payload: Value = serde_json::from_str(&row).unwrap();
        for key in payload.as_object().unwrap().keys() {
            assert!(["lastVisitedAt", "opens", "threadId"].contains(&key.as_str()));
        }
    }
    let stale = seen("stale", "2026-07-24T00:30:00.000Z");
    world.dispatch(&stale).await.unwrap();
    assert_eq!(world.thread("a").await["lastVisitedAt"], visited);
    assert!(world.rows(&stored("stale")).await.is_empty());
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["lastVisitedAt"], visited);
    assert_eq!(shell["updatedAt"], created["updatedAt"]);
    world.refused(&mark_unread()).await;

    world
        .sql(
            "INSERT INTO orchestration_v2_projection_turn_items (
               turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json
             ) VALUES ('item:unreadable', 'a', 1, 'dynamic_tool', 'completed',
               '2026-07-24T01:00:00.000Z', '{broken')",
        )
        .await;
    let next = "2026-07-24T02:00:00.000Z";
    world
        .dispatch(&seen("without-history", next))
        .await
        .unwrap();
    let watermark = world
        .rows(
            "SELECT json_extract(payload_json, '$.lastVisitedAt') || ' ' || updated_at
             FROM orchestration_v2_projection_threads WHERE thread_id = 'a'",
        )
        .await;
    let updated_at = created["updatedAt"].as_str().unwrap();
    assert_eq!(watermark, [format!("{next} {updated_at}")]);
    world.refused(&seen("invalid", "invalid-timestamp")).await;
}

/// "marks unread before the user's last turn when an automatic compaction followed".
#[tokio::test]
async fn marks_unread_before_the_users_turn_not_a_compaction() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let turn_completed = "2026-07-24T10:00:00.000Z";
    let mut events = Vec::new();
    for (ordinal, text, compaction, at) in [
        (1, "Continue", false, turn_completed),
        (2, "/compact", true, "2026-07-24T11:00:00.000Z"),
    ] {
        let run_id = format!("run:{ordinal}");
        let message_id = format!("message:{ordinal}");
        let mut sent = json!({
            "text": text,
            "id": message_id,
            "threadId": "a",
            "runId": run_id,
            "nodeId": null,
            "role": "user",
            "attachments": [],
            "streaming": false,
            "createdBy": "user",
            "creationSource": "web",
            "createdAt": at,
            "updatedAt": at,
        });
        if compaction {
            sent["idleCompaction"] = json!("beforeCacheExpires");
        }
        events.push(json!({"type": "message.updated", "threadId": "a", "payload": sent}));
        let run = json!({
            "id": run_id,
            "threadId": "a",
            "ordinal": ordinal,
            "providerInstanceId": "codex",
            "modelSelection": codex(),
            "providerThreadId": null,
            "userMessageId": message_id,
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": "completed",
            "queuePosition": null,
            "requestedAt": at,
            "startedAt": at,
            "completedAt": at,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        events.push(json!({
            "type": "run.created",
            "threadId": "a",
            "runId": run_id,
            "providerInstanceId": "codex",
            "payload": run,
        }));
    }
    world.write(events).await;

    world.dispatch(&mark_unread()).await.unwrap();

    let before = "2026-07-24T09:59:59.999Z";
    assert_eq!(world.thread("a").await["lastVisitedAt"], before);
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["latestRunCompletedAt"], turn_completed);
    assert_eq!(shell["lastVisitedAt"], before);
    world.dispatch(&visit(turn_completed)).await.unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["lastVisitedAt"], turn_completed);
}

#[tokio::test]
async fn reads_a_visit_time_without_a_zone_as_utc() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();

    let fields = json!({"visitedAt": "2099-07-24T01:00:00"});
    let visit = on("a", "thread.visit", fields);
    world.dispatch(&visit).await.unwrap();

    let thread = world.thread("a").await;
    assert_eq!(thread["lastVisitedAt"], "2099-07-24T01:00:00.000Z");
}

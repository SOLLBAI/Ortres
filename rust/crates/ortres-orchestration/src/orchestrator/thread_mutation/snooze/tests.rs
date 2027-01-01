#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on};

const UNTIL: &str = "2099-07-25T09:00:00.000Z";

fn snooze(command_id: &str) -> Value {
    let fields = json!({"commandId": command_id, "snoozedUntil": UNTIL});
    on("a", "thread.snooze", fields)
}

fn wake() -> Value {
    on("a", "thread.unsnooze", json!({"reason": "user"}))
}

/// "carries snooze, settle and title state through the V2 shell projection".
#[tokio::test]
async fn restamps_the_snooze_and_remembers_the_wake() {
    let world = World::new().await;
    let untitled = json!({"title": "New thread"});
    world.dispatch(&create("a", untitled)).await.unwrap();
    world.dispatch(&snooze("first")).await.unwrap();
    let first = world.iso();
    assert_eq!(world.thread("a").await["snoozedAt"], first);

    world.dispatch(&snooze("again")).await.unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["snoozedUntil"], UNTIL);
    assert_eq!(shell["snoozedAt"], world.iso());
    assert_ne!(shell["snoozedAt"], first);
    assert_eq!(shell["updatedAt"], shell["snoozedAt"]);

    world.dispatch(&wake()).await.unwrap();
    assert_eq!(world.thread("a").await["lastSnoozeWakeAt"], world.iso());

    let settle = on("a", "thread.settle", json!({}));
    world.dispatch(&settle).await.unwrap();
    world.dispatch(&snooze("after-wake")).await.unwrap();
    let seeded = json!({"titleSeed": "Woken thread"});
    world.dispatch(&message("a", "1", seeded)).await.unwrap();
    let thread = world.thread("a").await;
    for key in ["snoozedUntil", "snoozedAt", "settledOverride", "settledAt"] {
        assert_eq!(thread[key], Value::Null, "{key}");
    }
    assert_eq!(thread["title"], "Woken thread");
    assert_eq!(thread["titleRegeneration"]["requestId"], "send:1");
}

/// The `user` case of "a %s message on a snoozed thread keeps the snooze only when automatic"; the
/// notification steers a notice, which is not ported yet.
#[tokio::test]
async fn a_users_message_ends_the_snooze() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&snooze("snooze")).await.unwrap();
    let queued = json!({"dispatchMode": {"type": "queue_after_active"}});
    world.dispatch(&message("a", "1", queued)).await.unwrap();
    assert_eq!(world.thread("a").await["snoozedUntil"], Value::Null);
}

/// "only user messages block snooze with a queued %s run, unless a usage limit holds them", the
/// queued run seeded because queueing a message is not ported yet.
async fn snoozes_with_a_queued_run(kind: &str) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let active = world.run("a", 1).await;
    let now = world.iso();
    let queued = spread(
        &active,
        json!({
            "id": "run:queued",
            "ordinal": 2,
            "userMessageId": "queued",
            "status": "queued",
            "queueHeld": kind != "limited-user",
        }),
    );
    let sent = world.projection("a").await["messages"][0].clone();
    let sender = match kind {
        "notification" => json!({
            "createdBy": "agent",
            "creationSource": "server",
            "notification": {
                "source": {"kind": "background_task"},
                "outcome": "updated",
                "summary": "Background activity updated",
            },
        }),
        "delegated-completion" => json!({
            "createdBy": "agent",
            "creationSource": "server",
            "delegatedCompletion": {
                "parentRunId": active["id"],
                "generation": 1,
                "taskIds": ["node:task"],
            },
        }),
        _ => json!({}),
    };
    let sent = spread(&sent, json!({"id": "queued", "runId": "run:queued"}));
    let sent = spread(&sent, sender);
    let status = if kind == "limited-user" {
        "failed"
    } else {
        "cancelled"
    };
    let ended = spread(&active, json!({"status": status, "completedAt": now}));
    let mut events = vec![
        json!({"type": "run.created", "threadId": "a", "runId": "run:queued", "payload": queued}),
        json!({"type": "message.updated", "threadId": "a", "payload": sent}),
        json!({"type": "run.updated", "threadId": "a", "runId": active["id"], "payload": ended}),
    ];
    if kind == "limited-user" {
        let item = json!({
            "id": "item:limited",
            "type": "error",
            "threadId": "a",
            "runId": active["id"],
            "nodeId": active["rootNodeId"],
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 2,
            "status": "failed",
            "title": "Usage limit reached",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "failure": {
                "class": "usage_limit",
                "message": "Claude API rate limit reached. Try again later.",
                "code": "api_error_429",
                "retryable": true,
                "resetAt": null,
            },
        });
        events.push(json!({
            "type": "turn-item.updated",
            "threadId": "a",
            "runId": active["id"],
            "payload": item,
        }));
    }
    world.write(events).await;
    let runs = world.projection("a").await["runs"].clone();
    assert_eq!(world.run("a", 2).await["status"], "queued");

    if kind == "user" {
        let refused = world.refused(&snooze("snooze")).await;
        assert_eq!(
            refused.cause().map(ToString::to_string),
            Some("Thread a has a queued run and cannot be snoozed.".to_owned())
        );
        assert_eq!(world.thread("a").await["snoozedUntil"], Value::Null);
    } else {
        world.dispatch(&snooze("snooze")).await.unwrap();
        assert_eq!(world.thread("a").await["snoozedUntil"], UNTIL);
        assert_eq!(world.projection("a").await["runs"], runs);
        world.dispatch(&wake()).await.unwrap();
        assert_eq!(world.thread("a").await["snoozedUntil"], Value::Null);
        assert_eq!(world.projection("a").await["runs"], runs);
    }
}

#[tokio::test]
async fn snoozes_past_a_queued_notification() {
    snoozes_with_a_queued_run("notification").await;
}

#[tokio::test]
async fn snoozes_past_a_queued_delegated_completion() {
    snoozes_with_a_queued_run("delegated-completion").await;
}

#[tokio::test]
async fn refuses_past_a_queued_user_message() {
    snoozes_with_a_queued_run("user").await;
}

#[tokio::test]
async fn snoozes_past_a_user_message_a_usage_limit_holds() {
    snoozes_with_a_queued_run("limited-user").await;
}

#[tokio::test]
async fn compares_the_wake_time_as_a_moment_not_as_text() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let fields = json!({"snoozedUntil": "9999-12-31T23:59:59-07:00"});
    let snooze = on("a", "thread.snooze", fields);

    world.dispatch(&snooze).await.unwrap();

    let thread = world.thread("a").await;
    assert_eq!(thread["snoozedUntil"], "+010000-01-01T06:59:59.000Z");
}

#[tokio::test]
async fn refuses_to_snooze_over_a_pending_approval() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.write(vec![pending_approval(&world.iso())]).await;
    let fields = json!({"snoozedUntil": "2099-01-01T00:00:00.000Z"});

    let refused = world.refused(&on("a", "thread.snooze", fields)).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a has a pending approval and cannot be snoozed.".to_owned())
    );
}

#[tokio::test]
async fn snoozes_until_woken_and_wakes_for_attention() {
    use crate::orchestrator::thread_mutation::snooze::INDEFINITE_SNOOZE_UNTIL;
    use crate::thread_settlement_service::is_snoozed;

    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let indefinite = on("a", "thread.snooze", json!({"snoozedIndefinitely": true}));
    world.dispatch(&indefinite).await.unwrap();

    let thread = world.thread("a").await;
    assert_eq!(thread["snoozedUntil"], INDEFINITE_SNOOZE_UNTIL);
    assert_eq!(thread["snoozedIndefinitely"], true);
    assert_eq!(world.shell("a").await.unwrap()["snoozedIndefinitely"], true);
    assert!(is_snoozed(&thread, 0));
    let raised = spread(
        &thread,
        json!({"pendingRuntimeRequest": {
            "kind": "command",
            "createdAt": "9999-01-01T00:00:00.000Z",
        }}),
    );
    assert!(!is_snoozed(&raised, 0));

    world.dispatch(&wake()).await.unwrap();
    let thread = world.thread("a").await;
    assert_eq!(thread["snoozedUntil"], Value::Null);
    assert_eq!(thread["snoozedIndefinitely"], false);
}

fn pending_approval(now: &str) -> serde_json::Value {
    let request = json!({
        "id": "request:one",
        "nodeId": "node:one",
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "command",
        "status": "pending",
        "responseCapability": {"type": "message"},
        "createdAt": now,
        "resolvedAt": null,
    });
    json!({"type": "runtime-request.updated", "threadId": "a", "payload": request})
}

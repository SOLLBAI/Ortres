#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::queue_message::tests::{
    agent, change_run, change_thread, records, refusal, run_of, working,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, message, queue};

const SOURCE: &str = "run:thread:a:ordinal:1";

fn resume(id: &str) -> Value {
    message("a", id, json!({"manualContinuationOfRunId": SOURCE}))
}

/// A run with a message behind it that Stop held. The run still has to end.
async fn held() -> World {
    let world = working(codex()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    change_run(&world, 2, json!({"queueHeld": true})).await;
    world
}

async fn resumes_only_once(world: &World) {
    world.dispatch(&resume("first")).await.unwrap();
    assert_eq!(run_of(world, "queued").await["status"], "queued");
    let resumed = run_of(world, "first").await;
    assert_eq!(resumed["ordinal"], 3);
    assert_eq!(resumed["status"], "starting");
    assert_eq!(resumed["manualContinuationOfRunId"], SOURCE);
    let projection = world.projection("a").await;
    let message = find(list(&projection, "messages"), Some("message:first")).unwrap();
    assert_eq!(message["text"], "");
    assert_eq!(message["notification"]["summary"], "Resumed thread");
    let mut items = list(&projection, "turnItems").iter();
    assert!(!items.any(|item| item["runId"] == resumed["id"] && item["type"] == "user_message"));
    assert_eq!(
        refusal(world, &resume("second")).await,
        "This thread can no longer be resumed from that run."
    );
}

#[tokio::test]
async fn manually_resumes_an_interrupted_run_ahead_of_its_queued_message_only_once() {
    let world = held().await;
    world.ended("a", 1, "interrupted").await;
    resumes_only_once(&world).await;
}

/// A stored recovery stands in for the command that arms it.
#[tokio::test]
async fn manually_resumes_a_usage_limit_run_ahead_of_its_queued_message_only_once() {
    let world = held().await;
    world.failed("a", 1, json!({"resetAt": world.iso()})).await;
    let recovery = json!({
        "runId": SOURCE,
        "resetAt": world.iso(),
        "autoResume": true,
        "snooze": false,
        "requestId": "armed",
    });
    change_thread(&world, json!({"limitRecovery": recovery})).await;
    resumes_only_once(&world).await;
    let scheduled = json!({
        "usageLimitContinuationOfRunId": SOURCE,
        "usageLimitRecoveryRequestId": "armed",
    });
    let scheduled = message("a", "scheduled", agent("server", scheduled));
    world.dispatch(&scheduled).await.unwrap();
    assert_eq!(list(&world.projection("a").await, "runs").len(), 3);
}

#[tokio::test]
async fn a_thread_that_moved_on_is_not_resumed() {
    let world = working(codex()).await;
    let resumable = async |fields: Value| {
        let records = records(&world).await;
        let command = spread(&resume("resume"), fields);
        let orchestrator = &world.orchestrator.orchestrator;
        orchestrator
            .check_manual_continuation(&command, &records)
            .is_ok()
    };
    assert!(!resumable(json!({})).await);
    world.ended("a", 1, "completed").await;
    assert!(!resumable(json!({})).await);
    // A run that failed for another reason is sent again, not resumed.
    change_run(&world, 1, json!({"status": "failed"})).await;
    assert!(!resumable(json!({})).await);
    change_run(&world, 1, json!({"status": "interrupted"})).await;
    assert!(resumable(json!({})).await);
    assert!(!resumable(json!({"dispatchMode": {"type": "queue_after_active"}})).await);
    assert!(!resumable(json!({"manualContinuationOfRunId": "run:gone"})).await);
    let mut asking = records(&world).await;
    asking.runtime_requests.push(json!({"status": "pending"}));
    let orchestrator = &world.orchestrator.orchestrator;
    let refused = orchestrator.check_manual_continuation(&resume("resume"), &asking);
    assert!(refused.is_err());
    let now = world.iso();
    change_thread(&world, json!({"archivedAt": now})).await;
    assert!(!resumable(json!({})).await);
}

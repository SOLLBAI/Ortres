#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::payload_scalars::format_iso_millis;

use crate::orchestrator::message::queue_message::tests::{agent, change_thread, run_of, working};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, message};

const SOURCE: &str = "run:thread:a:ordinal:1";
const MINUTE: i64 = 60_000;

/// `now` and some more.
fn after(world: &World, millis: i64) -> String {
    format_iso_millis(world.clock_millis() + millis)
}

fn resume(id: &str, request_id: Option<&str>) -> Value {
    let fields = json!({
        "text": "Continue where you left off.",
        "usageLimitContinuationOfRunId": SOURCE,
    });
    let fields = spread(
        &fields,
        optional("usageLimitRecoveryRequestId", request_id.map(str::to_owned)),
    );
    message("a", id, agent("server", fields))
}

async fn recover(world: &World, fields: Value) {
    let recovery = match world.thread("a").await["limitRecovery"].take() {
        Value::Null => fields,
        recovery => spread(&recovery, fields),
    };
    change_thread(world, json!({"limitRecovery": recovery})).await;
}

/// A run stopped by a limit that ends in a minute, and a stored recovery that waits for it, which
/// stands in for the command that arms it.
async fn limited() -> World {
    let world = working(codex()).await;
    let reset_at = after(&world, MINUTE);
    world.failed("a", 1, json!({"resetAt": reset_at})).await;
    let recovery = json!({
        "runId": SOURCE,
        "resetAt": reset_at,
        "autoResume": true,
        "snooze": false,
        "requestId": "armed",
    });
    recover(&world, recovery).await;
    world
}

async fn run_count(world: &World) -> usize {
    list(&world.projection("a").await, "runs").len()
}

/// The scenario `resume`, with the send that comes too early.
#[tokio::test]
async fn guards_a_scheduled_usage_limit_continuation_against_resume() {
    let world = limited().await;
    world.dispatch(&resume("early", None)).await.unwrap();
    world
        .dispatch(&resume("early-too", Some("armed")))
        .await
        .unwrap();
    assert_eq!(run_count(&world).await, 1);
    world.advance(MINUTE);
    let command = resume("resumes", Some("armed"));
    world.dispatch(&command).await.unwrap();
    world.dispatch(&command).await.unwrap();
    assert_eq!(run_count(&world).await, 2);
    let run = run_of(&world, "resumes").await;
    assert_eq!(run["status"], "starting");
    assert_eq!(run["usageLimitContinuationOfRunId"], SOURCE);
    let projection = world.projection("a").await;
    let message = find(list(&projection, "messages"), Some("message:resumes")).unwrap();
    assert_eq!(message["text"], "Continue where you left off.");
    assert_eq!(message["createdBy"], "agent");
    assert_eq!(message["creationSource"], "server");
}

/// The scenario `snooze-race`: a snoozed thread keeps its wait, and asks again under a new id.
#[tokio::test]
async fn guards_a_scheduled_usage_limit_continuation_against_a_snooze_race() {
    let world = limited().await;
    world.advance(MINUTE);
    let wake_at = after(&world, MINUTE);
    change_thread(&world, json!({"snoozedUntil": wake_at})).await;
    let raced = resume("raced", Some("armed"));
    let result = world.dispatch(&raced).await.unwrap();
    assert_eq!(World::event_types(&result), ["thread.metadata-updated"]);
    assert_eq!(run_count(&world).await, 1);
    let recovery = world.thread("a").await["limitRecovery"].take();
    assert_eq!(recovery["requestId"], raced["commandId"]);
    assert_eq!(recovery["autoResume"], true);

    world.advance(MINUTE);
    let stale = resume("stale", Some("armed"));
    world.dispatch(&stale).await.unwrap();
    assert_eq!(run_count(&world).await, 1);
    let fresh = resume("fresh", text(&recovery, "requestId"));
    world.dispatch(&fresh).await.unwrap();
    world.dispatch(&fresh).await.unwrap();
    assert_eq!(run_count(&world).await, 2);
}

/// The scenarios `rearm`, `archive`, `stop` and `replacement`, whose commands are stored changes
/// here, and what else ends the wait.
#[tokio::test]
async fn guards_a_scheduled_usage_limit_continuation_against_a_thread_that_changed() {
    let waits = async |world: &World, id: &str| {
        let command = resume(id, Some("armed"));
        world.dispatch(&command).await.unwrap();
        run_count(world).await == 1
    };
    for fields in [
        json!({"requestId": "rearmed"}),
        json!({"autoResume": false}),
        json!({"runId": "run:other"}),
        json!({"resetAt": "2026-05-01T09:00:00.000Z"}),
    ] {
        let world = limited().await;
        world.advance(MINUTE);
        recover(&world, fields.clone()).await;
        assert!(waits(&world, "resumes").await, "{fields}");
        // Only a snoozed thread asks again.
        let recovery = world.thread("a").await["limitRecovery"].take();
        assert_ne!(recovery["requestId"], "send:resumes");
    }
    let world = limited().await;
    world.advance(MINUTE);
    assert!(!waits(&world, "resumes").await);
    let now = "2026-05-01T00:00:30.000Z";
    for fields in [
        json!({"archivedAt": now}),
        json!({"settledOverride": "settled"}),
        json!({"providerInstanceId": "codex_alternate"}),
    ] {
        let world = limited().await;
        world.advance(MINUTE);
        change_thread(&world, fields.clone()).await;
        assert!(waits(&world, "resumes").await, "{fields}");
    }
    let world = limited().await;
    world.advance(MINUTE);
    let replaced = json!({"class": "provider_error", "message": "A replacement failure."});
    world.failed("a", 1, replaced).await;
    assert!(waits(&world, "resumes").await);
}

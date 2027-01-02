//! Stop, from the command to the provider.

use pretty_assertions::assert_eq;

use super::*;
use crate::thread_management_service::{
    ThreadManagementInterruptInput, ThreadManagementInterruptResult,
};

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:12275
#[tokio::test]
async fn interrupts_a_pending_provider_start_without_launching_provider_work() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    let run = world.run_of("a", "1").await;
    assert_eq!(run["status"], "starting");

    let interrupt = ThreadManagementInterruptInput {
        project_id: PROJECT.to_owned(),
        command_id: "interrupt".to_owned(),
        thread_id: "a".to_owned(),
        run_id: text(&run, "id").map(str::to_owned),
        reason: Some("Cancelled before provider start".to_owned()),
    };
    let interrupted = world.runtime.threads.interrupt_thread(&interrupt).await;
    assert!(matches!(
        interrupted.unwrap(),
        ThreadManagementInterruptResult::InterruptRequested { .. }
    ));

    let projection = world.projection("a").await;
    assert_eq!(list(&projection, "runs")[0]["status"], "interrupted");
    assert_eq!(list(&projection, "attempts")[0]["status"], "interrupted");
    let mut nodes = list(&projection, "nodes").iter();
    let root = nodes.find(|node| node["kind"] == "root_turn").unwrap();
    assert_eq!(root["status"], "interrupted");
    let items = list(&projection, "turnItems").iter();
    let of_run = items.filter(|item| item["runId"] == run["id"]);
    let types: Vec<_> = of_run.map(|item| text(item, "type").unwrap()).collect();
    assert_eq!(
        types,
        [
            "user_message",
            "run_interrupt_request",
            "run_interrupt_result"
        ]
    );
    assert!(list(&projection, "providerTurns").is_empty());
    let worker = &world.runtime.effect_worker;
    assert!(!worker.run_once(false, None).await.unwrap());
    assert!(world.provider.prompts().is_empty());
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:10986 and 11038
#[tokio::test]
async fn a_stop_ends_the_turn_and_keeps_the_queue_until_it_is_resumed() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    world.dispatch(queue("a", "2", json!({}))).await;
    world.dispatch(queue("a", "3", json!({}))).await;
    let run = world.run_of("a", "1").await;
    let stop = json!({"runId": run["id"], "holdQueue": true});
    world.dispatch(on("a", "run.interrupt", stop)).await;
    world.work().await;
    world
        .runtime
        .orchestrator
        .resume_queued_runs()
        .await
        .unwrap();
    world.work().await;
    assert_eq!(world.provider.interrupted.lock().unwrap().len(), 1);
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
    assert_eq!(
        world.run_statuses("a").await,
        ["interrupted", "queued", "queued"]
    );
    for id in ["2", "3"] {
        assert_eq!(world.run_of("a", id).await["queueHeld"], true, "{id}");
    }

    world.dispatch(message("a", "next", json!({}))).await;
    world.dispatch(on("a", "queue.resume", json!({}))).await;
    world.work().await;
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
    for _ in 0..3 {
        world.provider.finish();
        world.work().await;
    }
    assert_eq!(
        world.provider.prompts(),
        ["Text of 1", "Text of 2", "Text of 3", "Text of next"]
    );
    let projection = world.projection("a").await;
    let items = list(&projection, "turnItems").iter();
    let prompts = items.filter(|item| item["type"] == "user_message");
    let sent: Vec<_> = prompts
        .map(|item| text(item, "messageId").unwrap())
        .collect();
    assert_eq!(
        sent,
        ["message:1", "message:2", "message:3", "message:next"]
    );
}

#[tokio::test]
async fn a_send_after_a_stop_releases_the_held_queue_in_order() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    world.dispatch(queue("a", "2", json!({}))).await;
    world.dispatch(queue("a", "3", json!({}))).await;
    let run = world.run_of("a", "1").await;
    let stop = json!({"runId": run["id"], "holdQueue": true});
    world.dispatch(on("a", "run.interrupt", stop)).await;
    world.work().await;
    for id in ["2", "3"] {
        assert_eq!(world.run_of("a", id).await["queueHeld"], true, "{id}");
    }

    world.dispatch(message("a", "next", json!({}))).await;
    world.work().await;
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
    for _ in 0..3 {
        world.provider.finish();
        world.work().await;
    }
    assert_eq!(
        world.provider.prompts(),
        ["Text of 1", "Text of 2", "Text of 3", "Text of next"]
    );
    let projection = world.projection("a").await;
    let items = list(&projection, "turnItems").iter();
    let prompts = items.filter(|item| item["type"] == "user_message");
    let sent: Vec<_> = prompts
        .map(|item| text(item, "messageId").unwrap())
        .collect();
    assert_eq!(
        sent,
        ["message:1", "message:2", "message:3", "message:next"]
    );
}

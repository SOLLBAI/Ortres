#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use crate::orchestrator::helpers::list;
use crate::orchestrator::world::{World, create, message};

#[tokio::test]
async fn keeps_a_linked_environments_sender_on_a_started_message() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let linked_sender = json!({
        "environmentId": "environment-linked",
        "threadId": "linked-sending-agent",
        "title": "Linked sending agent",
    });
    let fields = json!({
        "createdBy": "agent",
        "creationSource": "mcp",
        "linkedSender": linked_sender,
    });
    let started = message("a", "started", fields);
    world.dispatch(&started).await.unwrap();
    let projection = world.projection("a").await;
    let message = &projection["messages"][0];
    assert_eq!(message["linkedSender"], linked_sender);
    assert_eq!(message.get("senderThreadId"), None);
    let mut items = list(&projection, "turnItems").iter();
    let item = items.find(|item| item["type"] == "user_message").unwrap();
    assert_eq!(item["linkedSender"], linked_sender);
}

/// The first run ends before the second message, so nothing waits in a queue.
#[tokio::test]
async fn a_message_after_a_finished_run_starts_the_next_one_on_the_same_provider_thread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    let first = world.ended("a", 1, "completed").await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    let second = world.run("a", 2).await;
    assert_eq!(second["status"], "starting");
    assert_eq!(second["providerThreadId"], first["providerThreadId"]);
}

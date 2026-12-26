#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt;
use serde_json::json;

use crate::orchestrator::world::{PROJECT, World, create, message};

#[tokio::test]
async fn orders_project_transactions_and_thread_transactions_in_one_source() {
    let world = World::new().await;
    let mut events = world.orchestrator.stream_stored_events();
    let created = world.dispatch(&create("a", json!({}))).await.unwrap();
    let delivered = events.next().await.unwrap().unwrap();
    assert_eq!(delivered["sequence"], created.sequence);
    // The project's own transaction came first.
    assert!(created.sequence > 1);
    let receipts = world
        .rows(
            "SELECT aggregate_kind || ' ' || aggregate_id FROM orchestration_command_receipts
             ORDER BY result_sequence ASC",
        )
        .await;
    assert_eq!(
        receipts,
        [format!("project {PROJECT}"), "thread a".to_owned()]
    );
}

#[tokio::test]
async fn streams_only_what_a_later_command_stores() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let mut events = world.orchestrator.stream_domain_events();
    let (event, ()) = futures::future::join(events.next(), async {
        world.turns().await;
        world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    })
    .await;
    let event = event.unwrap().unwrap();
    assert_ne!(event["type"], "thread.created");
    assert_eq!(event["threadId"], "a");
}

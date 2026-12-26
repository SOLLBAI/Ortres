#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt;
use serde_json::json;

use crate::orchestrator::errors::OrchestratorError;
use crate::orchestrator::world::{PROJECT, World, create, message};
use crate::thread_find::OrchestrationV2SearchThreadInput;

fn search(thread_id: &str, query: &str) -> OrchestrationV2SearchThreadInput {
    OrchestrationV2SearchThreadInput {
        thread_id: thread_id.to_owned(),
        query: query.to_owned(),
        ..OrchestrationV2SearchThreadInput::default()
    }
}

#[tokio::test]
async fn finds_a_sent_message_and_names_the_thread_it_cannot_search() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sent = message("a", "1", json!({"text": "needle in a haystack"}));
    world.dispatch(&sent).await.unwrap();
    let orchestrator = &world.orchestrator;
    let found = orchestrator.search_thread(search("a", "needle")).await;
    let found = found.unwrap();
    assert_eq!(found.total_matches, 1);
    let frames = orchestrator.search_thread_stream(search("a", "needle"));
    let last = frames.collect::<Vec<_>>().await.pop().unwrap().unwrap();
    assert_eq!(last, found);
    let missing = orchestrator
        .search_thread(search("missing", "needle"))
        .await;
    assert!(matches!(
        missing.unwrap_err(),
        OrchestratorError::Projection { thread_id, .. } if thread_id == "missing"
    ));
}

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

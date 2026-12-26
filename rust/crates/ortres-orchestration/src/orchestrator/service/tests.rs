#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt;
use ortres_store::older_settled;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_projection_window::SnapshotWindowOptions;
use serde_json::{Value, json};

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

#[tokio::test]
async fn lists_threads_and_names_them() {
    let world = World::new().await;
    for id in ["a", "b"] {
        world.dispatch(&create(id, json!({}))).await.unwrap();
    }
    let orchestrator = &world.orchestrator;
    let title = world.thread("a").await["title"].clone();
    let ids = ["a".to_owned(), "missing".to_owned()];
    let titles = orchestrator.get_thread_titles(&ids).await.unwrap();
    assert_eq!(titles, json!({"a": title}));
    let links = orchestrator.get_thread_link_metadata(&ids).await.unwrap();
    assert_eq!(links, json!({"a": {"title": title, "projectId": PROJECT}}));

    let index = orchestrator.list_active_shell_index().await.unwrap();
    let mut listed: Vec<_> = index.into_iter().map(|entry| entry.id).collect();
    listed.sort();
    assert_eq!(listed, ["a", "b"]);
    let active = orchestrator.list_active_threads(Some(PROJECT)).await;
    assert_eq!(active.unwrap().len(), 2);
    let elsewhere = orchestrator.list_active_threads(Some("elsewhere")).await;
    assert!(elsewhere.unwrap().is_empty());
    let settled = older_settled::Query {
        settled_at: world.iso(),
        thread_id: None,
        project_ids: None,
        limit: 10,
    };
    let settled = orchestrator.list_older_settled_threads(&settled).await;
    assert!(settled.unwrap().thread_ids.is_empty());
}

#[tokio::test]
async fn reads_the_snapshots_of_other_services() {
    let world = World::new().await;
    for id in ["a", "b"] {
        world.dispatch(&create(id, json!({}))).await.unwrap();
    }
    let orchestrator = &world.orchestrator;
    let options = ShellRowOptions::default();
    let decode = orchestrator.read_shell_snapshot(&options).await.unwrap();
    let whole = orchestrator.get_shell_snapshot(&options).await.unwrap();
    assert_eq!(whole["threads"].as_array().unwrap().len(), 2);
    assert_eq!(decode().unwrap(), whole);

    let ids = |snapshot: &serde_json::Value| -> Vec<serde_json::Value> {
        let threads = snapshot["threads"].as_array().unwrap();
        threads.iter().map(|thread| thread["id"].clone()).collect()
    };
    let aware = orchestrator.get_agent_awareness_snapshot(Some("b")).await;
    assert_eq!(ids(&aware.unwrap()), ["b"]);
    let requests = orchestrator.get_pull_request_snapshot(Some("a"), false);
    assert_eq!(ids(&requests.await.unwrap()), ["a"]);

    let context = orchestrator.get_checkpoint_context("a").await.unwrap();
    assert!(context.runs.is_empty());
    let missing = orchestrator.get_checkpoint_context("missing").await;
    assert!(matches!(
        missing.err().unwrap(),
        OrchestratorError::Projection { thread_id, .. } if thread_id == "missing"
    ));
}

#[tokio::test]
async fn a_shell_that_does_not_decode_fails_when_it_is_decoded() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world
        .sql("UPDATE orchestration_v2_projection_threads SET payload_json = '{}'")
        .await;
    let options = ShellRowOptions::default();
    let decode = world.orchestrator.read_shell_snapshot(&options).await;
    let failed = decode.unwrap()().unwrap_err();
    assert!(matches!(
        failed,
        OrchestratorError::Projection { thread_id, .. } if thread_id == "thread:shell"
    ));
}

#[tokio::test]
async fn reads_a_thread_with_half_an_emoji() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let sent = message("a", "1", json!({"text": "needle"}));
    world.dispatch(&sent).await.unwrap();
    world
        .sql(
            r#"UPDATE orchestration_v2_projection_threads
               SET payload_json = replace(payload_json, '"title":"', '"title":"\ud83d');
               UPDATE orchestration_v2_projection_turn_items
               SET payload_json = replace(payload_json, 'needle', 'needle \ud83d')"#,
        )
        .await;
    let orchestrator = &world.orchestrator;
    let title = |thread: &Value| thread["title"].as_str().unwrap().starts_with('\u{fffd}');
    let options = SnapshotWindowOptions::default();
    let window = orchestrator.get_thread_snapshot_window("a", &options).await;
    assert!(title(&window.unwrap().projection["thread"]));
    let options = ShellRowOptions::default();
    let shells = orchestrator.get_shell_snapshot(&options).await.unwrap();
    assert!(title(&shells["threads"][0]));
    let shell = orchestrator.get_thread_shell("a").await.unwrap();
    assert!(title(&shell.unwrap()));
    let found = orchestrator.search_thread(search("a", "needle")).await;
    assert_eq!(found.unwrap().total_matches, 1);
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The composed runtime on a real database, with a provider that answers at once.

use std::sync::Arc;

use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::event_sink::test_fixture::{NoHosts, database};
use crate::event_sink::write_effect::CommitProjectCommandInput;
use crate::orchestrator::helpers::{list, text};
use crate::orchestrator::world::commands::{PROJECT, create, message, on};
use crate::provider_session_manager::RuntimeClock;

mod client;
mod client_shell;
mod host;
mod provider;

use host::Host;
use provider::Seen;

const AT: &str = "2026-05-01T00:00:00.000Z";
const AT_MS: i64 = 1_777_593_600_000;

struct World {
    runtime: OrchestrationRuntime,
    host: Arc<Host>,
    provider: Arc<Seen>,
}

impl World {
    async fn new() -> Self {
        let workspace_root = std::env::temp_dir().to_str().unwrap().to_owned();
        let sql = SqlClient::new(database());
        let clock = Arc::new(RuntimeClock(Arc::new(|| AT_MS)));
        let stores = RuntimeStores::open(sql.clone(), Arc::new(NoHosts), clock, true);
        let host = Arc::new(Host {
            workspace_root: workspace_root.clone(),
            ..Host::default()
        });
        let provider = Arc::new(Seen::default());
        let ports = host.ports(&sql, &provider);
        let runtime = layer(stores, ports).await.unwrap();
        let command_id = "command:project".to_owned();
        let event = json!({
            "eventId": "event:project",
            "aggregateKind": "project",
            "aggregateId": PROJECT,
            "occurredAt": AT,
            "commandId": command_id,
            "causationEventId": null,
            "correlationId": null,
            "metadata": {},
            "type": "project.created",
            "payload": {
                "projectId": PROJECT,
                "title": "Project",
                "workspaceRoot": workspace_root,
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": AT,
                "updatedAt": AT,
            },
        });
        let project = CommitProjectCommandInput {
            command_id,
            project_id: PROJECT.to_owned(),
            command_type: "project.created".to_owned(),
            accepted_at: AT.to_owned(),
            event,
        };
        let sink = &runtime.stores.event_sink;
        sink.commit_project_command(project).await.unwrap();
        Self {
            runtime,
            host,
            provider,
        }
    }

    async fn dispatch(&self, command: Value) {
        self.runtime.threads.dispatch(&command).await.unwrap();
    }

    /// Lets the worker do everything that waits in the outbox.
    async fn work(&self) {
        let worker = &self.runtime.effect_worker;
        while worker.drain(100).await.unwrap() > 0 {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
        }
    }

    async fn projection(&self, thread_id: &str) -> Value {
        let threads = &self.runtime.threads;
        threads.get_thread_projection(thread_id).await.unwrap()
    }
}

fn answers(projection: &Value) -> Vec<&str> {
    let items = list(projection, "turnItems").iter();
    items
        .filter(|item| item["type"] == "assistant_message")
        .map(|item| text(item, "text").unwrap())
        .collect()
}

#[tokio::test]
async fn a_message_runs_a_turn_and_a_second_one_goes_on_in_the_same_session() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    world.dispatch(message("a", "2", json!({}))).await;
    world.work().await;

    let projection = world.projection("a").await;
    let runs = list(&projection, "runs");
    let statuses: Vec<_> = runs.iter().map(|run| &run["status"]).collect();
    assert_eq!(statuses, ["completed", "completed"]);
    assert_eq!(
        answers(&projection),
        ["Answer to Text of 1", "Answer to Text of 2"]
    );
    assert_eq!(
        *world.provider.prompts.lock().unwrap(),
        ["Text of 1", "Text of 2"]
    );
    assert_eq!(*world.provider.opened.lock().unwrap(), 1);
    assert_eq!(*world.host.baselines.lock().unwrap(), ["a", "a"]);
    let captures = world.host.captures.lock().unwrap().clone();
    let captured: Vec<_> = captures.iter().map(|input| json!(input.run_id)).collect();
    let run_ids: Vec<_> = runs.iter().map(|run| run["id"].clone()).collect();
    assert_eq!(captured, run_ids);
}

#[tokio::test]
async fn deleting_a_thread_with_its_history_reaches_the_provider() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let delete = on("a", "thread.delete", json!({"deleteProviderHistory": true}));
    world.dispatch(delete).await;
    world.work().await;

    assert_eq!(*world.provider.deleted.lock().unwrap(), ["native:a"]);
    // The shared process stays for its idle timer; only the thread leaves it, and leaves it first.
    assert_eq!(*world.provider.unloaded.lock().unwrap(), ["native:a"]);
    let projection = world.projection("a").await;
    assert!(!projection["thread"]["deletedAt"].is_null());
}

#[tokio::test]
async fn recovery_finds_nothing_to_do_after_a_finished_turn() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let before = world.projection("a").await;

    world.runtime.recovery.recover().await.unwrap();
    world.work().await;

    assert_eq!(world.projection("a").await["runs"], before["runs"]);
    assert_eq!(*world.provider.prompts.lock().unwrap(), ["Text of 1"]);
}

#[tokio::test]
async fn runs_a_turn_by_itself_once_started_and_none_after_the_stop() {
    let world = World::new().await;
    let (workers, recovered) = world.runtime.start().await.unwrap();
    assert_eq!(recovered.skipped_threads, Vec::<String>::new());
    let mut stored = world.runtime.threads.stream_stored_events();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    let completed = async {
        while let Some(event) = stored.next().await {
            let event = &event.unwrap()["event"];
            if event["type"] == "run.updated" && event["payload"]["status"] == "completed" {
                return;
            }
        }
        panic!("the events ended before the run did");
    };
    let limit = std::time::Duration::from_secs(30);
    tokio::time::timeout(limit, completed).await.unwrap();

    world.runtime.stop(workers).await;
    world.dispatch(message("a", "2", json!({}))).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(*world.provider.prompts.lock().unwrap(), ["Text of 1"]);
}

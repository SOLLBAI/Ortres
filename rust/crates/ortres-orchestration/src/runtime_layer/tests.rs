#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The composed runtime on a real database, with a provider that answers at once
//! or when a case says so.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::effect_outbox::{
    EffectOutboxV2Shape, OrchestrationEffectStatusV2, OrchestrationEffectV2,
    PendingOrchestrationEffectV2,
};
use crate::event_sink::test_fixture::{NoHosts, database};
use crate::event_sink::write_effect::{CommitProjectCommandInput, WriteWithEffectsInput};
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::helpers::{find, list, spread, text};
use crate::orchestrator::world::commands::{PROJECT, create, message, on, queue};
use crate::projection_replay;
use crate::provider_session_manager::RuntimeClock;

mod client;
mod client_shell;
mod deletion;
mod host;
mod legacy;
mod provider;
mod queue;
mod restart;
mod rollback;
mod selection;
mod settle;
mod stop;

use host::Host;
use provider::Seen;

const AT: &str = "2026-05-01T00:00:00.000Z";
const AT_MS: i64 = 1_777_593_600_000;

/// A folder of its own for each world, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let id = ortres_provider::provider_core::server_random_uuid::random_uuid_v4();
        let folder = Self(std::env::temp_dir().join(format!("ortres-runtime-layer-{id}")));
        folder.directory("project");
        folder
    }

    /// The path of the directory `name`, which exists from now on.
    fn directory(&self, name: &str) -> String {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path.to_str().unwrap().to_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct World {
    runtime: OrchestrationRuntime,
    host: Arc<Host>,
    provider: Arc<Seen>,
    clock: Arc<AtomicI64>,
    seeded: AtomicU64,
    folder: Folder,
}

/// The runtime of one server process on the database.
async fn start(
    sql: &SqlClient,
    clock: &Arc<AtomicI64>,
    folder: &Folder,
    provider: &Arc<Seen>,
) -> (OrchestrationRuntime, Arc<Host>) {
    let now = Arc::clone(clock);
    let clock = Arc::new(RuntimeClock(Arc::new(move || now.load(Ordering::SeqCst))));
    let stores = RuntimeStores::open(sql.clone(), Arc::new(NoHosts), clock, true);
    let host = Arc::new(Host::new(
        folder.directory("project"),
        folder.directory("attachments"),
        &stores,
    ));
    let ports = host.ports(sql, provider);
    (layer(stores, ports).await.unwrap(), host)
}

impl World {
    async fn new() -> Self {
        let folder = Folder::new();
        let sql = SqlClient::new(database());
        let clock = Arc::new(AtomicI64::new(AT_MS));
        let provider = Arc::new(Seen::default());
        let (runtime, host) = start(&sql, &clock, &folder, &provider).await;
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
                "workspaceRoot": host.workspace_root,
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
            clock,
            seeded: AtomicU64::new(0),
            folder,
        }
    }

    /// Another server process on the same database. The one before is gone without a word, and so
    /// are the turns that its provider still ran.
    async fn restarted(self) -> Self {
        let Self {
            runtime,
            provider,
            clock,
            seeded,
            folder,
            ..
        } = self;
        provider.lose_turns();
        let sql = runtime.stores.sql.clone();
        drop(runtime);
        turns().await;
        clock.fetch_add(1000, Ordering::SeqCst);
        let (runtime, host) = start(&sql, &clock, &folder, &provider).await;
        Self {
            runtime,
            host,
            provider,
            clock,
            seeded,
            folder,
        }
    }

    fn advance(&self, millis: i64) {
        self.clock.fetch_add(millis, Ordering::SeqCst);
    }

    fn iso(&self) -> String {
        format_iso_millis(self.clock.load(Ordering::SeqCst))
    }

    async fn dispatch(&self, command: Value) -> OrchestratorV2DispatchResult {
        self.runtime.threads.dispatch(&command).await.unwrap()
    }

    /// Why the orchestrator refuses `command`, which must leave nothing behind.
    async fn refusal(&self, command: Value) -> String {
        let orchestrator = &self.runtime.orchestrator;
        let thread_id = text(&command, "threadId").unwrap();
        let before = orchestrator.get_thread_event_sequence(thread_id).await;
        let refused = orchestrator.dispatch(&command).await.unwrap_err();
        let after = orchestrator.get_thread_event_sequence(thread_id).await;
        assert_eq!(after.unwrap(), before.unwrap());
        let command_id = text(&command, "commandId").unwrap();
        assert!(self.effects(command_id).await.is_empty());
        refused.cause().unwrap().to_string()
    }

    /// Lets the worker do everything that waits in the outbox, and the runtime react to it.
    async fn work(&self) {
        turns().await;
        for _ in 0..100 {
            if self.runtime.effect_worker.drain(100).await.unwrap() == 0 {
                return;
            }
            turns().await;
        }
        panic!("the outbox never empties");
    }

    /// Stores events as another part of the server does. `id` and `occurredAt` are filled in.
    async fn write(&self, events: Vec<Value>, effects: Vec<PendingOrchestrationEffectV2>) {
        self.write_by(None, events, effects).await;
    }

    /// [`World::write`] of the command `command_id`.
    async fn write_by(
        &self,
        command_id: Option<&str>,
        events: Vec<Value>,
        effects: Vec<PendingOrchestrationEffectV2>,
    ) {
        self.store(command_id, events, effects).await;
        turns().await;
    }

    /// [`World::write_by`] before the runtime reacts to it.
    async fn store(
        &self,
        command_id: Option<&str>,
        events: Vec<Value>,
        effects: Vec<PendingOrchestrationEffectV2>,
    ) {
        let events = events.into_iter().map(|event| {
            let id = self.seeded.fetch_add(1, Ordering::SeqCst);
            let seeded = json!({"id": format!("event:seeded:{id}"), "occurredAt": self.iso()});
            spread(&seeded, event)
        });
        let input = WriteWithEffectsInput {
            command_id: command_id.map(str::to_owned),
            events: events.collect(),
            effects,
            ..WriteWithEffectsInput::default()
        };
        let sink = &self.runtime.stores.event_sink;
        sink.write_with_effects(input).await.unwrap();
    }

    /// Makes the projections again from the event log.
    async fn rebuild(&self) {
        let stores = &self.runtime.stores;
        assert!(projection_replay::rebuild(&stores.sql, &stores.event_sink, &NoHosts).await);
    }

    async fn effects(&self, command_id: &str) -> Vec<OrchestrationEffectV2> {
        let outbox = &self.runtime.stores.event_sink.effect_outbox;
        let effects = outbox.list_by_command_id(command_id.to_owned()).await;
        effects.unwrap()
    }

    async fn effect_statuses(&self, command_id: &str) -> Vec<OrchestrationEffectStatusV2> {
        let effects = self.effects(command_id).await;
        effects.into_iter().map(|effect| effect.status).collect()
    }

    async fn projection(&self, thread_id: &str) -> Value {
        let threads = &self.runtime.threads;
        threads.get_thread_projection(thread_id).await.unwrap()
    }

    /// The run that the message `message:<id>` started or waits for.
    async fn run_of(&self, thread_id: &str, id: &str) -> Value {
        let projection = self.projection(thread_id).await;
        let message_id = format!("message:{id}");
        let mut runs = list(&projection, "runs").iter();
        runs.find(|run| run["userMessageId"] == message_id)
            .unwrap()
            .clone()
    }

    /// The status of every run of the thread, in the order the runs were made.
    async fn run_statuses(&self, thread_id: &str) -> Vec<String> {
        let projection = self.projection(thread_id).await;
        let runs = list(&projection, "runs").iter();
        runs.map(|run| text(run, "status").unwrap().to_owned())
            .collect()
    }
}

/// Lets every task go on until it waits for a command, the provider or the clock.
async fn turns() {
    for _ in 0..500 {
        tokio::task::yield_now().await;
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
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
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
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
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
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
}

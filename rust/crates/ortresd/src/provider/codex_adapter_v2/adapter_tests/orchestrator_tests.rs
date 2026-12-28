//! The cases that run the adapter under the whole orchestrator, with its database and effects.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_orchestration::event_sink::stream::StreamInput;
use ortres_orchestration::event_sink::write_effect::CommitProjectCommandInput;
use ortres_orchestration::provider_session_manager::RuntimeClock;
use ortres_orchestration::runtime_layer::{OrchestrationRuntime, RuntimeStores, layer};
use ortres_orchestration::sql_client::SqlClient;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::watch;

use super::background_tests::{self, command, late, list, turn_with};
use super::failure_tests::{self, capacity_script};
use super::harness::{
    Entry, Gate, Seen, Setup, THREAD_TITLE, exchange, held, lock, model_selection,
};
use super::orchestrator_host::Host;
use crate::project::project_service::test_fixture::{NoHosts, database};

const PROJECT: &str = "project";
const AT: &str = "2026-05-01T00:00:00.000Z";
const AT_MS: i64 = 1_777_593_600_000;

fn replace_workspace(value: &mut Value, workspace: &str) {
    match value {
        Value::String(text) if text == "/workspace" => workspace.clone_into(text),
        Value::Array(values) => {
            for value in values {
                replace_workspace(value, workspace);
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                replace_workspace(value, workspace);
            }
        }
        _ => {}
    }
}

struct World {
    runtime: OrchestrationRuntime,
    seen: Arc<Seen>,
    thread_id: String,
    events: watch::Receiver<Vec<Value>>,
    _base_dir: TempDir,
}

impl World {
    /// A thread in a folder that exists, whose provider follows `entries`.
    async fn new(scenario: &str, mut entries: Vec<Entry>, gate: Option<Gate>) -> Self {
        let mut setup = Setup::new(scenario, Vec::new());
        let workspace = setup.base_dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let workspace = workspace.to_string_lossy().into_owned();
        for entry in &mut entries {
            if let Entry::Expect(frame) | Entry::Emit { frame, .. } = entry {
                replace_workspace(frame, &workspace);
            }
        }
        setup.entries = entries;
        setup.gate = gate;
        let (adapter, seen) = setup.adapter();
        let clock = Arc::new(RuntimeClock(Arc::new(|| AT_MS)));
        let stores =
            RuntimeStores::open(SqlClient::new(database()), Arc::new(NoHosts), clock, true);
        let host = Arc::new(Host {
            workspace_root: workspace.clone(),
        });
        let ports = host.ports(Arc::new(adapter), setup.continuations.clone());
        let runtime = layer(stores, ports).await.unwrap();

        let (stored, events) = watch::channel(Vec::new());
        let mut stream = runtime.stores.event_sink.stream(StreamInput {
            after_sequence: Some(0.0),
            ..StreamInput::default()
        });
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let event = event.unwrap()["event"].clone();
                stored.send_modify(|events| events.push(event));
            }
        });

        let project = CommitProjectCommandInput {
            command_id: "command:project".to_owned(),
            project_id: PROJECT.to_owned(),
            command_type: "project.created".to_owned(),
            accepted_at: AT.to_owned(),
            event: json!({
                "eventId": "event:project",
                "aggregateKind": "project",
                "aggregateId": PROJECT,
                "occurredAt": AT,
                "commandId": "command:project",
                "causationEventId": null,
                "correlationId": null,
                "metadata": {},
                "type": "project.created",
                "payload": {
                    "projectId": PROJECT,
                    "title": "Project",
                    "workspaceRoot": workspace,
                    "defaultModelSelection": null,
                    "scripts": [],
                    "createdAt": AT,
                    "updatedAt": AT,
                },
            }),
        };
        let sink = &runtime.stores.event_sink;
        sink.commit_project_command(project).await.unwrap();
        let world = Self {
            runtime,
            seen,
            thread_id: setup.thread_id(),
            events,
            _base_dir: setup.base_dir,
        };
        let create = json!({
            "type": "thread.create",
            "commandId": "create",
            "threadId": world.thread_id,
            "projectId": PROJECT,
            "title": THREAD_TITLE,
            "modelSelection": model_selection(),
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": workspace,
            "createdBy": "user",
            "creationSource": "web",
        });
        world.dispatch(create).await;
        world
    }

    async fn dispatch(&self, command: Value) {
        let threads = &self.runtime.threads;
        threads.dispatch(&command).await.unwrap();
        self.work().await;
    }

    async fn send(&self, text: &str) {
        let message = json!({
            "type": "message.dispatch",
            "commandId": "send",
            "threadId": self.thread_id,
            "messageId": "message",
            "text": text,
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
            "dispatchMode": { "type": "start_immediately" },
        });
        self.dispatch(message).await;
    }

    /// `worker.drain()`.
    async fn work(&self) {
        while self.runtime.effect_worker.drain(100).await.unwrap() > 0 {}
    }

    /// Waits for a stored event of `event_type` whose payload is `wanted`, and for its effects.
    async fn until(&self, event_type: &str, wanted: impl Fn(&Value) -> bool) {
        let mut events = self.events.clone();
        let stored = events.wait_for(|events| {
            let mut events = events.iter();
            events.any(|event| event["type"] == event_type && wanted(&event["payload"]))
        });
        let reached = tokio::time::timeout(Duration::from_secs(60), stored).await;
        assert!(
            reached.is_ok_and(|stored| stored.is_ok()),
            "never stored; script: {:?}; events: {:#?}",
            lock(&self.seen.failure),
            *self.events.borrow()
        );
        self.work().await;
    }

    async fn until_run_completed(&self) {
        self.until("run.updated", |run| run["status"] == "completed")
            .await;
    }

    async fn until_command(&self, status: &str) {
        self.until("turn-item.updated", |item| {
            item["type"] == "command_execution" && item["status"] == status
        })
        .await;
    }

    async fn projection(&self) -> Value {
        let threads = &self.runtime.threads;
        threads
            .get_thread_projection(&self.thread_id)
            .await
            .unwrap()
    }

    /// `key` of each `list` row.
    async fn column(&self, list: &str, key: &str) -> Vec<Value> {
        let projection = self.projection().await;
        let rows = projection[list].as_array().unwrap();
        rows.iter().map(|row| row[key].clone()).collect()
    }

    async fn commands(&self) -> Vec<Value> {
        let projection = self.projection().await;
        let items = projection["turnItems"].as_array().unwrap();
        items
            .iter()
            .filter(|item| item["type"] == "command_execution")
            .cloned()
            .collect()
    }

    async fn pending_background_tasks(&self) -> usize {
        let threads = &self.runtime.threads;
        let shell = threads.get_thread_shell(&self.thread_id).await.unwrap();
        let tasks = &shell.unwrap()["pendingBackgroundTasks"];
        tasks.as_array().unwrap().len()
    }

    fn assert_script_followed(&self) {
        assert_eq!(*lock(&self.seen.failure), None);
    }
}

// CodexAdapterV2.test.ts:5945, the "recover" row through the orchestrator
#[tokio::test(start_paused = true)]
async fn a_run_goes_on_while_a_model_at_capacity_is_tried_again() {
    let world = World::new("capacity-retry", capacity_script("recover"), None).await;
    world.send(failure_tests::PROMPT).await;
    world
        .until("turn-item.updated", |item| {
            item["type"] == "error" && item["status"] == "running" && !item["retry"].is_null()
        })
        .await;
    assert_eq!(world.column("runs", "status").await, ["running"]);
    world.until_run_completed().await;
    assert_eq!(world.column("runs", "status").await, ["completed"]);
    assert_eq!(
        world.column("providerTurns", "status").await,
        ["failed", "completed"]
    );
    let roles = world.column("messages", "role").await;
    assert_eq!(roles.iter().filter(|role| **role == "user").count(), 1);
    world.assert_script_followed();
}

// CodexAdapterV2.test.ts:7988
#[tokio::test]
async fn stops_a_completed_runs_background_command_without_a_client_supplied_run() {
    let mut entries = turn_with([command("inProgress")]);
    entries.extend(list(4, &["4242"]));
    entries.extend(exchange(
        5,
        "thread/backgroundTerminals/terminate",
        json!({ "threadId": background_tests::THREAD, "processId": "4242" }),
        json!({ "result": { "terminated": true } }),
    ));
    let world = World::new("background-stop", entries, None).await;
    world.send(background_tests::PROMPT).await;
    world.until_run_completed().await;
    assert_eq!(world.pending_background_tasks().await, 1);
    let stop = json!({
        "type": "thread.stop", "commandId": "stop", "threadId": world.thread_id,
    });
    world.dispatch(stop).await;
    world.until_command("interrupted").await;
    assert_eq!(world.column("runs", "status").await, ["completed"]);
    assert_eq!(world.pending_background_tasks().await, 0);
    let terminated = world.seen.params_of("thread/backgroundTerminals/terminate");
    assert_eq!(terminated.len(), 1);
    world.assert_script_followed();
}

// CodexAdapterV2.test.ts:8116
#[tokio::test]
async fn ends_a_background_command_when_its_codex_process_is_gone() {
    let mut entries = turn_with([command("inProgress")]);
    entries.push(Entry::Exit);
    let world = World::new("background-stop-untracked", entries, None).await;
    world.send(background_tests::PROMPT).await;
    world.until_run_completed().await;
    // regression: #37290 the command stayed running, and the thread waiting, until Stop.
    world.until_command("interrupted").await;
    let commands = world.commands().await;
    let statuses: Vec<_> = commands.iter().map(|item| &item["status"]).collect();
    assert_eq!(statuses, ["interrupted"]);
    assert_eq!(world.column("runs", "status").await, ["completed"]);
    assert_eq!(world.pending_background_tasks().await, 0);
}

// CodexAdapterV2.test.ts:8216
#[tokio::test]
async fn records_a_commands_late_result_after_its_run_stopped_listening() {
    let mut entries = turn_with([command("inProgress")]);
    entries.extend(list(4, &[]));
    entries.push(late(command("completed")));
    let (release, gate) = held("late");
    let world = World::new("background-late-result", entries, Some(gate)).await;
    world.send(background_tests::PROMPT).await;
    world.until_command("cancelled").await;
    world.until_run_completed().await;
    assert_eq!(world.pending_background_tasks().await, 0);
    release.send_replace(true);
    world.until_command("completed").await;
    world.assert_script_followed();
    let commands = world.commands().await;
    let results: Vec<_> = commands
        .iter()
        .map(|item| json!([item["status"], item["exitCode"], item["output"]]))
        .collect();
    assert_eq!(results, [json!(["completed", 0, "CODEX_BG_WAKE_DONE\n"])]);
}

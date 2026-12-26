#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Tasks of thread `a`, for the tests of this folder.

use ortres_provider::provider_core::server_id_allocator::derive;
use serde_json::{Value, json};

use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::world::{World, codex, create, message};

/// `task:<id>`: the agent of `run` delegates "Do <id>".
pub fn request(run: &Value, id: &str, fields: Value) -> Value {
    let command = json!({
        "type": "delegated_task.request",
        "createdBy": "agent",
        "creationSource": "mcp",
        "commandId": format!("task:{id}"),
        "parentThreadId": run["threadId"],
        "parentRunId": run["id"],
        "parentNodeId": run["rootNodeId"],
        "task": format!("Do {id}"),
        "modelSelection": codex(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
    });
    spread(&command, fields)
}

/// `remote:<id>`: [`request`] of a task that runs in the linked environment `environment:box`.
#[allow(dead_code)]
pub fn remote_request(run: &Value, id: &str, fields: Value) -> Value {
    let command = json!({
        "type": "delegated_task.remote.request",
        "commandId": format!("remote:{id}"),
        "parentThreadId": run["threadId"],
        "parentRunId": run["id"],
        "parentNodeId": run["rootNodeId"],
        "task": format!("Do {id}"),
        "driver": "remote",
        "modelSelection": codex(),
        "remoteChild": remote_child(),
    });
    spread(&command, fields)
}

pub fn remote_child() -> Value {
    json!({"environmentId": "environment:box", "threadId": "on-the-box", "label": "Box"})
}

/// The child thread of [`request`].
pub fn child_of(id: &str) -> String {
    derive::delegated_task_thread(&format!("task:{id}"))
}

/// The task that a command starts.
pub fn task_id(command_id: &str) -> Value {
    json!(derive::delegated_task_node(command_id))
}

/// The reason that the orchestrator gives for refusing `command`.
pub async fn refusal(world: &World, command: &Value) -> String {
    match world.refused(command).await {
        OrchestratorError::Dispatch {
            cause: Some(cause), ..
        } => cause.to_string(),
        error => panic!("{error}"),
    }
}

/// Thread `a` whose turn runs, and the run.
pub async fn working() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    let run = world.running("a", 1).await;
    (world, run)
}

impl World {
    /// The task's record on `a`.
    pub async fn task(&self, id: &Value) -> Value {
        self.row("a", "subagents", id).await
    }

    /// Ends the only run of the child of `task:<id>` and stores its result, as finalization does.
    /// The reactions to a run's end skip commands of the recovery, so nothing wakes `a`.
    pub async fn task_finished(&self, id: &str, fields: Value) {
        let child = child_of(id);
        let run = self.run(&child, 1).await;
        let task = self.task(&task_id(&format!("task:{id}"))).await;
        self.advance(1000);
        let now = self.iso();
        let end = json!({"status": "completed", "completedAt": now});
        let result = spread(&end, json!({"result": format!("Done {id}")}));
        let events = [
            ("run.updated", &run, end),
            ("subagent.updated", &task, spread(&result, fields)),
        ];
        let events = events.into_iter().map(|(event_type, row, end)| {
            json!({
                "id": format!("event:finished:{id}:{event_type}"),
                "type": event_type,
                "threadId": row["threadId"],
                "runId": row["runId"].as_str().or(row["id"].as_str()),
                "occurredAt": now,
                "payload": spread(row, end),
            })
        });
        let input = WriteWithEffectsInput {
            command_id: Some(format!("command:runtime-reconcile:{id}")),
            events: events.collect(),
            ..WriteWithEffectsInput::default()
        };
        self.sink.write_with_effects(input).await.unwrap();
        self.settled().await;
        assert_eq!(
            text(&self.run(&child, 1).await, "status"),
            Some("completed")
        );
    }
}

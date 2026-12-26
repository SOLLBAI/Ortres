#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Messages that wait, as `dispatchMessage: queue` stores them, for tests that must not wait for
//! that arm.

use ortres_provider::provider_core::server_id_allocator::derive;
use serde_json::{Value, json};

use crate::effect_outbox::PendingOrchestrationEffectV2;
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::helpers::{find, list, spread, text};
use crate::orchestrator::queue::StartNextQueuedRun;
use crate::orchestrator::world::World;
use crate::orchestrator::world::services::provider;

/// The fields of a message that replays what the provider did on its own.
pub fn wake() -> Value {
    json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "notification": {
            "source": {"kind": "background_task"},
            "outcome": "updated",
            "summary": "Background activity updated",
        },
    })
}

/// The fields of a message from another agent.
pub fn agent() -> Value {
    json!({"createdBy": "agent", "creationSource": "mcp"})
}

impl World {
    /// Stores `message:<id>` at the end of the queue. `message` and `run` replace fields of these
    /// records; a `modelSelection` of `run` is one that the sender named. Answers the run.
    pub async fn queued(&self, thread_id: &str, id: &str, message: Value, run: Value) -> Value {
        let projection = self.projection(thread_id).await;
        let thread = &projection["thread"];
        let runs = list(&projection, "runs");
        let ordinals = runs.iter().map(|run| run["ordinal"].as_i64().unwrap());
        let ordinal = ordinals.max().unwrap_or(0) + 1;
        let waiting = runs.iter().filter(|run| run["status"] == "queued").count();
        let model_selection = run.get("modelSelection");
        let follows_thread = model_selection.is_none()
            && message.get("notification").is_none()
            && message.get("delegatedCompletion").is_none();
        let model_selection = model_selection.unwrap_or(&thread["modelSelection"]);
        let instance_id = text(model_selection, "instanceId").unwrap();
        let driver = &provider(instance_id).unwrap()["driver"];
        let run_id = derive::run(thread_id, ordinal);
        let node_id = derive::root_node(&run_id);
        let attempt_id = derive::run_attempt(&run_id, 1);
        let now = self.iso();
        let mut events = Vec::new();
        let known = list(&projection, "providerThreads")
            .iter()
            .rfind(|row| row["providerInstanceId"] == instance_id && row["ownerNodeId"].is_null());
        let provider_thread = known.cloned().unwrap_or_else(|| {
            let native_id = format!("pending:{run_id}");
            let row = json!({
                "id": derive::provider_thread(driver.as_str().unwrap(), None, &native_id),
                "driver": driver,
                "providerInstanceId": instance_id,
                "providerSessionId": null,
                "appThreadId": thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": null,
                "nativeConversationHeadRef": null,
                "status": "not_loaded",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": now,
                "updatedAt": now,
            });
            events.push(("provider-thread.updated", row.clone()));
            row
        });
        let provider_thread_id = &provider_thread["id"];
        let queued = json!({
            "id": run_id,
            "threadId": thread_id,
            "ordinal": ordinal,
            "providerInstanceId": instance_id,
            "modelSelection": model_selection,
            "providerThreadId": provider_thread_id,
            "userMessageId": format!("message:{id}"),
            "rootNodeId": node_id,
            "activeAttemptId": attempt_id,
            "status": "queued",
            "queuePosition": waiting + 1,
            "requestedAt": now,
            "startedAt": null,
            "completedAt": null,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        let attempt = json!({
            "id": attempt_id,
            "runId": run_id,
            "attemptOrdinal": 1,
            "rootNodeId": node_id,
            "providerInstanceId": instance_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": null,
            "reason": "initial",
            "status": "pending",
            "startedAt": null,
            "completedAt": null,
        });
        let scope_id = format!("checkpoint-scope:thread:{thread_id}:name:root");
        let node = json!({
            "id": node_id,
            "threadId": thread_id,
            "runId": run_id,
            "parentNodeId": null,
            "rootNodeId": node_id,
            "kind": "root_turn",
            "status": "pending",
            "countsForRun": true,
            "providerThreadId": provider_thread_id,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": scope_id,
            "startedAt": null,
            "completedAt": null,
        });
        let folder = match &thread["worktreePath"] {
            Value::Null => json!("/work/p"),
            path => path.clone(),
        };
        let scope = json!({
            "id": scope_id,
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": node_id,
            "parentScopeId": null,
            "providerThreadId": provider_thread_id,
            "kind": "root_run",
            "ordinalWithinParent": 0,
            "advancesAppRunCount": true,
            "cwd": folder,
            "createdAt": now,
        });
        let mut sent = json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": format!("message:{id}"),
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": node_id,
            "role": "user",
            "text": format!("Text of {id}"),
            "attachments": [],
            "streaming": false,
            "createdAt": now,
            "updatedAt": now,
        });
        if follows_thread {
            sent["followsThreadSelection"] = json!(true);
        }
        events.extend([
            ("run.created", spread(&queued, run.clone())),
            ("run-attempt.created", attempt),
            ("node.updated", node),
            ("checkpoint-scope.created", scope),
            ("message.updated", spread(&sent, message)),
        ]);
        let events = events.into_iter().map(|(event_type, payload)| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": node_id,
                "providerInstanceId": instance_id,
                "payload": payload,
            })
        });
        self.write(events.collect()).await;
        self.run_of(thread_id, id).await
    }

    /// The run of `message:<id>`, whose ordinal changes when it starts late.
    pub async fn run_of(&self, thread_id: &str, id: &str) -> Value {
        let projection = self.projection(thread_id).await;
        let mut runs = list(&projection, "runs").iter();
        let run = runs.find(|run| run["userMessageId"] == format!("message:{id}"));
        run.unwrap_or_else(|| panic!("no run has the message {id}"))
            .clone()
    }

    /// Ends the run of `message:<id>`, as run finalization does.
    pub async fn end(&self, thread_id: &str, id: &str, status: &str) {
        let run = self.run_of(thread_id, id).await;
        let ordinal = run["ordinal"].as_i64().unwrap();
        self.ended(thread_id, ordinal, status).await;
    }

    /// Stores a run with other `fields`.
    pub async fn set_run(&self, run: &Value, fields: Value) {
        self.write(vec![json!({
            "type": "run.updated",
            "threadId": run["threadId"],
            "runId": run["id"],
            "providerInstanceId": run["providerInstanceId"],
            "payload": spread(run, fields),
        })])
        .await;
    }

    /// Stores a thread with other `fields`, such as a model that the user picks.
    pub async fn set_thread(&self, thread_id: &str, fields: Value) {
        let thread = self.thread(thread_id).await;
        let payload = spread(&thread, fields);
        let event = json!({
            "type": "thread.metadata-updated",
            "threadId": thread_id,
            "payload": payload,
        });
        self.write(vec![event]).await;
    }

    /// The marker of a Stop that reached a run.
    pub async fn stop_requested(&self, thread_id: &str, run: &Value) {
        let now = self.iso();
        self.write(vec![json!({
            "type": "turn-item.updated",
            "threadId": thread_id,
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "payload": {
                "id": format!("stop:{}", text(run, "id").unwrap()),
                "type": "run_interrupt_request",
                "threadId": thread_id,
                "runId": run["id"],
                "nodeId": run["rootNodeId"],
                "providerThreadId": run["providerThreadId"],
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 90,
                "status": "completed",
                "title": "Interrupt requested",
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "message": "Stopped by user",
            },
        })])
        .await;
    }

    /// Stores finished delegated `tasks` of `run`, each with the state of its delivery and its wake
    /// policy. `told` are the tasks that `message:delivery` tells the run about.
    pub async fn delegated(&self, run: &Value, told: &[&str], tasks: &[(&str, &str, &str)]) {
        let delivery = (!told.is_empty())
            .then(|| json!({"generation": 1, "messageId": "message:delivery", "taskIds": told}));
        let cohort = json!({"disposition": "open", "nextGeneration": 2, "delivery": delivery});
        self.set_run(run, json!({"delegatedCompletion": cohort}))
            .await;
        let instance_id = &run["providerInstanceId"];
        let driver = &provider(instance_id.as_str().unwrap()).unwrap()["driver"];
        let now = self.iso();
        let events = tasks.iter().map(|(id, state, completion_wake)| {
            json!({
                "type": "subagent.updated",
                "threadId": run["threadId"],
                "runId": run["id"],
                "nodeId": id,
                "driver": driver,
                "providerInstanceId": instance_id,
                "payload": {
                    "id": id,
                    "threadId": run["threadId"],
                    "runId": run["id"],
                    "parentNodeId": run["rootNodeId"],
                    "origin": "app_owned",
                    "createdBy": "agent",
                    "driver": driver,
                    "providerInstanceId": instance_id,
                    "providerThreadId": null,
                    "childThreadId": null,
                    "nativeTaskRef": null,
                    "prompt": "Inspect the delivered ownership edge.",
                    "title": null,
                    "model": null,
                    "completionWake": completion_wake,
                    "completionDelivery": {"state": state, "observedByRunId": null},
                    "status": "completed",
                    "result": "child finished",
                    "startedAt": now,
                    "completedAt": now,
                    "updatedAt": now,
                },
            })
        });
        self.write(events.collect()).await;
    }

    /// Queues `message:delivery`, which tells `run` about its finished `tasks`.
    pub async fn delivery(&self, run: &Value, tasks: &[&str]) -> Value {
        let fields = json!({
            "createdBy": "agent",
            "creationSource": "server",
            "delegatedCompletion": {
                "parentRunId": run["id"],
                "generation": 1,
                "taskIds": tasks,
            },
        });
        let thread_id = text(run, "threadId").unwrap();
        self.queued(thread_id, "delivery", fields, json!({})).await
    }

    /// Stores an effect that no worker takes.
    pub async fn effect(&self, thread_id: &str, id: &str, request: Value) {
        let effect = PendingOrchestrationEffectV2 {
            id: id.to_owned(),
            command_id: format!("command:of:{id}"),
            thread_id: thread_id.to_owned(),
            request: serde_json::from_value(request).unwrap(),
            available_at: None,
        };
        let input = WriteWithEffectsInput {
            effects: vec![effect],
            ..WriteWithEffectsInput::default()
        };
        self.sink.write_with_effects(input).await.unwrap();
    }

    /// A checkpoint capture of `run` that has not ended. Answers its id.
    pub async fn capture_pending(&self, run: &Value) -> String {
        let id = format!("effect:checkpoint.capture:{}", text(run, "id").unwrap());
        let request = json!({"type": "checkpoint.capture", "runId": run["id"], "scopeId": "scope"});
        let thread_id = text(run, "threadId").unwrap();
        self.effect(thread_id, &id, request).await;
        id
    }

    pub async fn capture_settled(&self, effect_id: &str) {
        self.sql(&format!(
            "UPDATE orchestration_v2_effect_outbox SET status = 'succeeded'
             WHERE effect_id = '{effect_id}'"
        ))
        .await;
    }

    /// `resumeQueuedRuns`, as after a restart.
    pub async fn resume(&self) -> i64 {
        self.advance(1000);
        let resumed = self.ends(self.orchestrator.resume_queued_runs()).await;
        self.settled().await;
        resumed.unwrap()
    }

    /// `startNextQueuedRun` under the thread's lock.
    pub async fn start_next(&self, thread_id: &str, options: StartNextQueuedRun) {
        self.advance(1000);
        let orchestrator = &self.orchestrator.orchestrator;
        let start = orchestrator.start_next_queued_run(thread_id, options);
        let start = self.thread_dispatch.with_lock(thread_id.to_owned(), start);
        self.ends(start).await.unwrap();
        self.settled().await;
    }

    /// Every run in the order of its ordinal, as `<message> <status>`, with ` held` for one that
    /// is held.
    pub async fn queue_of(&self, thread_id: &str) -> Vec<String> {
        let projection = self.projection(thread_id).await;
        let mut runs: Vec<&Value> = list(&projection, "runs").iter().collect();
        runs.sort_by_key(|run| run["ordinal"].as_i64());
        let shown = runs.into_iter().map(|run| {
            let message = text(run, "userMessageId").unwrap();
            let held = if run["queueHeld"] == true {
                " held"
            } else {
                ""
            };
            format!(
                "{} {}{held}",
                message.trim_start_matches("message:"),
                text(run, "status").unwrap()
            )
        });
        shown.collect()
    }

    /// The requests to start a turn, as the ids of their runs, in the order they were made.
    pub async fn starts(&self) -> Vec<String> {
        self.rows(
            "SELECT json_extract(payload_json, '$.runId') FROM orchestration_v2_effect_outbox
             WHERE effect_type = 'provider-turn.start' ORDER BY created_at, rowid",
        )
        .await
    }

    /// The failure that ended a run.
    pub async fn failure_of(&self, thread_id: &str, run: &Value) -> Value {
        let projection = self.projection(thread_id).await;
        let mut items = list(&projection, "turnItems").iter();
        let item = items.find(|item| item["type"] == "error" && item["runId"] == run["id"]);
        item.expect("the run has an error item")["failure"].clone()
    }

    /// A row of the thread's projection.
    pub async fn row(&self, thread_id: &str, records: &str, id: &Value) -> Value {
        let projection = self.projection(thread_id).await;
        find(list(&projection, records), id.as_str())
            .unwrap()
            .clone()
    }
}

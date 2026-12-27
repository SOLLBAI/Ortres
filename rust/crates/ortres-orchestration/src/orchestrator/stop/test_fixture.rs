#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! What the tests of a stop start from: the states that other commands and a provider leave.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::*;
use serde_json::{Value, json};

use crate::effect_outbox::OrchestrationEffectRequestV2;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::closure::optional;
use crate::orchestrator::helpers::{find, list, spread, text};
use crate::orchestrator::service;
use crate::orchestrator::services::{LiveSession, LiveSessions, OrchestratorServices};
use crate::orchestrator::world::services::{WorldSessions, provider};
use crate::orchestrator::world::{World, claude, codex, create, message};

/// An event that stores `record`.
pub(in crate::orchestrator) fn stored(event_type: &str, record: &Value) -> Value {
    let run_id = if event_type.starts_with("run.") {
        text(record, "id")
    } else {
        text(record, "runId")
    };
    let thread_id = record.get("threadId").unwrap_or(&record["id"]);
    let event = json!({"type": event_type, "threadId": thread_id, "payload": record});
    spread(&event, optional("runId", run_id))
}

/// The record with this id.
pub(in crate::orchestrator) fn record<'a>(
    projection: &'a Value,
    records: &str,
    id: &str,
) -> &'a Value {
    let found = find(list(projection, records), Some(id));
    found.unwrap_or_else(|| panic!("no {records} {id}"))
}

/// The status of the record with this id.
pub(in crate::orchestrator) fn status<'a>(
    projection: &'a Value,
    records: &str,
    id: &str,
) -> &'a str {
    text(record(projection, records, id), "status").unwrap()
}

/// The turn items of a type.
pub(in crate::orchestrator) fn items<'a>(projection: &'a Value, item_type: &str) -> Vec<&'a Value> {
    let items = list(projection, "turnItems").iter();
    items.filter(|item| item["type"] == item_type).collect()
}

/// The status of every run, with `:held` for a held one.
pub(in crate::orchestrator) async fn runs(world: &World, thread_id: &str) -> Vec<String> {
    let projection = world.projection(thread_id).await;
    let runs = list(&projection, "runs").iter().map(|run| {
        let held = if run["queueHeld"] == true {
            ":held"
        } else {
            ""
        };
        format!("{}{held}", text(run, "status").unwrap())
    });
    runs.collect()
}

/// The numbers of the pull requests that a thread watches.
pub(in crate::orchestrator) async fn watched(world: &World, thread_id: &str) -> Vec<i64> {
    let thread = world.thread(thread_id).await;
    let links = list(&thread, "pullRequests").iter();
    let watched = links.filter(|link| link.get("watch").is_some());
    watched
        .map(|link| link["number"].as_i64().unwrap())
        .collect()
}

/// What a command asked of the outbox.
pub(in crate::orchestrator) async fn requests(world: &World, command_id: &str) -> Vec<Value> {
    let effects = world.effects(command_id).await.into_iter();
    effects
        .map(|effect| serde_json::to_value::<OrchestrationEffectRequestV2>(effect.request).unwrap())
        .collect()
}

/// The session that the threads of codex share.
pub(in crate::orchestrator) const CODEX_SESSION: &str =
    "provider-session:provider-instance:codex:shared";

/// A `provider-turn.interrupt` of a turn on [`CODEX_SESSION`].
pub(in crate::orchestrator) fn interrupt(provider_thread_id: &Value, turn_id: &str) -> Value {
    interrupt_on(CODEX_SESSION, provider_thread_id, turn_id)
}

/// A `provider-turn.interrupt` of a turn on a session.
pub(in crate::orchestrator) fn interrupt_on(
    session_id: &str,
    provider_thread_id: &Value,
    turn_id: &str,
) -> Value {
    json!({
        "type": "provider-turn.interrupt",
        "providerSessionId": session_id,
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn_id,
    })
}

/// A thread whose first run waits for its provider. Answers the run.
pub(in crate::orchestrator) async fn started(world: &World, thread_id: &str) -> Value {
    let create = create(thread_id, json!({}));
    world.dispatch(&create).await.unwrap();
    let message = message(thread_id, &format!("{thread_id}-1"), json!({}));
    world.dispatch(&message).await.unwrap();
    world.run(thread_id, 1).await
}

/// [`started`], with its provider at work on a session that is alive.
pub(in crate::orchestrator) async fn working(world: &World, thread_id: &str) -> Value {
    started(world, thread_id).await;
    world.attached(thread_id, 1, json!({})).await;
    world.running(thread_id, 1).await
}

/// [`working`], with its first run complete.
pub(in crate::orchestrator) async fn finished(world: &World, thread_id: &str) -> Value {
    working(world, thread_id).await;
    world.ended(thread_id, 1, "completed").await
}

/// [`finished`] by claude, whose own tasks can be stopped. Answers its session's id too.
pub(in crate::orchestrator) async fn finished_by_claude(world: &World) -> (Value, String) {
    let create = create("a", json!({"modelSelection": claude()}));
    world.dispatch(&create).await.unwrap();
    world
        .dispatch(&message("a", "a-1", json!({})))
        .await
        .unwrap();
    let session_id = world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    (world.ended("a", 1, "completed").await, session_id)
}

/// The thread watches this pull request, as `thread.pull-request.watch` stores it.
pub(in crate::orchestrator) async fn watch(world: &World, thread_id: &str, number: i64) {
    let now = world.iso();
    let link = json!({
        "host": "github.com",
        "repository": "owner/repository",
        "number": number,
        "url": format!("https://github.com/owner/repository/pull/{number}"),
        "source": "agent",
        "linkedAt": now,
        "snapshot": null,
        "stack": null,
        "watch": {
            "startedAt": now,
            "headSha": null,
            "failedChecks": [],
            "passed": false,
            "passedChecks": [],
            "remarksThrough": now,
            "remarkIds": [],
            "conflicting": false,
            "wakes": 0,
            "awaitingBaseline": "all",
        },
    });
    let thread = spread(
        &world.thread(thread_id).await,
        json!({"pullRequests": [link]}),
    );
    let event = stored("thread.pull-request-synced", &thread);
    world.write(vec![event]).await;
}

/// The records of run `ordinal` of a thread, with their ids made of its name. A `turn` is one that
/// its provider accepted.
pub(in crate::orchestrator) async fn run(
    world: &World,
    thread_id: &str,
    ordinal: i64,
    provider_thread_id: &str,
    status: &str,
    turn: Option<&str>,
) -> Value {
    let now = world.iso();
    let name = format!("{thread_id}:{ordinal}");
    let node_id = format!("node:{name}");
    let ended = matches!(status, "completed" | "failed" | "interrupted" | "cancelled");
    let completed_at = ended.then_some(&now);
    let started_at = turn.map(|_| &now);
    let run = json!({
        "id": format!("run:{name}"),
        "threadId": thread_id,
        "ordinal": ordinal,
        "providerInstanceId": "codex",
        "modelSelection": codex(),
        "providerThreadId": provider_thread_id,
        "userMessageId": format!("message:{name}"),
        "rootNodeId": node_id,
        "activeAttemptId": format!("attempt:{name}"),
        "status": status,
        "queuePosition": null,
        "requestedAt": now,
        "startedAt": started_at,
        "completedAt": completed_at,
        "checkpointId": null,
        "contextHandoffId": null,
    });
    let part_status = match status {
        "queued" | "starting" => "pending",
        status => status,
    };
    let node = json!({
        "id": node_id,
        "threadId": thread_id,
        "runId": run["id"],
        "parentNodeId": null,
        "rootNodeId": node_id,
        "kind": "root_turn",
        "status": part_status,
        "countsForRun": true,
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "startedAt": started_at,
        "completedAt": completed_at,
    });
    let attempt = json!({
        "id": run["activeAttemptId"],
        "runId": run["id"],
        "attemptOrdinal": 1,
        "rootNodeId": node_id,
        "providerInstanceId": "codex",
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn,
        "reason": "initial",
        "status": part_status,
        "startedAt": started_at,
        "completedAt": completed_at,
    });
    let of_thread = |event_type, record: &Value| {
        let event = stored(event_type, record);
        spread(&event, json!({"threadId": thread_id}))
    };
    let mut events = vec![
        stored("run.created", &run),
        stored("node.updated", &node),
        of_thread("run-attempt.created", &attempt),
    ];
    if let Some(turn) = turn {
        let turn = json!({
            "id": turn,
            "providerThreadId": provider_thread_id,
            "nodeId": node_id,
            "runAttemptId": attempt["id"],
            "nativeTurnRef": null,
            "ordinal": ordinal,
            "status": part_status,
            "startedAt": now,
            "completedAt": completed_at,
        });
        events.push(of_thread("provider-turn.updated", &turn));
    }
    world.write(events).await;
    run
}

/// A message that waits behind the other runs of its thread. `sent` replaces fields of the message.
/// Answers its run.
pub(in crate::orchestrator) async fn queued(world: &World, thread_id: &str, sent: Value) -> Value {
    let projection = world.projection(thread_id).await;
    let others = list(&projection, "runs");
    let last = others.last().unwrap();
    let ordinal = last["ordinal"].as_i64().unwrap() + 1;
    let provider_thread_id = text(last, "providerThreadId").unwrap();
    let run = run(
        world,
        thread_id,
        ordinal,
        provider_thread_id,
        "queued",
        None,
    )
    .await;
    let waiting = others.iter().filter(|other| other["status"] == "queued");
    let run = spread(&run, json!({"queuePosition": waiting.count() + 1}));
    let message = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": run["userMessageId"],
        "threadId": thread_id,
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "role": "user",
        "text": "Queued",
        "attachments": [],
        "streaming": false,
        "createdAt": run["requestedAt"],
        "updatedAt": run["requestedAt"],
    });
    let events = vec![
        stored("run.updated", &run),
        stored("message.updated", &spread(&message, sent)),
    ];
    world.write(events).await;
    run
}

/// A task that run 1 of a thread delegated, as `delegated_task.request` stores it, on a child that
/// works on it.
pub(in crate::orchestrator) async fn delegated(world: &World, thread_id: &str, id: &str) -> String {
    let child_thread_id = format!("child:{id}");
    started(world, &child_thread_id).await;
    let task_id = format!("task:{id}");
    let child = spread(
        &world.thread(&child_thread_id).await,
        json!({
            "lineage": {
                "parentThreadId": thread_id,
                "relationshipToParent": "subagent",
                "rootThreadId": thread_id,
            },
            "forkedFrom": {"type": "node", "nodeId": task_id},
        }),
    );
    let event = stored("thread.metadata-updated", &child);
    world.write(vec![event]).await;
    let run = world.run(thread_id, 1).await;
    task(world, &run, &task_id, &child_thread_id).await;
    child_thread_id
}

/// The records of a running task that a run delegated to a child.
pub(in crate::orchestrator) async fn task(
    world: &World,
    run: &Value,
    task_id: &str,
    child_thread_id: &str,
) {
    let fields = json!({
        "origin": "app_owned",
        "nativeTaskRef": null,
        "completionWake": "always",
    });
    native(world, run, task_id, Some(child_thread_id), fields).await;
}

/// A task of a run that its provider runs. `fields` replace those of its record.
pub(in crate::orchestrator) async fn native(
    world: &World,
    run: &Value,
    id: &str,
    child_thread_id: Option<&str>,
    fields: Value,
) {
    let thread_id = text(run, "threadId").unwrap();
    let driver = &provider(text(run, "providerInstanceId").unwrap()).unwrap()["driver"];
    let now = world.iso();
    let of_run = json!({
        "threadId": thread_id,
        "runId": run["id"],
        "status": "running",
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
    });
    let task = json!({
        "id": id,
        "parentNodeId": run["rootNodeId"],
        "origin": "provider_native",
        "createdBy": "agent",
        "driver": driver,
        "providerInstanceId": run["providerInstanceId"],
        "providerThreadId": null,
        "childThreadId": child_thread_id,
        "nativeTaskRef": {"driver": driver, "nativeId": format!("native:{id}"), "strength": "strong"},
        "prompt": format!("Prompt of {id}"),
        "title": null,
        "model": "gpt-5.4",
        "result": null,
    });
    let task = spread(&spread(&of_run, task), fields);
    let node = json!({
        "id": id,
        "parentNodeId": run["rootNodeId"],
        "rootNodeId": run["rootNodeId"],
        "kind": "subagent",
        "countsForRun": false,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "status": task["status"],
    });
    let ordinal = list(&world.projection(thread_id).await, "subagents").len() as i64;
    let item = json!({
        "id": format!("item:{id}"),
        "type": "subagent",
        "nodeId": id,
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": format!("turn:{thread_id}:{}", run["ordinal"]),
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": run["ordinal"].as_i64().unwrap() * 1_000_000 + 100 + ordinal,
        "title": null,
        "subagentId": id,
        "origin": task["origin"],
        "driver": driver,
        "providerInstanceId": task["providerInstanceId"],
        "childThreadId": child_thread_id,
        "prompt": task["prompt"],
        "result": null,
        "status": task["status"],
    });
    let mut node = spread(&of_run, node);
    node.as_object_mut().unwrap().remove("updatedAt");
    let events = vec![
        stored("subagent.updated", &task),
        stored("node.updated", &node),
        stored("turn-item.updated", &spread(&of_run, item)),
    ];
    world.write(events).await;
}

/// A command that run `ordinal` left running in the background.
pub(in crate::orchestrator) async fn command_item(
    world: &World,
    run: &Value,
    turn: &str,
) -> String {
    let id = format!("command:{turn}");
    let now = world.iso();
    let item = json!({
        "id": id,
        "type": "command_execution",
        "threadId": run["threadId"],
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": turn,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": run["ordinal"].as_i64().unwrap() * 1_000_000 + 10,
        "status": "running",
        "title": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
        "input": "vp run dev",
    });
    world.write(vec![stored("turn-item.updated", &item)]).await;
    id
}

/// The thread of a native subagent, whose root turn has no run. Answers the id of its root node.
pub(in crate::orchestrator) async fn native_thread(world: &World, thread_id: &str) -> String {
    let create = create(
        thread_id,
        json!({"createdBy": "agent", "creationSource": "provider"}),
    );
    world.dispatch(&create).await.unwrap();
    let root = format!("root:{thread_id}");
    let now = world.iso();
    let node = json!({
        "id": root,
        "threadId": thread_id,
        "runId": null,
        "parentNodeId": null,
        "rootNodeId": root,
        "kind": "root_turn",
        "status": "running",
        "countsForRun": false,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "startedAt": now,
        "completedAt": null,
    });
    let turn = json!({
        "id": format!("turn:{thread_id}"),
        "providerThreadId": format!("provider-thread:{thread_id}"),
        "nodeId": root,
        "runAttemptId": null,
        "nativeTurnRef": null,
        "ordinal": 1,
        "status": "running",
        "startedAt": now,
        "completedAt": null,
    });
    let turn = json!({"type": "provider-turn.updated", "threadId": thread_id, "payload": turn});
    world.write(vec![stored("node.updated", &node), turn]).await;
    root
}

/// A native subagent that another one started, stored on the thread of that one, without a run.
pub(in crate::orchestrator) async fn nested(
    world: &World,
    thread_id: &str,
    id: &str,
    child_thread_id: &str,
    with_item: bool,
) {
    let now = world.iso();
    let shared = json!({
        "threadId": thread_id,
        "runId": null,
        "origin": "provider_native",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerThreadId": null,
        "childThreadId": child_thread_id,
        "prompt": "Check the tests",
        "title": null,
        "status": "running",
        "result": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
    });
    let task = spread(
        &shared,
        json!({
            "id": id,
            "parentNodeId": format!("root:{thread_id}"),
            "createdBy": "agent",
            "nativeTaskRef": null,
            "model": null,
        }),
    );
    let mut events = vec![stored("subagent.updated", &task)];
    if with_item {
        let item = json!({
            "id": format!("item:{id}"),
            "nodeId": id,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "type": "subagent",
            "subagentId": id,
        });
        events.push(stored("turn-item.updated", &spread(&shared, item)));
    }
    world.write(events).await;
}

/// The provider thread of a run, with these fields changed.
pub(in crate::orchestrator) async fn provider_thread(world: &World, run: &Value, fields: Value) {
    let thread_id = text(run, "threadId").unwrap();
    let projection = world.projection(thread_id).await;
    let id = text(run, "providerThreadId").unwrap();
    let changed = spread(record(&projection, "providerThreads", id), fields);
    let event =
        json!({"type": "provider-thread.updated", "threadId": thread_id, "payload": changed});
    world.write(vec![event]).await;
}

/// An approval that a run waits for. Answers the id of its request; its node and item are named
/// `node:<id>` and `item:<id>`.
pub(in crate::orchestrator) async fn asked(world: &World, run: &Value) -> String {
    let id = format!("request:{}", text(run, "id").unwrap());
    let now = world.iso();
    let turn_id = format!("turn:{}:{}", text(run, "threadId").unwrap(), run["ordinal"]);
    let node = json!({
        "id": format!("node:{id}"),
        "threadId": run["threadId"],
        "runId": run["id"],
        "parentNodeId": run["rootNodeId"],
        "rootNodeId": run["rootNodeId"],
        "kind": "approval_request",
        "status": "waiting",
        "countsForRun": false,
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": turn_id,
        "nativeItemRef": null,
        "runtimeRequestId": id,
        "checkpointScopeId": null,
        "startedAt": now,
        "completedAt": null,
    });
    let request = json!({
        "id": id,
        "nodeId": node["id"],
        "providerTurnId": turn_id,
        "nativeRequestRef": null,
        "kind": "command",
        "status": "pending",
        "responseCapability": {"type": "live", "providerSessionId": "session"},
        "createdAt": now,
        "resolvedAt": null,
    });
    let item = json!({
        "id": format!("item:{id}"),
        "type": "approval_request",
        "threadId": run["threadId"],
        "runId": run["id"],
        "nodeId": node["id"],
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": turn_id,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": run["ordinal"].as_i64().unwrap() * 1_000_000 + 20,
        "status": "waiting",
        "title": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
        "requestId": id,
        "requestKind": "command",
        "prompt": "rm -rf build",
    });
    let request = json!({
        "type": "runtime-request.updated",
        "threadId": run["threadId"],
        "runId": run["id"],
        "nodeId": node["id"],
        "payload": request,
    });
    let events = vec![
        stored("node.updated", &node),
        request,
        stored("turn-item.updated", &item),
    ];
    world.write(events).await;
    id
}

/// The restart of the server owes this run a continuation.
pub(in crate::orchestrator) async fn owes_continuation(world: &World, run: &Value) {
    let (run_id, now) = (text(run, "id").unwrap(), world.iso());
    let thread_id = text(run, "threadId").unwrap();
    let request = json!({"type": "provider-runtime.continue", "sourceRunId": run_id});
    world
        .sql(&format!(
            "INSERT INTO orchestration_v2_effect_outbox (
               effect_id, command_id, thread_id, effect_type, payload_json, status,
               attempt_count, available_at, created_at, updated_at
             ) VALUES (
               'effect:restart-continuation:{run_id}', 'command:restart', '{thread_id}',
               'provider-runtime.continue', '{request}', 'pending', 0, '{now}', '{now}', '{now}'
             )"
        ))
        .await;
}

/// How a session fails, which no state of [`WorldSessions`] says.
#[derive(Clone, Copy)]
pub(in crate::orchestrator) enum Fault {
    /// `providerSessions.get` fails.
    Lookup,
    /// Every probe of its background work fails.
    Probe,
}

struct FaultySessions {
    sessions: Arc<WorldSessions>,
    session_id: String,
    fault: Fault,
}

impl LiveSessions for FaultySessions {
    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, Result<Option<LiveSession>, WriteCause>> {
        let session = self.sessions.get(provider_session_id);
        if provider_session_id != self.session_id {
            return session;
        }
        match self.fault {
            Fault::Lookup => Box::pin(async { Err("the lookup failed".into()) }),
            Fault::Probe => Box::pin(async move {
                let session = session.await?;
                Ok(session.map(|session| Arc::new(FailedProbe(session)) as LiveSession))
            }),
        }
    }
}

/// From now on, a session fails as `fault` says.
pub(in crate::orchestrator) async fn break_session(
    world: &mut World,
    session_id: &str,
    fault: Fault,
) {
    let sessions = FaultySessions {
        sessions: Arc::clone(&world.sessions),
        session_id: session_id.to_owned(),
        fault,
    };
    let services = OrchestratorServices {
        provider_sessions: Arc::new(sessions),
        ..world.orchestrator.orchestrator.services.clone()
    };
    world.orchestrator = Arc::new(service::layer(services).await.unwrap());
}

struct FailedProbe(LiveSession);

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

impl ProviderAdapterV2SessionRuntime for FailedProbe {
    fn instance_id(&self) -> &str {
        self.0.instance_id()
    }

    fn driver(&self) -> &str {
        self.0.driver()
    }

    fn provider_session_id(&self) -> &str {
        self.0.provider_session_id()
    }

    fn provider_session(&self) -> &OrchestrationV2ProviderSession {
        self.0.provider_session()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.0.events()
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        Some(Box::pin(async { panic!("the probe failed") }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        _provider_thread: OrchestrationV2ProviderThread,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        Some(Box::pin(async { panic!("the probe failed") }))
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        self.0.ensure_thread(input)
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        self.0.resume_thread(input)
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Answer<()> {
        self.0.start_turn(input)
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        self.0.steer_turn(input)
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        self.0.interrupt_turn(input)
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        self.0.respond_to_runtime_request(input)
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.0.read_thread_snapshot(input)
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.0.rollback_thread(input)
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        self.0.fork_thread(input)
    }
}

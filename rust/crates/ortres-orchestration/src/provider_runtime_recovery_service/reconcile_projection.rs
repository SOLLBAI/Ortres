//! `reconcileProjection` of `ProviderRuntimeRecoveryService.ts`: one thread's lost work, as the
//! events that settle it and the effects that take it up again.

use std::collections::HashSet;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_subagent_projection::result_of_run::{
    end_orphaned_native_subagent, end_runless_root_turns,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use super::inputs::RecoveryProjections;
use super::{
    Pass, ProviderRuntimeRecoveryError, ProviderRuntimeRecoveryService, RecoveryOperation,
    RecoveryTrigger, failed, outbox_cause,
};
use crate::effect_outbox::{
    OrchestrationEffectRequestV2, OrchestrationEffectStatusV2, OrchestrationEffectV2,
    PROCESS_BOUND_EFFECT_TYPES, PendingOrchestrationEffectV2,
};
use crate::event_sink::write_effect::{CancelUnsettledEffects, CommitCommandInput};
use crate::notification_mailbox::is_buffered_provider_notification;
use crate::orchestrator::closure::{required, strings};
use crate::orchestrator::helpers::{
    find, is_provider_native_subagent_thread, list, notification_mailbox_message, queued_run,
    restart_background_note_run, spread, text,
};
use crate::orchestrator::policy_views::projection_value;
use crate::queued_run_order::{
    QueuedRunMessage, QueuedRunProjection, queued_runs_in_delivery_order,
};
use crate::restart_background_note::{
    RunProviderThreadRef, Work, awaiting_provider_thread_id, cancelled_turn_item_work,
    latest_started_run, merge_restart_cancelled_background_work, never_started,
};
use crate::restart_continuation::{
    note_turn_item, restart_continuation_blocked, restart_continuation_run, restart_stop_requested,
    roster_work, run_provider_threads, run_start_state, skipped_continuation_run,
};
use crate::run_execution_service::RunExecutionCause;

const MAX_RESENDS: usize = 3;

/// The result of `reconcileProjection`.
#[derive(Default)]
pub(super) struct Reconciled {
    pub(super) terminalized_runs: usize,
    pub(super) closed_requests: usize,
    pub(super) retired_effects: u64,
    pub(super) cancelled_effect_ids: Vec<String>,
    pub(super) resends: Vec<PendingOrchestrationEffectV2>,
    /// The `provider-session.updated` events, which the thread's commit holds too unless the pass
    /// stops its sessions last.
    pub(super) session_stops: Vec<Value>,
}

fn is_active(record: &Value) -> bool {
    text(record, "status").is_some_and(is_orchestration_v2_work_active)
}

fn is_open(record: &Value) -> bool {
    matches!(text(record, "status"), Some("pending" | "running"))
}

/// `isBackgroundCapableTurnItemType(item.type)`.
fn is_background_capable(item: &Value) -> bool {
    matches!(
        text(item, "type"),
        Some("command_execution" | "dynamic_tool" | "subagent")
    )
}

/// `isAppOwnedDelegation`: a delegate_task child. Its own thread is reconciled and continued on its
/// own (here, or in the linked environment it runs in) and reports back through the app, so it is
/// not provider background work.
fn is_app_owned_delegation(task: &Value) -> bool {
    text(task, "origin") == Some("app_owned")
        && (!task["childThreadId"].is_null() || task.get("remoteChild").is_some())
}

/// `isAppOwnedDelegationItem`.
fn is_app_owned_delegation_item(item: &Value) -> bool {
    text(item, "type") == Some("subagent") && is_app_owned_delegation(item)
}

fn capability(request: &Value) -> Option<&str> {
    text(&request["responseCapability"], "type")
}

/// The scope of an event; what is `None` stays out of it.
#[derive(Default, Clone, Copy)]
struct Scope<'a> {
    run_id: Option<&'a str>,
    node_id: Option<&'a str>,
    driver: Option<&'a str>,
    provider_instance_id: Option<&'a str>,
}

impl<'a> Scope<'a> {
    fn of_run(run: &'a Value) -> Self {
        Self {
            run_id: text(run, "id"),
            provider_instance_id: text(run, "providerInstanceId"),
            ..Self::default()
        }
    }

    fn node(self, node_id: Option<&'a str>) -> Self {
        Self { node_id, ..self }
    }
}

/// The events of one thread, in the order the TypeScript pushes them.
struct Settlement<'a> {
    projection: &'a ThreadRecords,
    trigger: RecoveryTrigger,
    command_id: &'a str,
    now: &'a str,
    events: Vec<Value>,
    run_threads: Vec<RunProviderThreadRef>,
    /// Lost background work by the provider thread that awaits it.
    cancelled_work: Vec<(String, Vec<Work>)>,
    cancelled_native_ids: HashSet<String>,
}

impl<'a> Settlement<'a> {
    fn new(
        projection: &'a ThreadRecords,
        trigger: RecoveryTrigger,
        command_id: &'a str,
        now: &'a str,
    ) -> Self {
        Self {
            projection,
            trigger,
            command_id,
            now,
            events: Vec::new(),
            run_threads: run_provider_threads(&projection.runs),
            cancelled_work: Vec::new(),
            cancelled_native_ids: HashSet::new(),
        }
    }

    fn thread_id(&self) -> &'a str {
        required(&self.projection.thread, "id")
    }

    fn allocate_event_id(&self) -> String {
        allocate::event(allocate::EventInput {
            thread_id: Some(self.thread_id()),
            command_id: Some(self.command_id),
            provider_session_id: None,
        })
    }

    fn event(&self, kind: &str, scope: Scope<'_>, payload: Value) -> Value {
        let mut event = Map::new();
        let mut set = |key: &str, value: Option<&str>| {
            if let Some(value) = value {
                event.insert(key.to_owned(), Value::from(value));
            }
        };
        set("id", Some(&self.allocate_event_id()));
        set("type", Some(kind));
        set("threadId", Some(self.thread_id()));
        set("runId", scope.run_id);
        set("nodeId", scope.node_id);
        set("driver", scope.driver);
        set("providerInstanceId", scope.provider_instance_id);
        set("occurredAt", Some(self.now));
        event.insert("payload".to_owned(), payload);
        Value::Object(event)
    }

    fn push(&mut self, kind: &str, scope: Scope<'_>, payload: Value) {
        let event = self.event(kind, scope, payload);
        self.events.push(event);
    }

    /// `{ ...record, status: "cancelled", completedAt: now }`.
    fn cancelled(&self, record: &Value) -> Value {
        spread(
            record,
            json!({ "status": "cancelled", "completedAt": self.now }),
        )
    }

    /// `cancelledItem`.
    fn cancelled_item(&self, item: &Value) -> Value {
        let mut changes = Map::new();
        if text(item, "type") == Some("secret_request")
            && text(item, "secretStatus") == Some("pending")
        {
            changes.insert("secretStatus".to_owned(), json!("cancelled"));
        } else if item.get("streaming").is_some() {
            changes.insert("streaming".to_owned(), json!(false));
        }
        changes.insert("status".to_owned(), json!("cancelled"));
        changes.insert("completedAt".to_owned(), json!(self.now));
        changes.insert("updatedAt".to_owned(), json!(self.now));
        spread(item, Value::Object(changes))
    }

    fn record_cancelled_work(&mut self, provider_thread_id: &str, work: Work) {
        let known = self
            .cancelled_work
            .iter_mut()
            .find(|(id, _)| id == provider_thread_id);
        match known {
            Some((_, recorded)) => recorded.push(work),
            None => self
                .cancelled_work
                .push((provider_thread_id.to_owned(), vec![work])),
        }
    }

    /// `recordCancelledBackgroundItem`.
    fn record_cancelled_item(&mut self, item: &Value) {
        if !is_background_capable(item) {
            return;
        }
        let Some(note_item) = note_turn_item(item) else {
            return;
        };
        let awaiting_id =
            awaiting_provider_thread_id(&note_item, &self.run_threads).map(str::to_owned);
        let own_thread_id = text(item, "providerThreadId");
        let own_native_id = if own_thread_id == awaiting_id.as_deref() {
            None
        } else {
            find(&self.projection.provider_threads, own_thread_id)
                .and_then(|thread| text(&thread["nativeThreadRef"], "nativeId"))
        };
        let Some(work) = cancelled_turn_item_work(&note_item, own_native_id) else {
            return;
        };
        if let Some(awaiting_id) = awaiting_id {
            self.record_cancelled_work(&awaiting_id, work);
        }
        if let Some(native_id) = text(&item["nativeItemRef"], "nativeId") {
            self.cancelled_native_ids.insert(native_id.to_owned());
        }
    }

    /// Takes the attempt and node of a run that will be sent again back to their start.
    fn rewind_attempt(&mut self, run: &Value) {
        let projection = self.projection;
        let pending = json!({ "status": "pending", "startedAt": null });
        let running =
            |record: &Value, id: &str| record["id"] == run[id] && record["status"] == "running";
        for attempt in &projection.attempts {
            if running(attempt, "activeAttemptId") {
                let scope = Scope::of_run(run).node(text(attempt, "rootNodeId"));
                self.push(
                    "run-attempt.updated",
                    scope,
                    spread(attempt, pending.clone()),
                );
            }
        }
        for node in &projection.nodes {
            if running(node, "rootNodeId") {
                let scope = Scope::of_run(run).node(text(node, "id"));
                self.push("node.updated", scope, spread(node, pending.clone()));
            }
        }
    }

    /// A saved user message the provider never accepted stays available through the held queue.
    fn requeue_message(&mut self, item: &Value) {
        let scope = Scope {
            run_id: text(item, "runId"),
            ..Scope::default()
        };
        let queued = json!({
            "inputIntent": "queued_turn",
            "status": "pending",
            "startedAt": null,
            "completedAt": null,
            "updatedAt": self.now,
        });
        self.push("turn-item.updated", scope, spread(item, queued));
    }

    /// The worker sends the auto-resume again, so the unsent copy leaves the transcript the way
    /// cancelled queued input does.
    fn hide_unsent_resume(&mut self, item: &Value) {
        let scope = Scope {
            run_id: text(item, "runId"),
            ..Scope::default()
        };
        let mut hidden = json!({ "inputIntent": "queued_turn", "updatedAt": self.now });
        if is_active(item) {
            hidden["status"] = json!("cancelled");
            hidden["completedAt"] = json!(self.now);
        }
        self.push("turn-item.updated", scope, spread(item, hidden));
    }

    fn close_request(&mut self, request: &Value) {
        let (status, ended) = match self.trigger {
            RecoveryTrigger::Startup => ("expired", "restarted"),
            RecoveryTrigger::Shutdown => ("cancelled", "shut down"),
        };
        let closed = json!({
            "status": status,
            "responseCapability": {
                "type": "not_resumable",
                "reason": format!(
                    "The server {ended} before this runtime request was resolved."
                ),
            },
            "resolvedAt": self.now,
        });
        let scope = Scope::default().node(text(request, "nodeId"));
        self.push("runtime-request.updated", scope, spread(request, closed));
    }

    /// Ends a run and everything of it that is still open.
    fn cancel_run(&mut self, run: &Value, kept: &KeptOpen<'_>, detail: &str) {
        let projection = self.projection;
        let run_id = &run["id"];
        let scope = Scope::of_run(run);
        let cancelled = spread(&self.cancelled(run), json!({ "queuePosition": null }));
        self.push("run.updated", scope, cancelled);
        for attempt in &projection.attempts {
            if attempt["runId"] == *run_id && is_open(attempt) {
                let scope = scope.node(text(attempt, "rootNodeId"));
                self.push("run-attempt.updated", scope, self.cancelled(attempt));
            }
        }
        for node in &projection.nodes {
            let node_id = text(node, "id");
            if node["runId"] == *run_id
                && is_active(node)
                && !node_id.is_some_and(|id| {
                    kept.request_node_ids.contains(id) || kept.task_node_ids.contains(id)
                })
            {
                self.push("node.updated", scope.node(node_id), self.cancelled(node));
            }
        }
        for turn in &projection.provider_turns {
            let of_run = text(turn, "runAttemptId").is_some_and(|attempt_id| {
                projection.attempts.iter().any(|attempt| {
                    text(attempt, "id") == Some(attempt_id) && attempt["runId"] == *run_id
                })
            });
            if of_run && is_open(turn) {
                let scope = scope.node(text(turn, "nodeId"));
                self.push("provider-turn.updated", scope, self.cancelled(turn));
            }
        }
        for message in &projection.messages {
            if message["runId"] == *run_id && message["streaming"] == true {
                let ended = json!({ "streaming": false, "updatedAt": self.now });
                let scope = scope.node(text(message, "nodeId"));
                self.push("message.updated", scope, spread(message, ended));
            }
        }
        for item in &projection.turn_items {
            if item["runId"] != *run_id || !is_active(item) || kept.stays_open(item) {
                continue;
            }
            // Cut native subagents do not resume; record them for the continuation to restart.
            let native_subagent = text(item, "type") == Some("subagent")
                && text(item, "origin") == Some("provider_native");
            if text(run, "status") == Some("waiting") || native_subagent {
                self.record_cancelled_item(item);
            }
            let scope = scope.node(text(item, "nodeId"));
            self.push("turn-item.updated", scope, self.cancelled_item(item));
        }
        // Queued runs and unsent resumes leave no visible turn behind, so there is nothing to
        // explain.
        if text(run, "status") == Some("queued") || kept.is_unsent_resume(run) {
            return;
        }
        let notice = json!({
            "id": derive::run_signal_turn_item(required(run, "id"), "server-recovery"),
            "threadId": self.thread_id(),
            "runId": run_id,
            "nodeId": run["rootNodeId"],
            "providerThreadId": run["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            // EventSink allocates the real position, after the run's existing items.
            "ordinal": 0,
            "status": "completed",
            "title": match self.trigger {
                RecoveryTrigger::Startup => "Server restarted",
                RecoveryTrigger::Shutdown => "Server shut down",
            },
            "startedAt": self.now,
            "completedAt": self.now,
            "updatedAt": self.now,
            "type": "system_notice",
            "message": detail,
        });
        let scope = scope.node(text(run, "rootNodeId"));
        self.push("turn-item.updated", scope, notice);
    }

    /// Blocking waits die with their turn; let child results wake the parent continuation as async
    /// tasks.
    fn wake_parents_of_blocking_tasks(&mut self, cut_run_ids: &HashSet<&str>) {
        for task in &self.projection.subagents {
            if text(task, "origin") != Some("app_owned")
                || !text(task, "runId").is_some_and(|id| cut_run_ids.contains(id))
                || text(task, "completionWake") != Some("settled_only")
                || !is_active(task)
            {
                continue;
            }
            let scope = Scope {
                run_id: text(task, "runId"),
                node_id: text(task, "id"),
                driver: text(task, "driver"),
                provider_instance_id: text(task, "providerInstanceId"),
            };
            let woken = json!({ "completionWake": "always", "updatedAt": self.now });
            self.push("subagent.updated", scope, spread(task, woken));
        }
    }

    /// `resolveStaleBackgroundItemProviderInstanceId`.
    fn provider_instance_of(&self, item: &'a Value) -> Option<&'a str> {
        let projection = self.projection;
        let instance = |record: &'a Value| text(record, "providerInstanceId");
        if let Some(run) = find(&projection.runs, text(item, "runId")) {
            return instance(run);
        }
        if text(item, "type") == Some("subagent") {
            return instance(item);
        }
        find(&projection.provider_threads, text(item, "providerThreadId"))
            .or(projection.provider_threads.first())
            .and_then(instance)
            .or_else(|| instance(&projection.thread))
    }

    /// Background work outside the cut runs, whose provider process is gone too.
    fn cancel_stale_items(&mut self, cut_run_ids: &HashSet<&str>) {
        let projection = self.projection;
        let mut cancelled_node_ids = HashSet::new();
        for item in &projection.turn_items {
            if text(item, "runId").is_some_and(|id| cut_run_ids.contains(id))
                || !is_background_capable(item)
                || !is_active(item)
                || is_app_owned_delegation_item(item)
            {
                continue;
            }
            let scope = Scope {
                run_id: text(item, "runId"),
                node_id: text(item, "nodeId"),
                driver: None,
                provider_instance_id: self.provider_instance_of(item),
            };
            self.record_cancelled_item(item);
            self.push("turn-item.updated", scope, self.cancelled_item(item));
            let node = find(&projection.nodes, text(item, "nodeId")).filter(|node| is_active(node));
            if let Some(node) = node
                && cancelled_node_ids.insert(required(node, "id"))
            {
                self.push("node.updated", scope, self.cancelled(node));
            }
        }
    }

    /// No provider process survives the server; open native subagents can never report completion.
    fn end_native_subagents(&mut self) {
        let projection = self.projection;
        let value = projection_value(projection);
        for subagent in &projection.subagents {
            let ended = end_orphaned_native_subagent(
                &value,
                required(subagent, "id"),
                "cancelled",
                None,
                None,
                self.now,
                &self.events,
                || Ok::<_, std::convert::Infallible>(self.allocate_event_id()),
            );
            let Ok(ended) = ended;
            self.events.extend(ended);
        }
        // Native subagent threads have no runs to settle their runless root turns.
        let ended = end_runless_root_turns(
            self.thread_id(),
            required(&projection.thread, "providerInstanceId"),
            &value,
            "cancelled",
            None,
            self.now,
            &self.events,
            || Ok::<_, std::convert::Infallible>(self.allocate_event_id()),
        );
        let Ok(ended) = ended;
        self.events.extend(ended);
    }

    fn idle_provider_threads(&mut self) {
        for provider_thread in &self.projection.provider_threads {
            let tasks = list(provider_thread, "pendingBackgroundTasks");
            let active = text(provider_thread, "status") == Some("active");
            if !active && tasks.is_empty() {
                continue;
            }
            if provider_thread["ownerNodeId"].is_null() {
                for task in tasks {
                    // A subagent already recorded covers the shells it started.
                    let recorded = |id: Option<&str>| {
                        id.is_some_and(|id| self.cancelled_native_ids.contains(id))
                    };
                    if recorded(text(task, "taskId")) || recorded(text(task, "parentTaskId")) {
                        continue;
                    }
                    self.cancelled_native_ids
                        .insert(required(task, "taskId").to_owned());
                    for work in roster_work(std::slice::from_ref(task)) {
                        self.record_cancelled_work(required(provider_thread, "id"), work);
                    }
                }
            }
            let mut idle = json!({ "pendingBackgroundTasks": [], "updatedAt": self.now });
            if active {
                idle["status"] = json!("idle");
            }
            let scope = Scope {
                driver: text(provider_thread, "driver"),
                provider_instance_id: text(provider_thread, "providerInstanceId"),
                ..Scope::default()
            };
            self.push(
                "provider-thread.updated",
                scope,
                spread(provider_thread, idle),
            );
        }
    }

    /// The events that stop the thread's sessions.
    fn session_stops(&self) -> Vec<Value> {
        let mut stops = Vec::new();
        for session in &self.projection.provider_sessions {
            let status = text(session, "status");
            let failed = status == Some("error");
            if status == Some("stopped")
                || (failed && list(session, "extensionStatuses").is_empty())
            {
                continue;
            }
            let mut stopped = json!({
                "status": if failed { "error" } else { "stopped" },
                "updatedAt": self.now,
            });
            if session.get("extensionStatuses").is_some() {
                stopped["extensionStatuses"] = json!([]);
            }
            if !failed {
                stopped["lastError"] = Value::Null;
            }
            let scope = Scope {
                driver: text(session, "driver"),
                provider_instance_id: text(session, "providerInstanceId"),
                ..Scope::default()
            };
            stops.push(self.event("provider-session.updated", scope, spread(session, stopped)));
        }
        stops
    }

    /// Tells the latest run of each provider thread what it lost.
    fn note_cancelled_work(&mut self) {
        let mut runs = Vec::new();
        for run in &self.projection.runs {
            match restart_background_note_run(run) {
                Ok(run) => runs.push(run),
                Err(error) => {
                    tracing::warn!(run_id = text(run, "id"), %error, "Skipping an unreadable run");
                }
            }
        }
        for (provider_thread_id, work) in std::mem::take(&mut self.cancelled_work) {
            let Some(run) = latest_started_run(&runs, Some(&provider_thread_id)) else {
                continue;
            };
            let known = run
                .restart_cancelled_background_work
                .as_deref()
                .unwrap_or_default();
            // A separate event: stale run snapshots can overwrite intervening lifecycle changes.
            let payload = json!({
                "runId": run.id,
                "restartCancelledBackgroundWork":
                    merge_restart_cancelled_background_work(known, &work),
            });
            let scope = find(&self.projection.runs, Some(&run.id)).map(Scope::of_run);
            self.push(
                "run.background-work-cancelled",
                scope.unwrap_or_default(),
                payload,
            );
        }
    }
}

/// The effect that continues a thread's lost run.
struct Continuation {
    effect: PendingOrchestrationEffectV2,
    /// Whether the outbox has it as settled.
    is_spent: bool,
}

/// What a cut run leaves open.
struct KeptOpen<'a> {
    /// Nodes of questions that a new message can still answer.
    request_node_ids: HashSet<&'a str>,
    /// Delegated task rows, items and nodes stay open: the child settles them.
    task_node_ids: HashSet<&'a str>,
    unsent_resume_run_ids: Vec<String>,
    unsent_resume_prompt_ids: HashSet<String>,
}

impl KeptOpen<'_> {
    fn is_unsent_resume(&self, run: &Value) -> bool {
        text(run, "id").is_some_and(|id| self.unsent_resume_run_ids.iter().any(|run| run == id))
    }

    fn stays_open(&self, item: &Value) -> bool {
        let unread_steer = text(item, "type") == Some("user_message")
            && text(item, "status") == Some("pending")
            && matches!(
                text(item, "inputIntent"),
                Some("steer" | "promoted_queued_to_steer")
            );
        text(item, "id").is_some_and(|id| self.unsent_resume_prompt_ids.contains(id))
            || text(item, "nodeId").is_some_and(|id| self.request_node_ids.contains(id))
            || is_app_owned_delegation_item(item)
            // A link card waits on the user, not the run, and answers by message.
            || text(item, "type") == Some("link_request")
            // The orchestrator queues a steer the provider never reported reading.
            || unread_steer
    }
}

/// `queuedRunsInDeliveryOrder` on records. A run that cannot be read goes last.
fn in_delivery_order<'a>(runs: &[&'a Value], messages: &[Value]) -> Vec<&'a Value> {
    let ordered = queued_runs_in_delivery_order(&QueuedRunProjection {
        runs: runs.iter().filter_map(|run| queued_run(run).ok()).collect(),
        messages: messages
            .iter()
            .map(|message| QueuedRunMessage {
                id: required(message, "id").to_owned(),
                delegated_completion: message.get("delegatedCompletion").cloned(),
            })
            .collect(),
    });
    let position = |run: &Value| {
        let known = ordered
            .iter()
            .position(|queued| text(run, "id") == Some(queued.id.as_str()));
        known.unwrap_or(ordered.len())
    };
    let mut runs = runs.to_vec();
    runs.sort_by_key(|run| position(run));
    runs
}

/// `projections.getThreadRecords`, for [`restart_stop_requested`].
fn records_of<'a>(
    projections: &'a dyn RecoveryProjections,
) -> impl Fn(
    String,
    &'static [ProjectionRecordField],
    ProjectionRecordFilter,
) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
    move |thread_id, fields, filter| {
        Box::pin(async move {
            projections
                .get_thread_records(&thread_id, fields, filter)
                .await
        })
    }
}

fn has_id(runs: &[&Value], run: &Value) -> bool {
    runs.iter().any(|other| other["id"] == run["id"])
}

impl ProviderRuntimeRecoveryService {
    /// `reconcileProjection`.
    pub(super) async fn reconcile_projection(
        &self,
        stored: ThreadRecords,
        pass: Pass<'_>,
        continue_after_restart: bool,
    ) -> Result<Reconciled, ProviderRuntimeRecoveryError> {
        let trigger = pass.trigger;
        let now_ms = (self.services.now)();
        let now = format_iso_millis(now_ms);
        let projection = &self.rewind_unaccepted_runs(stored).await?;
        let thread_id = required(&projection.thread, "id");
        let detail = format!(
            "Cancelled because the server {} before the provider work completed.",
            match trigger {
                RecoveryTrigger::Startup => "restarted",
                RecoveryTrigger::Shutdown => "shut down",
            }
        );
        let command_id = format!(
            "command:runtime-reconcile:{}:{thread_id}:{now}",
            trigger.as_str()
        );
        let mut runs = self.lost_runs(projection).await?;

        let pending_requests: Vec<&Value> = projection
            .runtime_requests
            .iter()
            .filter(|request| text(request, "status") == Some("pending"))
            .collect();
        // The lost provider callback cannot resume; persisted questions can be answered by a new
        // user message in threads that accept messages.
        let is_question = |request: &Value| {
            text(request, "kind") == Some("user_input")
                && capability(request) == Some("live")
                && !is_provider_native_subagent_thread(&projection.thread)
                && projection.turn_items.iter().any(|item| {
                    let questions = list(item, "questions");
                    text(item, "type") == Some("user_input_request")
                        && item["requestId"] == request["id"]
                        && item["nodeId"] == request["nodeId"]
                        && !questions.is_empty()
                        && questions
                            .iter()
                            .all(|question| !js_trim(required(question, "question")).is_empty())
                })
        };
        let (answerable, requests): (Vec<&Value>, Vec<&Value>) = pending_requests
            .into_iter()
            .partition(|request| capability(request) == Some("message") || is_question(request));

        let unstarted: Vec<&Value> = runs
            .iter()
            .copied()
            .filter(|run| {
                text(run, "status") == Some("starting")
                    && never_started(&run_start_state(run))
                    && !projection
                        .provider_turns
                        .iter()
                        .any(|turn| turn["runAttemptId"] == run["activeAttemptId"])
                    && !projection.runtime_requests.iter().any(|request| {
                        text(request, "status") == Some("pending")
                            && find(&projection.nodes, text(request, "nodeId"))
                                .is_some_and(|node| node["runId"] == run["id"])
                    })
            })
            .collect();
        let queued: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued"))
            .collect();
        let messages = self
            .messages_of(thread_id, unstarted.iter().chain(&queued))
            .await?;
        let message_of = |run: &Value| find(&messages, text(run, "userMessageId"));
        let is_retryable = |message: &Value| {
            text(message, "createdBy") == Some("user")
                && message.get("scheduledTaskId").is_none()
                && message.get("notification").is_none()
                && message.get("delegatedCompletion").is_none()
        };
        let retryable: Vec<&Value> = unstarted
            .iter()
            .copied()
            .filter(|run| message_of(run).is_some_and(is_retryable))
            .collect();
        // Nobody reviews a delegated, agent-sent or scheduled prompt, so it is sent again instead.
        let is_unattended = |message: &Value| {
            !is_retryable(message)
                && message.get("notification").is_none()
                && message.get("delegatedCompletion").is_none()
                && (message.get("scheduledTaskId").is_some()
                    || text(message, "creationSource") == Some("mcp"))
        };
        let mut resent = Vec::new();
        for run in &unstarted {
            if continue_after_restart
                && message_of(run).is_some_and(is_unattended)
                && self.may_resend(projection, run, now_ms).await?
            {
                resent.push(*run);
            }
        }
        let resends = resent
            .iter()
            .map(|run| {
                let run_id = required(run, "id");
                PendingOrchestrationEffectV2 {
                    id: format!("effect:restart-resend:{run_id}:{command_id}"),
                    command_id: format!("command:restart-resend:{run_id}"),
                    thread_id: thread_id.to_owned(),
                    request: OrchestrationEffectRequestV2::ProviderTurnStart {
                        run_id: run_id.to_owned(),
                    },
                    available_at: None,
                }
            })
            .collect();

        let mut settlement = Settlement::new(projection, trigger, &command_id, &now);
        for run in &resent {
            settlement.push("run.updated", Scope::of_run(run), (*run).clone());
        }
        let kept: Vec<&Value> = retryable.iter().chain(&resent).copied().collect();
        for run in &kept {
            settlement.rewind_attempt(run);
        }
        for item in self.user_messages_of(thread_id, &retryable).await? {
            let message = find(&messages, text(&item, "messageId"));
            if text(&item, "type") == Some("user_message") && message.is_some_and(is_retryable) {
                settlement.requeue_message(&item);
            }
        }
        runs.retain(|run| !has_id(&kept, run));
        let held = retryable
            .iter()
            .copied()
            .chain(in_delivery_order(&queued, &messages));
        for (index, run) in held.enumerate() {
            let buffered = message_of(run).is_some_and(|message| {
                is_buffered_provider_notification(&notification_mailbox_message(message))
            });
            if buffered {
                runs.push(run);
                continue;
            }
            if run["queueHeld"] == true && retryable.is_empty() {
                continue;
            }
            let mut held = json!({ "status": "queued", "queueHeld": true });
            if !retryable.is_empty() {
                held["queuePosition"] = json!(index + 1);
            }
            settlement.push("run.updated", Scope::of_run(run), spread(run, held));
        }

        let unsent_resumes: Vec<&Value> = runs
            .iter()
            .copied()
            .filter(|run| {
                run["startedAt"].is_null() && run.get("usageLimitContinuationOfRunId").is_some()
            })
            .collect();
        let limit_recovery = &projection.thread["limitRecovery"];
        // The unsent resume spent the worker's request id, so a fresh one lets it send again. An
        // untagged resume from an older server stays cancelled: its copy couldn't be hidden.
        if limit_recovery["autoResume"] == true && !unsent_resumes.is_empty() {
            let rearmed = json!({
                "limitRecovery": spread(limit_recovery, json!({ "requestId": command_id })),
                "updatedAt": now,
            });
            settlement.push(
                "thread.metadata-updated",
                Scope::default(),
                spread(&projection.thread, rearmed),
            );
        }
        let resume_prompts = self.user_messages_of(thread_id, &unsent_resumes).await?;
        for item in &resume_prompts {
            if text(item, "type") == Some("user_message") {
                settlement.hide_unsent_resume(item);
            }
        }
        for request in &answerable {
            if capability(request) == Some("live") {
                let by_message = json!({ "responseCapability": { "type": "message" } });
                let scope = Scope::default().node(text(request, "nodeId"));
                settlement.push(
                    "runtime-request.updated",
                    scope,
                    spread(request, by_message),
                );
            }
        }
        for request in &requests {
            settlement.close_request(request);
        }

        let delegations = projection
            .subagents
            .iter()
            .filter(|task| is_app_owned_delegation(task))
            .filter_map(|task| text(task, "id"));
        let delegation_items = projection
            .turn_items
            .iter()
            .filter(|item| is_app_owned_delegation_item(item))
            .filter_map(|item| text(item, "subagentId"));
        let kept_open = KeptOpen {
            request_node_ids: answerable
                .iter()
                .filter_map(|request| text(request, "nodeId"))
                .collect(),
            task_node_ids: delegations.chain(delegation_items).collect(),
            unsent_resume_run_ids: unsent_resumes
                .iter()
                .map(|run| required(run, "id").to_owned())
                .collect(),
            unsent_resume_prompt_ids: resume_prompts
                .iter()
                .map(|item| required(item, "id").to_owned())
                .collect(),
        };
        for run in &runs {
            settlement.cancel_run(run, &kept_open, &detail);
        }
        let cut_run_ids = runs.iter().filter_map(|run| text(run, "id")).collect();
        settlement.wake_parents_of_blocking_tasks(&cut_run_ids);
        settlement.cancel_stale_items(&cut_run_ids);
        settlement.end_native_subagents();
        settlement.idle_provider_threads();
        let session_stops = settlement.session_stops();
        if !pass.sessions_last {
            settlement.events.extend(session_stops.iter().cloned());
        }
        settlement.note_cancelled_work();
        let events = settlement.events;

        let continuation = if continue_after_restart {
            self.continuation(projection, trigger, now_ms, &command_id)
                .await?
        } else {
            None
        };
        let effect_types = PROCESS_BOUND_EFFECT_TYPES.map(str::to_owned).to_vec();
        let mut reconciled = Reconciled {
            terminalized_runs: runs.len(),
            closed_requests: requests.len(),
            resends,
            session_stops,
            ..Reconciled::default()
        };
        if events.is_empty() {
            let cancelled = self
                .services
                .outbox
                .cancel_unsettled(thread_id.to_owned(), effect_types, detail.clone())
                .await
                .map_err(|error| {
                    let cause = json!({ "message": detail, "cause": outbox_cause(error).0 });
                    failed(RecoveryOperation::Reconcile, Some(thread_id))(RunExecutionCause(cause))
                })?;
            reconciled.retired_effects = cancelled.len() as u64;
            reconciled.cancelled_effect_ids = cancelled;
        } else {
            if let Some(Continuation {
                effect,
                is_spent: true,
            }) = &continuation
            {
                // Before the commit that cancels the run: a crash in between leaves an effect
                // that the worker declines again.
                let reopened = self.services.outbox.reopen_settled(effect.clone()).await;
                reopened.map_err(|error| {
                    failed(RecoveryOperation::Reconcile, Some(thread_id))(outbox_cause(error))
                })?;
            }
            let effects = continuation
                .map(|continuation| continuation.effect)
                .into_iter()
                .collect();
            let cancelled = self
                .services
                .event_sink
                .commit_command(CommitCommandInput {
                    command_id: command_id.clone(),
                    thread_id: thread_id.to_owned(),
                    command_type: "provider-runtime.reconcile".to_owned(),
                    accepted_at: now.clone(),
                    events,
                    effects,
                    cancel_unsettled_effects: Some(CancelUnsettledEffects {
                        effect_types,
                        reason: detail,
                    }),
                    update_delegated_completion_only_run_id: None,
                })
                .await
                .map_err(failed(RecoveryOperation::Reconcile, Some(thread_id)))?;
            reconciled.retired_effects = cancelled as u64;
        }
        Ok(reconciled)
    }

    /// `nonterminalRuns`, without a waiting run whose checkpoint capture will still end it.
    async fn lost_runs<'a>(
        &self,
        projection: &'a ThreadRecords,
    ) -> Result<Vec<&'a Value>, ProviderRuntimeRecoveryError> {
        let mut lost = Vec::new();
        for run in &projection.runs {
            match text(run, "status") {
                Some("preparing" | "starting" | "running") => lost.push(run),
                Some("waiting") => {
                    let run_id = required(run, "id");
                    let captures = self
                        .effects_of(
                            required(&projection.thread, "id"),
                            format!("command:effect:checkpoint.capture:{run_id}"),
                        )
                        .await?;
                    let replayable = captures.iter().any(|effect| {
                        matches!(
                            &effect.request,
                            OrchestrationEffectRequestV2::CheckpointCapture { run_id: id, .. }
                                if id == run_id
                        ) && matches!(
                            effect.status,
                            OrchestrationEffectStatusV2::Pending
                                | OrchestrationEffectStatusV2::Running
                        )
                    });
                    if !replayable {
                        lost.push(run);
                    }
                }
                _ => {}
            }
        }
        Ok(lost)
    }

    async fn effects_of(
        &self,
        thread_id: &str,
        command_id: String,
    ) -> Result<Vec<OrchestrationEffectV2>, ProviderRuntimeRecoveryError> {
        self.services
            .outbox
            .list_by_command_id(command_id)
            .await
            .map_err(|error| {
                failed(RecoveryOperation::Reconcile, Some(thread_id))(outbox_cause(error))
            })
    }

    async fn messages_of<'a>(
        &self,
        thread_id: &str,
        runs: impl Iterator<Item = &'a &'a Value> + Send,
    ) -> Result<Vec<Value>, ProviderRuntimeRecoveryError> {
        let message_ids: Vec<String> = runs
            .filter_map(|run| text(run, "userMessageId"))
            .map(str::to_owned)
            .collect();
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let messages = self
            .services
            .projections
            .get_messages_by_id(thread_id, message_ids)
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        Ok(messages.into_values().collect())
    }

    async fn user_messages_of(
        &self,
        thread_id: &str,
        runs: &[&Value],
    ) -> Result<Vec<Value>, ProviderRuntimeRecoveryError> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let run_ids = runs
            .iter()
            .map(|run| Some(required(run, "id").to_owned()))
            .collect();
        let records = self
            .services
            .projections
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    turn_item_run_ids: Some(run_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        Ok(records.turn_items)
    }

    /// Whether the prompt of a run that never started goes out again.
    async fn may_resend(
        &self,
        projection: &ThreadRecords,
        run: &Value,
        now_ms: i64,
    ) -> Result<bool, ProviderRuntimeRecoveryError> {
        if restart_continuation_blocked(projection, run, now_ms, false) {
            return Ok(false);
        }
        let thread_id = required(&projection.thread, "id");
        let records = records_of(self.services.projections.as_ref());
        let stopped = restart_stop_requested(records, &projection.thread, run)
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        if stopped {
            return Ok(false);
        }
        let run_id = required(run, "id");
        let earlier = self
            .effects_of(thread_id, format!("command:restart-resend:{run_id}"))
            .await?;
        // A prompt whose start keeps crashing the server would otherwise be sent forever.
        let claimed = earlier.iter().filter(|effect| effect.attempt_count > 0);
        if claimed.count() >= MAX_RESENDS {
            tracing::warn!(
                thread_id,
                run_id,
                "Not resending a prompt that restarts cut too many times"
            );
            return Ok(false);
        }
        Ok(true)
    }

    async fn stored_continuation(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<Option<OrchestrationEffectV2>, ProviderRuntimeRecoveryError> {
        self.services
            .outbox
            .get(format!("effect:restart-continuation:{run_id}"))
            .await
            .map_err(|error| {
                failed(RecoveryOperation::Reconcile, Some(thread_id))(outbox_cause(error))
            })
    }

    /// A pass that skips a thread leaves the continuation it had to the worker, which declines it
    /// while the lost run still says that it runs. The pass that reads the thread again puts the
    /// same effect back in line, also at shutdown: the rest of the server finds a continuation
    /// that waits by this id, and the message it sends has an id of the run, so there is one.
    async fn continuation(
        &self,
        projection: &ThreadRecords,
        trigger: RecoveryTrigger,
        now_ms: i64,
        command_id: &str,
    ) -> Result<Option<Continuation>, ProviderRuntimeRecoveryError> {
        let Some(run) = skipped_continuation_run(projection, now_ms) else {
            return Ok(None);
        };
        let thread_id = required(&projection.thread, "id");
        let run_id = required(run, "id");
        let stored = self.stored_continuation(thread_id, run_id).await?;
        let is_spent = stored.is_some_and(|effect| {
            !matches!(
                effect.status,
                OrchestrationEffectStatusV2::Pending | OrchestrationEffectStatusV2::Running
            )
        });
        let is_lost_now = trigger == RecoveryTrigger::Startup
            && restart_continuation_run(projection, now_ms).is_some();
        if !is_spent && !is_lost_now {
            return Ok(None);
        }
        let process_loss_count = match trigger {
            RecoveryTrigger::Startup => self.process_loss_count(thread_id, run).await?,
            // As `prepare_for_shutdown` has it.
            RecoveryTrigger::Shutdown => 0,
        };
        Ok(Some(Continuation {
            effect: PendingOrchestrationEffectV2 {
                id: format!("effect:restart-continuation:{run_id}"),
                command_id: command_id.to_owned(),
                thread_id: thread_id.to_owned(),
                request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                    source_run_id: run_id.to_owned(),
                    process_loss_count: Some(process_loss_count),
                    cause: None,
                },
                available_at: None,
            },
            is_spent,
        }))
    }

    /// How many crashes in a row the continued turn has seen, this one included.
    async fn process_loss_count(
        &self,
        thread_id: &str,
        run: &Value,
    ) -> Result<i64, ProviderRuntimeRecoveryError> {
        let Some(source_run_id) = text(run, "restartContinuationOfRunId") else {
            return Ok(1);
        };
        // Normal upgrades must not exhaust an unfinished turn's crash allowance.
        if matches!(text(run, "status"), Some("completed" | "waiting")) {
            return Ok(1);
        }
        let previous = self.stored_continuation(thread_id, source_run_id).await?;
        Ok(match previous.map(|effect| effect.request) {
            Some(OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                process_loss_count,
                ..
            }) => 1 + process_loss_count.unwrap_or(0),
            _ => 1,
        })
    }
}

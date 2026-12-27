//! Stopping a turn, a thread or a subagent, and what a stop leaves behind.

mod background_work_settle;
pub(crate) mod cancel_idle_orphans;
pub(crate) mod end_native_subagent_trees;
pub(crate) mod hold_stopped_thread;
mod interrupt_before_start;
mod interrupt_unresponsive;
pub(crate) mod mark_stopped_run;
mod other_provider_interrupts;
mod run_interrupt;
mod run_interrupt_reason;
pub(crate) mod settle_background_work;
pub(crate) mod settle_interrupted_run;
pub(crate) mod stop_run_for_queued_command;
mod subagent_stop;
#[cfg(test)]
pub(crate) mod test_fixture;
mod thread_stop;
pub(crate) mod write_app_owned_task;

use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;

use super::prelude::*;
use crate::run_execution_service::USER_STOP_REASON;

/// The types of the turn items that can be work in the background.
const BACKGROUND_ITEM_TYPES: [&str; 3] = ["command_execution", "dynamic_tool", "subagent"];
/// `isOrchestrationV2WorkActive`, as a filter.
const ACTIVE_STATUSES: [&str; 3] = ["pending", "running", "waiting"];

/// Whether `derivePendingBackgroundWork` answers a task when it is given no pull requests. It reads
/// the records as they are, so an item that a decoder refuses does not fail this check. A later step
/// of the Stop can still fail on it.
pub(crate) fn has_pending_background_work(
    projection: &ThreadRecords,
    latest_run: Option<&Value>,
) -> bool {
    let settled = latest_run.is_some_and(|run| {
        matches!(
            text(run, "status"),
            Some("cancelled" | "completed" | "failed" | "interrupted" | "waiting")
        )
    });
    if has_live_run(&projection.runs) || !settled {
        return false;
    }
    let active_provider_thread_id = text(&projection.thread, "activeProviderThreadId");
    projection
        .provider_threads
        .iter()
        .filter(|thread| {
            active_provider_thread_id.is_none() || text(thread, "id") == active_provider_thread_id
        })
        .flat_map(|thread| list(thread, "pendingBackgroundTasks"))
        .any(|task| text(task, "taskId").is_some_and(|id| !id.is_empty()))
        || !pending_background_turn_items(&projection.turn_items, &projection.runs).is_empty()
}

/// The `run_interrupt_request` item of a run that Stop reached. Its run has a root node and a
/// provider thread.
fn interrupt_request_item(
    command: &Value,
    run: &Value,
    provider_turn_id: Option<&str>,
    ordinal: i64,
    now: &str,
) -> Value {
    json!({
        "id": derive::run_signal_turn_item(required(run, "id"), "interrupt-request"),
        "threadId": command["threadId"],
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "providerThreadId": run["providerThreadId"],
        "providerTurnId": provider_turn_id,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": ordinal,
        "status": "completed",
        "title": "Interrupt requested",
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
        "type": "run_interrupt_request",
        "message": text(command, "reason").unwrap_or(USER_STOP_REASON),
    })
}

/// An event about a run and its root node.
fn run_event(command: &Value, run: &Value, event_type: &str, now: &str, payload: Value) -> Value {
    json!({
        "type": event_type,
        "threadId": command["threadId"],
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "providerInstanceId": run["providerInstanceId"],
        "occurredAt": now,
        "payload": payload,
    })
}

impl Orchestrator {
    /// The `allocateEventId` that functions of other modules take.
    fn allocate_event_id(&self, command: &Value) -> String {
        self.services.id_allocator.event(EventInput {
            thread_id: text(command, "threadId"),
            command_id: text(command, "commandId"),
            provider_session_id: None,
        })
    }

    /// Whether `providerSessions` has a live session. A failed lookup is no session.
    async fn is_live_session(&self, provider_session_id: Option<&str>) -> bool {
        match provider_session_id {
            None => false,
            Some(id) => matches!(self.services.provider_sessions.get(id).await, Ok(Some(_))),
        }
    }
}

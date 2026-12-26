#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/RunExecutionService.ts`: starts a run's provider turn,
//! stores what the provider reports until the run and the work it began are over, and settles the
//! run however that ends.
//!
//! Runs, nodes, subagents, turn items and events are contract JSON, as the event sink takes them.

use std::collections::{HashMap, HashSet};

use ortres_provider::adapter_event::{SettledTurnStatus, ThreadDisposition, TurnTerminal};
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Map, Value, json};

use crate::provider_event_ingestor::normalize::{text, with};

mod agent_turns_settled;
pub(crate) mod interrupt_lost_tool_calls;
mod make_failed_terminal_event;
mod run_baseline_input;
mod touch_mcp_credential;

pub(crate) use interrupt_lost_tool_calls::with_sql_errors;
pub use interrupt_lost_tool_calls::{
    Load, RunExecutionCause, RunExecutionIngestError, RunExecutionServiceV2Error,
    RunExecutionServiceV2StartRootRunInput, RunExecutionStartError,
    make_provider_event_routing_state, route_provider_event,
};
pub use run_baseline_input::{
    CaptureBaselineInput, RunBaseline, RunBaselineInput, RunExecutionAgentProfiles,
    RunExecutionCheckpoints, RunExecutionEventSink, RunExecutionMcpAppModelContext,
    RunExecutionMcpSessions, RunExecutionPreviewAgentActivity, RunExecutionServerSettings,
    RunExecutionServiceV2, RunExecutionServices, RunExecutionTurnItemPositions, layer,
};
pub use touch_mcp_credential::USER_STOP_REASON;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

/// Contract records by id, in the order they were first added: `serde_json` keeps it here, as a
/// JavaScript `Map` does. Remove with `shift_remove`; `remove` would reorder the rest.
pub type Records = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEventRoutingState {
    pub owned_thread_ids: HashSet<String>,
    /// After root settlement, new children belong to the live run unless their coordinator still
    /// holds this run open.
    pub root_turn_ended: bool,
    pub workflow_member_parents: HashMap<String, String>,
    pub owned_provider_thread_ids: HashSet<String>,
    /// The provider thread of each owned provider turn.
    pub owned_provider_turns: HashMap<String, String>,
    /// The run of each inherited item.
    pub inherited_background_turn_items: HashMap<String, String>,
    pub root_provider_turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEventRouteIdentity {
    pub thread_id: String,
    pub run_id: String,
    pub attempt_id: String,
    pub provider_thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedBackgroundTurnItemRoute {
    pub id: String,
    pub run_id: String,
}

type ProviderTerminalEvent = TurnTerminal;

fn terminal_status(terminal: &ProviderTerminalEvent) -> &'static str {
    match terminal {
        TurnTerminal::Failed(_) => "failed",
        TurnTerminal::Settled(terminal) => match terminal.status {
            SettledTurnStatus::Completed => "completed",
            SettledTurnStatus::Interrupted => "interrupted",
            SettledTurnStatus::Cancelled => "cancelled",
        },
    }
}

fn terminal_reason(terminal: &ProviderTerminalEvent) -> Option<&str> {
    match terminal {
        TurnTerminal::Failed(_) => None,
        TurnTerminal::Settled(terminal) => terminal.reason.as_deref(),
    }
}

fn prompt_dropped(terminal: &ProviderTerminalEvent) -> bool {
    let dropped = match terminal {
        TurnTerminal::Failed(terminal) => terminal.prompt_dropped,
        TurnTerminal::Settled(terminal) => terminal.prompt_dropped,
    };
    dropped == Some(true)
}

fn thread_disposition(terminal: &ProviderTerminalEvent) -> ThreadDisposition {
    match terminal {
        TurnTerminal::Failed(terminal) => terminal.thread_disposition,
        TurnTerminal::Settled(terminal) => terminal.thread_disposition,
    }
}

/// A string field the contract requires.
fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    text(value, key).unwrap_or_default()
}

fn status(record: &Value) -> &str {
    field(record, "status")
}

fn is_terminal_provider_turn_status(status: &str) -> bool {
    matches!(status, "completed" | "interrupted" | "failed" | "cancelled")
}

fn is_settled_subagent_status(status: &str) -> bool {
    !is_orchestration_v2_work_active(status)
}

fn is_background_capable_turn_item_type(item_type: &str) -> bool {
    matches!(item_type, "command_execution" | "dynamic_tool" | "subagent")
}

fn is_settled_turn_item_status(status: &str) -> bool {
    !is_orchestration_v2_work_active(status)
}

fn is_settled_run_eligible_for_inherited_background(status: &str) -> bool {
    matches!(status, "interrupted" | "failed" | "cancelled")
}

#[derive(Debug, Clone, Copy)]
pub struct SelectInheritedBackgroundTurnItemsInput<'a> {
    pub thread_id: &'a str,
    pub current_provider_thread_id: &'a str,
    pub current_run_ordinal: i64,
    pub runs: &'a [Value],
    pub turn_items: &'a [Value],
}

/// Use durable provider-thread lineage; sessions can host multiple threads.
pub fn select_inherited_background_turn_items(
    input: SelectInheritedBackgroundTurnItemsInput<'_>,
) -> Vec<InheritedBackgroundTurnItemRoute> {
    let settled_prior_run_ids: HashSet<&str> = (input.runs.iter())
        .filter(|run| {
            field(run, "threadId") == input.thread_id
                && (run["ordinal"].as_i64())
                    .is_some_and(|ordinal| ordinal < input.current_run_ordinal)
                && is_settled_run_eligible_for_inherited_background(status(run))
        })
        .map(|run| field(run, "id"))
        .collect();
    (input.turn_items.iter())
        .filter(|item| {
            field(item, "threadId") == input.thread_id
                && text(item, "providerThreadId") == Some(input.current_provider_thread_id)
                && is_background_capable_turn_item_type(field(item, "type"))
                && !is_settled_turn_item_status(status(item))
        })
        .filter_map(|item| {
            let run_id = text(item, "runId").filter(|id| settled_prior_run_ids.contains(id))?;
            Some(InheritedBackgroundTurnItemRoute {
                id: field(item, "id").to_owned(),
                run_id: run_id.to_owned(),
            })
        })
        .collect()
}

/// Tool calls that only a live provider process can end.
fn is_process_bound_tool_call_type(item_type: &str) -> bool {
    matches!(item_type, "command_execution" | "dynamic_tool")
}

/// The subagents a run started that have not settled, and what they still have open.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenRunOwnedSubagentProjection {
    pub subagents: Records,
    /// The parent's `subagent` turn items, by subagent id.
    pub turn_items: Records,
    pub child_turn_items: Records,
    pub nodes: Records,
    pub linked_child_thread_ids: HashSet<String>,
}

impl OpenRunOwnedSubagentProjection {
    fn link_child_thread(&mut self, child_thread_id: Option<&str>) {
        if let Some(id) = child_thread_id
            && !self.linked_child_thread_ids.contains(id)
        {
            self.linked_child_thread_ids.insert(id.to_owned());
        }
    }
}

/// Adds or updates an open record, and forgets one that settled.
fn track(records: &mut Records, id: &str, record: &Value, settled: bool) {
    if settled {
        records.shift_remove(id);
    } else {
        records.insert(id.to_owned(), record.clone());
    }
}

/// Stored rows of a thread's unsettled work.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnsettledWork {
    pub subagents: Vec<Value>,
    pub nodes: Vec<Value>,
    pub turn_items: Vec<Value>,
}

fn is_open_execution_node_status(status: &str) -> bool {
    matches!(status, "pending" | "running" | "waiting")
}

fn is_run_owned_subagent_terminal_status(status: &str) -> bool {
    matches!(status, "interrupted" | "failed" | "cancelled")
}

fn streamed_thread_id(event: &Value) -> Option<&str> {
    match field(event, "type") {
        "message.updated" => text(&event["message"], "threadId"),
        "turn_item.updated" => text(&event["turnItem"], "threadId"),
        _ => None,
    }
}

fn child_turns_continue(terminal: &ProviderTerminalEvent) -> bool {
    matches!(terminal, TurnTerminal::Failed(terminal) if terminal.child_turns_continue == Some(true))
}

/// Launching runs still ingest running subagents; taking them over would duplicate events.
pub fn can_route_related_subagent(status: &str) -> bool {
    status == "completed"
}

/// A domain event this service writes; a `None` field leaves its key out.
pub(crate) struct RunDomainEvent<'a> {
    pub(crate) event_type: &'a str,
    pub(crate) thread_id: &'a str,
    pub(crate) run_id: Option<&'a str>,
    pub(crate) node_id: Option<&'a str>,
    pub(crate) driver: Option<&'a Value>,
    pub(crate) provider_instance_id: &'a Value,
    pub(crate) occurred_at: &'a str,
    pub(crate) payload: Value,
}

impl RunDomainEvent<'_> {
    pub(crate) fn with_id(self, id: String) -> Value {
        let mut event = json!({
            "id": id,
            "type": self.event_type,
            "threadId": self.thread_id,
        });
        if let Some(run_id) = self.run_id {
            event["runId"] = json!(run_id);
        }
        if let Some(node_id) = self.node_id {
            event["nodeId"] = json!(node_id);
        }
        if let Some(driver) = self.driver {
            event["driver"] = driver.clone();
        }
        event["providerInstanceId"] = self.provider_instance_id.clone();
        event["occurredAt"] = json!(self.occurred_at);
        event["payload"] = self.payload;
        event
    }
}

pub(crate) fn allocate_event_id(run: &Value) -> String {
    allocate::event(allocate::EventInput {
        thread_id: Some(field(run, "threadId")),
        ..allocate::EventInput::default()
    })
}

#[derive(Clone, Copy)]
pub struct CascadeTerminalizeInput<'a> {
    pub run: &'a Value,
    pub open: &'a OpenRunOwnedSubagentProjection,
    /// `interrupted`, `failed` or `cancelled`.
    pub status: &'a str,
    pub completed_at: &'a str,
    pub allocate_event_id: &'a (dyn Fn() -> String + Sync),
}

/// The events that end a run's open subagents, with their nodes and items, as the run ended.
pub fn cascade_terminalize_run_owned_subagents(input: CascadeTerminalizeInput<'_>) -> Vec<Value> {
    let CascadeTerminalizeInput {
        run,
        open,
        completed_at,
        allocate_event_id,
        ..
    } = input;
    let run_id = field(run, "id");
    let provider_instance_id = &run["providerInstanceId"];
    let ended = || {
        [
            ("status", json!(input.status)),
            ("completedAt", json!(completed_at)),
        ]
    };
    let updated = || [("updatedAt", json!(completed_at))];
    let mut events = Vec::new();
    // Prefer lifetime linkage over currently-open rows: subagent/turn-item snapshots may
    // terminalize before the linked child-thread node settles.
    let mut child_thread_ids: HashSet<&str> = (open.linked_child_thread_ids.iter())
        .map(String::as_str)
        .collect();
    child_thread_ids.extend(
        (open.subagents.values().chain(open.turn_items.values()))
            .filter_map(|item| text(item, "childThreadId")),
    );
    let mut seen = HashSet::new();
    let keys = (open.subagents.keys())
        .chain(open.turn_items.keys())
        .chain(open.nodes.keys())
        .filter(|key| seen.insert(*key));
    for key in keys {
        if let Some(subagent) = open.subagents.get(key)
            && !is_settled_subagent_status(status(subagent))
        {
            let event = RunDomainEvent {
                event_type: "subagent.updated",
                thread_id: field(subagent, "threadId"),
                run_id: Some(run_id),
                node_id: text(subagent, "id"),
                driver: Some(&subagent["driver"]),
                provider_instance_id: &subagent["providerInstanceId"],
                occurred_at: completed_at,
                payload: with(with(subagent.clone(), ended()), updated()),
            };
            events.push(event.with_id(allocate_event_id()));
        }
        if let Some(node) = open.nodes.get(key)
            && ((field(node, "threadId") == field(run, "threadId")
                && text(node, "runId") == Some(run_id))
                || child_thread_ids.contains(field(node, "threadId")))
            && is_open_execution_node_status(status(node))
        {
            let event = RunDomainEvent {
                event_type: "node.updated",
                thread_id: field(node, "threadId"),
                run_id: Some(text(node, "runId").unwrap_or(run_id)),
                node_id: text(node, "id"),
                driver: None,
                provider_instance_id,
                occurred_at: completed_at,
                payload: with(node.clone(), ended()),
            };
            events.push(event.with_id(allocate_event_id()));
        }
        if let Some(turn_item) = open.turn_items.get(key)
            && text(turn_item, "runId") == Some(run_id)
            && !is_settled_turn_item_status(status(turn_item))
        {
            let event = RunDomainEvent {
                event_type: "turn-item.updated",
                thread_id: field(turn_item, "threadId"),
                run_id: Some(run_id),
                node_id: text(turn_item, "nodeId"),
                driver: None,
                provider_instance_id,
                occurred_at: completed_at,
                payload: with(with(turn_item.clone(), ended()), updated()),
            };
            events.push(event.with_id(allocate_event_id()));
        }
    }
    for turn_item in open.child_turn_items.values() {
        if !child_thread_ids.contains(field(turn_item, "threadId"))
            || is_settled_turn_item_status(status(turn_item))
        {
            continue;
        }
        let mut payload = turn_item.clone();
        if payload.get("streaming").is_some() {
            payload["streaming"] = json!(false);
        }
        let event = RunDomainEvent {
            event_type: "turn-item.updated",
            thread_id: field(turn_item, "threadId"),
            run_id: Some(text(turn_item, "runId").unwrap_or(run_id)),
            node_id: text(turn_item, "nodeId"),
            driver: None,
            provider_instance_id,
            occurred_at: completed_at,
            payload: with(with(payload, ended()), updated()),
        };
        events.push(event.with_id(allocate_event_id()));
    }
    events
}

#![allow(dead_code)]

//! `OrchestrationV2DomainEventJson` (`packages/contracts/src/orchestrationV2.ts`): the events
//! the event store appends and the projections apply, in their encoded form.

use std::fmt;

use serde_json::Value;

use crate::projection_provider_payloads::{
    checkpoint, checkpoint_scope, context_handoff, context_transfer, provider_session,
    provider_thread, provider_turn, runtime_request,
};
use crate::projection_run_payloads::{
    conversation_message, execution_node, plan_artifact, restart_cancelled_background_work, run,
    run_attempt, run_output, subagent,
};
use crate::pull_request_links::normalize_pull_request_link;
use crate::thread_payload::{app_thread, thread_visit};
use crate::turn_item_payload::{D, Fail, Fields, array, date, slug, string, trimmed, turn_item};

/// An event Node's `encode` would refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDomainEvent {
    pub event_type: String,
}

impl fmt::Display for InvalidDomainEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "The {} event does not match OrchestrationV2DomainEventJson.",
            self.event_type
        )
    }
}

impl std::error::Error for InvalidDomainEvent {}

fn from_option(decoded: Option<Value>) -> D {
    decoded.ok_or(Fail::Reject)
}

fn background_work_cancelled(value: &Value) -> D {
    Fields::of(value)?
        .required("runId", trimmed)?
        .required(
            "restartCancelledBackgroundWork",
            array(restart_cancelled_background_work),
        )?
        .done()
}

fn run_output_submitted(value: &Value) -> D {
    Fields::of(value)?
        .required("runId", trimmed)?
        .required("output", run_output)?
        .done()
}

fn provider_session_detached(value: &Value) -> D {
    Fields::of(value)?
        .required("providerSessionId", trimmed)?
        .required("detachedAt", date)?
        .optional("reason", string)?
        .done()
}

fn checkpoint_rollback_request(value: &Value) -> D {
    Fields::of(value)?
        .required("scopeId", trimmed)?
        .required("checkpointId", trimmed)?
        .required("requestedAt", date)?
        .done()
}

/// The events whose payload is the whole thread.
pub const THREAD_PAYLOAD_EVENT_TYPES: [&str; 24] = [
    "thread.created",
    "thread.archived",
    "thread.unarchived",
    "thread.deleted",
    "thread.settled",
    "thread.unsettled",
    "thread.snoozed",
    "thread.unsnoozed",
    "thread.auto-settle-set",
    "thread.pinned",
    "thread.unpinned",
    "thread.pin-reordered",
    "thread.active-reordered",
    "thread.tags-updated",
    "thread.visited",
    "thread.marked-unread",
    "thread.metadata-updated",
    "thread.pull-request-synced",
    "thread.issue-synced",
    "thread.runtime-mode-updated",
    "thread.interaction-mode-updated",
    "thread.model-selection-updated",
    "thread.provider-switched",
    "thread.guest-share-updated",
];

/// The payload schema of one event type, decoded then encoded.
fn payload(event_type: &str, value: &Value) -> D {
    match event_type {
        event_type if THREAD_PAYLOAD_EVENT_TYPES.contains(&event_type) => {
            from_option(app_thread(value))
        }
        "thread.pull-request-link-updated" => from_option(normalize_pull_request_link(value)),
        "thread.visit-recorded" => from_option(thread_visit(value)),
        "run.created" | "run.updated" => run(value),
        "run.background-work-cancelled" => background_work_cancelled(value),
        "run.output-submitted" => run_output_submitted(value),
        "run-attempt.created" | "run-attempt.updated" => run_attempt(value),
        "node.updated" => execution_node(value),
        "subagent.updated" => subagent(value),
        "provider-session.attached" | "provider-session.updated" => provider_session(value),
        "provider-session.detached" => provider_session_detached(value),
        "provider-thread.updated" => provider_thread(value),
        "provider-turn.updated" => provider_turn(value),
        "runtime-request.updated" => runtime_request(value),
        "message.updated" => conversation_message(value),
        "turn-item.updated" => turn_item(value),
        "plan.updated" => plan_artifact(value),
        "checkpoint-scope.created" => checkpoint_scope(value),
        "checkpoint.captured" => checkpoint(value),
        "checkpoint.rollback-requested" => checkpoint_rollback_request(value),
        "context-handoff.updated" => context_handoff(value),
        "context-transfer.created" | "context-transfer.updated" => context_transfer(value),
        _ => Err(Fail::Reject),
    }
}

/// `event` decoded and encoded with `OrchestrationV2DomainEventJson`: ids are trimmed, dates are
/// canonical, undeclared keys are gone and keys are in schema field order.
pub fn normalize_domain_event(event: &Value) -> Result<Value, InvalidDomainEvent> {
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let normalize = || -> D {
        Fields::of(event)?
            .required("id", trimmed)?
            .required("threadId", trimmed)?
            .optional("runId", trimmed)?
            .optional("nodeId", trimmed)?
            .optional("driver", slug)?
            .optional("providerInstanceId", slug)?
            .optional("rawEventId", trimmed)?
            .required("occurredAt", date)?
            .required("type", string)?
            .required("payload", |value| payload(event_type, value))?
            .done()
    };
    normalize().map_err(|_| InvalidDomainEvent {
        event_type: event_type.to_owned(),
    })
}

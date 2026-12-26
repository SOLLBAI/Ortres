use std::error::Error;

use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};

use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::QueuedRunStartError;
use crate::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use crate::provider_switch_service::{ProviderSwitchPlanCause, ProviderSwitchPlanError};

/// The provider's own error in the chain of `cause`. No other error has a tag that
/// `makeProviderFailure` turns into a text.
fn provider_error<'a>(cause: &'a (dyn Error + 'static)) -> Option<&'a ProviderAdapterV2Error> {
    if let Some(error) = cause.downcast_ref::<ProviderAdapterV2Error>() {
        return Some(error);
    }
    if let Some(ProviderAdapterRegistryV2Error::Metadata { cause, .. }) = cause.downcast_ref() {
        return Some(cause);
    }
    if let Some(error) = cause.downcast_ref::<ProviderSwitchPlanError>()
        && let ProviderSwitchPlanCause::Adapter(cause) = error.cause.as_ref()
    {
        return Some(cause);
    }
    provider_error(cause.source()?)
}

fn start_failure(cause: &QueuedRunStartError) -> Value {
    let (code, class, provider_cause) = match cause {
        QueuedRunStartError::CapabilityUnsupported(_) => (
            "context_handoff_unsupported",
            OrchestrationV2ProviderFailureClass::ValidationError,
            None,
        ),
        QueuedRunStartError::Orchestrator(error) => (
            "queued_start_failed",
            OrchestrationV2ProviderFailureClass::Unknown,
            provider_error(error).map(ProviderAdapterV2Error::to_cause),
        ),
        QueuedRunStartError::Defect(_) => (
            "queued_start_failed",
            OrchestrationV2ProviderFailureClass::Unknown,
            None,
        ),
    };
    let failure = make_provider_failure(&ProviderFailureInput {
        cause: provider_cause.as_ref(),
        code: Some(code),
        class: Some(class),
        ..ProviderFailureInput::default()
    });
    json!(failure)
}

impl Orchestrator {
    /// `failQueuedRunStart`.
    pub(crate) async fn fail_queued_run_start(
        &self,
        thread_id: &str,
        cause: &QueuedRunStartError,
        queued_run_id: Option<&str>,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[
                    Field::Runs,
                    Field::Nodes,
                    Field::Attempts,
                    Field::ProviderThreads,
                    Field::TurnItems,
                    Field::Messages,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let queued_run = match queued_run_id {
            None => next_queued_run(&projection)?,
            Some(id) => {
                find(&projection.runs, Some(id)).filter(|run| text(run, "status") == Some("queued"))
            }
        };
        let Some(run) = queued_run else {
            return Ok(());
        };
        let run_id = required(run, "id");
        let now = self.now();
        let root_node = find(&projection.nodes, text(run, "rootNodeId"));
        let attempt = find(&projection.attempts, text(run, "activeAttemptId"));
        let provider_thread = find(&projection.provider_threads, text(run, "providerThreadId"));
        let event = |event_type: &str, payload: Value| {
            let mut event = json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": payload,
            });
            if let Some(root_node) = root_node {
                event["nodeId"] = root_node["id"].clone();
            }
            event
        };
        let ended = json!({"status": "failed", "completedAt": now});
        // A steer that fell back to the queue keeps its user item, hidden while the run is queued.
        // Republish it before the failure so clients whose bounded snapshot omitted it can show the
        // prompt beside the error.
        let mut events: Vec<Value> = projection
            .turn_items
            .iter()
            .filter(|item| text(item, "runId") == Some(run_id))
            .map(|item| {
                let item = spread(item, ended.clone());
                event(
                    "turn-item.updated",
                    spread(&item, json!({"updatedAt": now})),
                )
            })
            .collect();
        if let Some(root_node) = root_node {
            if let Some(attempt) = attempt {
                events.push(event("run-attempt.updated", spread(attempt, ended.clone())));
            }
            events.push(event("node.updated", spread(root_node, ended.clone())));
            if let Some(provider_thread) = provider_thread {
                let error = json!({
                    "id": derive::turn_item_from_provider_item(
                        required(provider_thread, "driver"),
                        &format!("queued-start-failure:{run_id}"),
                    ),
                    "threadId": thread_id,
                    "runId": run_id,
                    "nodeId": root_node["id"],
                    "providerThreadId": provider_thread["id"],
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "parentItemId": null,
                    "ordinal": self.next_turn_item_ordinal(&projection).await?,
                    "status": "failed",
                    "title": "Queued provider could not start",
                    "startedAt": now,
                    "completedAt": now,
                    "updatedAt": now,
                    "type": "error",
                    "failure": start_failure(cause),
                });
                events.push(event("turn-item.updated", error));
            }
        }
        let run = spread(run, spread(&ended, json!({"queuePosition": null})));
        events.push(event("run.updated", run));
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(thread_id))
    }
}

#[cfg(test)]
mod tests;

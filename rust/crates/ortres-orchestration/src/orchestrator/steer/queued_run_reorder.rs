use crate::orchestrator::prelude::*;
use crate::queued_run_order::{
    QueuedRun, is_automatic_completion_run, queued_runs_in_delivery_order,
};

impl Orchestrator {
    /// `dispatchQueuedRunReorder`.
    pub(crate) async fn dispatch_queued_run_reorder(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let mut projection = self
            .load_projection_for_command(
                command,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter {
                    run_statuses: strings(&["queued"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let message_ids: Vec<String> = projection
            .runs
            .iter()
            .filter_map(|run| text(run, "userMessageId").map(str::to_owned))
            .collect();
        if !message_ids.is_empty() {
            projection.messages = self
                .load_projection_for_command(
                    command,
                    &[ProjectionRecordField::Messages],
                    ProjectionRecordFilter {
                        message_ids: Some(message_ids),
                        message_roles: strings(&["user"]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?
                .messages;
        }
        let run_id = required(command, "runId");
        let queue = queued_run_projection(&projection)?;
        let queued_runs = queued_runs_in_delivery_order(&queue);
        let Some(moving) = queued_runs.iter().find(|run| run.id == run_id) else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} is not queued."),
            ));
        };
        let moving_message = find(&projection.messages, Some(&moving.user_message_id));
        if moving_message.is_some_and(is_automatic_delivery) {
            return Err(dispatch_error(
                command,
                "Automatic completion deliveries cannot be reordered.",
            ));
        }
        let (automatic_runs, reorderable_runs): (Vec<&QueuedRun>, Vec<&QueuedRun>) = queued_runs
            .iter()
            .partition(|run| is_automatic_completion_run(&queue, run));
        let before_run_id = text(command, "beforeRunId");
        if before_run_id.is_some_and(|id| automatic_runs.iter().any(|run| run.id == id)) {
            return Err(dispatch_error(
                command,
                "Queued messages cannot be reordered ahead of automatic completion delivery.",
            ));
        }
        let mut reordered: Vec<&QueuedRun> = reorderable_runs
            .into_iter()
            .filter(|run| run.id != run_id)
            .collect();
        let before_index = match before_run_id {
            None => reordered.len(),
            Some(id) => {
                let index = reordered.iter().position(|run| run.id == id);
                index.ok_or_else(|| {
                    dispatch_error(command, format!("Queue target {id} is not queued."))
                })?
            }
        };
        reordered.insert(before_index, moving);
        let now = self.now();
        for (queued, queue_position) in automatic_runs.into_iter().chain(reordered).zip(1_i64..) {
            if queued.queue_position == Some(queue_position) {
                continue;
            }
            let Some(run) = find(&projection.runs, Some(&queued.id)) else {
                continue;
            };
            let event = json!({
                "type": "run.updated",
                "threadId": required(command, "threadId"),
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(run, json!({"queuePosition": queue_position})),
            });
            let node_id = optional("nodeId", text(run, "rootNodeId"));
            self.emit(events, command, spread(&event, node_id));
        }
        Ok(())
    }
}

/// Whether Ortres queued this message itself: `delegatedCompletion !== undefined || notification
/// !== undefined`.
pub(super) fn is_automatic_delivery(message: &Value) -> bool {
    message.get("delegatedCompletion").is_some() || message.get("notification").is_some()
}

#[cfg(test)]
mod tests;

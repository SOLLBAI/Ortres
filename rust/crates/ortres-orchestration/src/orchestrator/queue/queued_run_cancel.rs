use crate::guest_share_decider::guest_share_after_cancelled_send;
use crate::orchestrator::prelude::*;

/// What `dispatchQueuedRunCancel` disposes of a cancelled wake. Settling disposes its whole
/// cohort, so a sibling's late result cannot unsettle the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposes {
    Wake,
    Cohort,
}

impl Orchestrator {
    /// `emitQueuedRunCancellation`.
    pub(crate) fn emit_queued_run_cancellation(
        &self,
        command: &Value,
        events: &mut Events,
        projection: &ThreadRecords,
        run: &Value,
        now: &str,
    ) {
        for event in queued_run_cancellation_events(projection, run, now) {
            self.emit(events, command, event);
        }
    }

    /// `dispatchQueuedRunCancel`.
    pub(crate) async fn dispatch_queued_run_cancel(
        &self,
        command: &Value,
        events: &mut Events,
        disposes: Disposes,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let run_id = required(command, "runId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Messages,
                    Field::Nodes,
                    Field::Attempts,
                    Field::Subagents,
                    Field::TurnItems,
                ],
                // Cancelling reads the queued run's own message and root node, never a settled leaf.
                ProjectionRecordFilter {
                    turn_item_types: strings(&[]),
                    message_roles: strings(&["user"]),
                    message_run_ids: strings(&[run_id]),
                    omit_settled_leaf_nodes: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let Some(queued_run) = find(&projection.runs, Some(run_id))
            .filter(|run| text(run, "status") == Some("queued"))
        else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} is not queued."),
            ));
        };
        let queued_message = find(&projection.messages, text(queued_run, "userMessageId"));
        let now = self.now();
        if let Some(delivery) =
            queued_message.and_then(|message| message.get("delegatedCompletion"))
        {
            self.dispose_delegated_completion_cohort(DisposeDelegatedCompletionCohort {
                command,
                events,
                projection: &projection,
                parent_run_id: required(delivery, "parentRunId"),
                disposition: "disposed",
                now: &now,
                cancel_queued_delivery: false,
                interrupted_wake_task_ids: (disposes == Disposes::Wake)
                    .then(|| list(delivery, "taskIds")),
            });
        }
        self.emit_queued_run_cancellation(command, events, &projection, queued_run, &now);
        let guest = queued_message
            .and_then(|message| message.get("context"))
            .and_then(|context| context.get("guest"));
        if let Some(guest) = guest {
            let thread = guest_share_after_cancelled_send(&projection.thread, guest, &now);
            if thread != projection.thread {
                self.emit(
                    events,
                    command,
                    json!({
                        "type": "thread.guest-share-updated",
                        "threadId": required(command, "threadId"),
                        "providerInstanceId": thread["providerInstanceId"],
                        "occurredAt": now,
                        "payload": thread,
                    }),
                );
            }
        }
        Ok(())
    }
}

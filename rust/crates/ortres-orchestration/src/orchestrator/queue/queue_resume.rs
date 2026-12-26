use crate::orchestrator::prelude::*;
use crate::queued_run_order::queued_runs_in_delivery_order;

impl Orchestrator {
    /// The `queued-run.start` and `queue.resume` arm of `dispatchOnce`: releases every held run.
    /// The dispatch then starts the next one.
    pub(crate) async fn dispatch_queue_resume(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::TurnItems,
                    Field::ProviderSessions,
                    Field::Messages,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["error"]),
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let thread = &projection.thread;
        if !thread["archivedAt"].is_null() || !thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is not active."),
            ));
        }
        let is_queued = |run: &&Value| text(run, "status") == Some("queued");
        let mut next_run = None;
        if command_type(command) == "queued-run.start" {
            next_run = find(&projection.runs, text(command, "runId")).filter(is_queued);
            let message = next_run
                .and_then(|run| find(&projection.messages, text(run, "userMessageId")))
                .filter(|message| {
                    message.get("delegatedCompletion").is_none()
                        && message.get("notification").is_none()
                });
            if message.is_none() || projection.runs.iter().any(is_active_run) {
                return Err(dispatch_error(
                    command,
                    "A queued user message can only be sent now while the thread is stopped.",
                ));
            }
        } else if let Some(first) =
            queued_runs_in_delivery_order(&queued_run_projection(&projection)?).first()
        {
            next_run = find(&projection.runs, Some(&first.id));
        }
        let instance_id = next_run.map_or(required(thread, "providerInstanceId"), |run| {
            required(queued_run_model_selection(&projection, run), "instanceId")
        });
        if usage_limit_holds_queue(&projection, instance_id, None) {
            return Err(dispatch_error(
                command,
                "Continue the limited thread before resuming its queue.",
            ));
        }
        if worktree_setup_pending(&projection) {
            return Err(dispatch_error(
                command,
                "Retry worktree setup or choose a workspace before resuming the queue.",
            ));
        }
        let now = self.now();
        let queued: Vec<&Value> = projection.runs.iter().filter(is_queued).collect();
        for run in &queued {
            self.emit(
                events,
                command,
                json!({
                    "type": "run.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(run, json!({"queueHeld": false})),
                }),
            );
        }
        if queued.is_empty() {
            self.emit(
                events,
                command,
                json!({
                    "type": "thread.metadata-updated",
                    "threadId": thread_id,
                    "occurredAt": now,
                    "payload": thread,
                }),
            );
        }
        Ok(())
    }
}

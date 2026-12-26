use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `releaseUnattendedHolds`.
    pub(crate) async fn release_unattended_holds(
        &self,
        thread_id: &str,
        completed_run_id: &str,
    ) -> Dispatched {
        let held = self
            .projection_store
            .get_held_queued_runs(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if held.is_empty() {
            return Ok(());
        }
        self.release_held_runs(thread_id, completed_run_id, held)
            .await
    }

    /// The rest of `releaseUnattendedHolds`, from `held` on.
    async fn release_held_runs(
        &self,
        thread_id: &str,
        completed_run_id: &str,
        held: Vec<Value>,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let message_ids = held
            .iter()
            .filter_map(|run| text(run, "userMessageId"))
            .map(str::to_owned);
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[Field::Runs, Field::Messages, Field::TurnItems],
                ProjectionRecordFilter {
                    message_ids: Some(message_ids.collect()),
                    turn_item_types: strings(&["run_interrupt_request"]),
                    turn_item_run_ids: Some(vec![Some(completed_run_id.to_owned())]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        // Only the newest run completing shows the thread moved past the hold; a late or
        // bookkeeping update to an older run, overtaken by a failure or Stop, does not.
        let is_newest = latest_executed_run(&projection.runs)
            .is_some_and(|run| text(run, "id") == Some(completed_run_id));
        if !is_newest || !projection.turn_items.is_empty() || worktree_setup_pending(&projection) {
            return Ok(());
        }
        // A hold waits for a person to review what they queued. Nobody reviews messages from
        // agents, the server or scheduled tasks.
        let is_unattended = |run: &&Value| {
            find(&projection.messages, text(run, "userMessageId")).is_some_and(|message| {
                text(message, "createdBy") != Some("user")
                    || message.get("scheduledTaskId").is_some()
            })
        };
        let now = self.now();
        let events: Vec<Value> = held
            .iter()
            .filter(is_unattended)
            .map(|run| {
                json!({
                    "type": "run.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(run, json!({"queueHeld": false})),
                })
            })
            .collect();
        if events.is_empty() {
            return Ok(());
        }
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(thread_id))
    }
}

#[cfg(test)]
mod tests;

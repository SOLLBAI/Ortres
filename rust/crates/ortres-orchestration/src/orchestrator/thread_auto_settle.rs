use super::prelude::*;

impl Orchestrator {
    /// The `thread.auto-settle` arm of `dispatchOnce`. It rechecks live state; changes and explicit
    /// overrides take precedence over the sweep's snapshot.
    pub(super) async fn dispatch_thread_auto_settle(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if !thread["settledOverride"].is_null()
            || millis(&thread, "updatedAt") > millis(command, "snapshotAt")
        {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} changed before automatic settlement."),
            ));
        }
        // The completion reaction starts or holds the queue just after a run ends; settling first
        // would cancel an automatic wake it was about to start.
        let records = self
            .load_projection_for_command(
                command,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let just_ended = latest_executed_run(&records.runs).is_some_and(|latest| {
            !latest["completedAt"].is_null()
                && (self.services.clock.now() - millis(latest, "completedAt")).abs()
                    < QUEUED_TURN_START_GRACE_MS
        });
        if just_ended
            && records
                .runs
                .iter()
                .any(|run| text(run, "status") == Some("queued"))
        {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} has a queued run that may still start."),
            ));
        }
        let settle = json!({
            "type": "thread.settle",
            "commandId": command["commandId"],
            "threadId": thread_id,
        });
        let settle = spread(
            &settle,
            optional("settledAt", command.get("settledAt").cloned()),
        );
        self.dispatch_thread_mutation(&settle, events, effects)
            .await
    }
}

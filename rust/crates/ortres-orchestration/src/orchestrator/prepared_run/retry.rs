use super::{ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE, prepared_run_state};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunRetry`.
    pub(crate) async fn dispatch_prepared_run_retry(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let projection = self
            .load_prepared_run(command, &["command_execution", "error"])
            .await?;
        let thread = &projection.thread;
        let failure_item = projection.turn_items.iter().find(|item| {
            text(item, "type") == Some("error")
                && text(item, "status") == Some("failed")
                && text(&item["failure"], "code")
                    == Some(ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE)
        });
        let retryable = prepared_run_state(command, &projection)
            .filter(|state| state.run.get("workspacePreparation").is_some())
            .filter(|_| thread["archivedAt"].is_null() && thread["deletedAt"].is_null())
            .zip(failure_item);
        let Some((state, failure_item)) = retryable else {
            return Err(dispatch_error(
                command,
                format!(
                    "Run {} has no failed workspace preparation to retry.",
                    required(command, "runId")
                ),
            ));
        };
        let run_id = &state.run["id"];
        if (projection.runs.iter()).any(|run| run["id"] != *run_id && is_active_run(run)) {
            return Err(dispatch_error(
                command,
                "Another run is active on this thread.",
            ));
        }
        let now = self.now();
        let mut write = |event_type: &str, payload: Value| {
            let event = state.event(command, event_type, &now, payload);
            self.emit(events, command, event);
        };
        write(
            "turn-item.updated",
            spread(
                failure_item,
                json!({"status": "cancelled", "updatedAt": now}),
            ),
        );
        let preparing = json!({
            "status": "running",
            "title": WORKSPACE_PREPARATION_INPUT,
            "completedAt": null,
            "updatedAt": now,
        });
        write(
            "turn-item.updated",
            spread(
                &without_preparation_result(state.preparation_item),
                preparing,
            ),
        );
        let pending = json!({"status": "pending", "completedAt": null});
        write(
            "run-attempt.updated",
            spread(state.attempt, pending.clone()),
        );
        write("node.updated", spread(state.root_node, pending));
        write(
            "run.updated",
            spread(
                state.run,
                json!({"status": "preparing", "completedAt": null}),
            ),
        );
        // Messages held when this preparation failed follow the run again. A hold from a later run
        // (a stop, say) is not this failure's to release.
        let failure_owns_queue =
            latest_executed_run(&projection.runs).is_some_and(|run| run["id"] == *run_id);
        for run in &projection.runs {
            if !failure_owns_queue
                || text(run, "status") != Some("queued")
                || run["queueHeld"] != true
            {
                continue;
            }
            let event = json!({
                "type": "run.updated",
                "threadId": command["threadId"],
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(run, json!({"queueHeld": false})),
            });
            self.emit(events, command, event);
        }
        Ok(())
    }
}

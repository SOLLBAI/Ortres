use super::{ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE, awaited_preparation};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunFail`.
    pub(crate) async fn dispatch_prepared_run_fail(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let projection = self
            .load_prepared_run(command, &["command_execution"])
            .await?;
        let state = awaited_preparation(command, &projection)?;
        let now = self.now();
        let ordinal = self.next_turn_item_ordinal(&projection).await?;
        let mut write = |event_type: &str, payload: Value| {
            let event = state.event(command, event_type, &now, payload);
            self.emit(events, command, event);
        };
        let failed = json!({"status": "failed", "completedAt": now});
        write("run-attempt.updated", spread(state.attempt, failed.clone()));
        write("node.updated", spread(state.root_node, failed.clone()));
        let preparation_result = json!({
            "status": "failed",
            "title": "Workspace preparation failed",
            "output": command["failure"]["message"],
            "exitCode": 1,
            "completedAt": now,
            "updatedAt": now,
        });
        write(
            "turn-item.updated",
            spread(state.preparation_item, preparation_result),
        );
        let run_id = required(state.run, "id");
        let error_item = json!({
            "id": derive::turn_item_from_provider_item(
                required(state.provider_thread, "driver"),
                &format!("workspace-preparation-failure:{run_id}"),
            ),
            "threadId": command["threadId"],
            "runId": run_id,
            "nodeId": state.root_node["id"],
            "providerThreadId": state.provider_thread["id"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "failed",
            "title": "Workspace preparation failed",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "type": "error",
            "failure": spread(
                &command["failure"],
                json!({"code": ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE}),
            ),
        });
        write("turn-item.updated", error_item);
        write("run.updated", spread(state.run, failed));
        Ok(())
    }
}

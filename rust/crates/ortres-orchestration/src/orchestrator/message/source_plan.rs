use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:8001–8036: the active proposed plan that the message carries out. The command has a
    /// `sourcePlanRef`.
    pub(super) async fn read_source_plan(
        &self,
        command: &Value,
        events: &Events,
        projection: &ThreadRecords,
    ) -> Dispatched<Value> {
        let _ = (events, projection);
        Err(unported(command, "dispatchMessage: sourcePlanRef"))
    }

    /// `completeSourcePlan`.
    pub(super) fn complete_source_plan(
        &self,
        command: &Value,
        events: &mut Events,
        source_plan: Option<&Value>,
        occurred_at: &str,
    ) {
        let Some(plan) = source_plan else { return };
        let mut event = json!({"type": "plan.updated", "threadId": plan["threadId"]});
        if !plan["runId"].is_null() {
            event["runId"] = plan["runId"].clone();
        }
        let completed = spread(plan, json!({"status": "completed"}));
        self.emit(
            events,
            command,
            spread(
                &event,
                json!({
                    "nodeId": plan["nodeId"],
                    "occurredAt": occurred_at,
                    "payload": completed,
                }),
            ),
        );
    }
}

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
        let source_plan_ref = &command["sourcePlanRef"];
        let thread_id = required(source_plan_ref, "threadId");
        let plan_id = required(source_plan_ref, "planId");
        let source_plan_projection = self
            .get_projection_with_pending_events(thread_id, events, None)
            .await?;
        let source_plan = self
            .projection_store
            .get_plan(thread_id, plan_id)
            .await
            .map_err(map_dispatch_error(command))?
            .filter(|plan| text(plan, "kind") == Some("proposed_plan"));
        let Some(source_plan) = source_plan else {
            return Err(dispatch_error(
                command,
                format!("Proposed plan {plan_id} does not exist on thread {thread_id}."),
            ));
        };
        if source_plan_projection.thread["projectId"] != projection.thread["projectId"] {
            return Err(dispatch_error(
                command,
                format!("Proposed plan {plan_id} belongs to a different project."),
            ));
        }
        if text(&source_plan, "status") != Some("active") {
            return Err(dispatch_error(
                command,
                format!("Proposed plan {plan_id} is not active."),
            ));
        }
        Ok(source_plan)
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

#[cfg(test)]
mod tests;

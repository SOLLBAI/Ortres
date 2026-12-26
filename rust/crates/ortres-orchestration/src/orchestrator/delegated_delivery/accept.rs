use crate::orchestrator::prelude::*;

/// Answers the parent run whose cohort this delivery belonged to.
pub(crate) struct AcceptDelegatedCompletionDelivery<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub message_id: &'a str,
    pub now: &'a str,
}

impl Orchestrator {
    /// `acceptDelegatedCompletionDelivery`: marks a wake the provider received delivered and
    /// reserves the next one for pending siblings.
    pub(crate) async fn accept_delegated_completion_delivery(
        &self,
        input: AcceptDelegatedCompletionDelivery<'_>,
    ) -> Dispatched<Option<String>> {
        let AcceptDelegatedCompletionDelivery {
            command,
            events,
            projection,
            message_id,
            now,
        } = input;
        let thread = &projection.thread;
        let Some(ownership) = find(&projection.messages, Some(message_id))
            .and_then(|message| message.get("delegatedCompletion"))
        else {
            return Ok(None);
        };
        let Some(parent_run) = find(&projection.runs, text(ownership, "parentRunId")) else {
            return Ok(None);
        };
        let cohort = &parent_run["delegatedCompletion"];
        let delivery = &cohort["delivery"];
        if text(cohort, "disposition") != Some("open")
            || text(delivery, "messageId") != Some(message_id)
            || delivery["generation"] != ownership["generation"]
        {
            return Ok(None);
        }
        let thread_id = required(thread, "id");
        let parent_run_id = required(parent_run, "id");
        let parent_is_live = is_live_run(parent_run);
        let state_of = |task: &Value| {
            text(&task["completionDelivery"], "state")
                .unwrap_or_default()
                .to_owned()
        };
        let accepts_wakes = thread["archivedAt"].is_null() && thread["deletedAt"].is_null();
        let pending_task_ids: Vec<&Value> = projection
            .subagents
            .iter()
            .filter(|task| {
                accepts_wakes
                    && text(task, "origin") == Some("app_owned")
                    && text(task, "runId") == Some(parent_run_id)
                    && state_of(task) == "pending"
                    && is_terminal_delegated_task_status(required(task, "status"))
                    && (!parent_is_live || text(task, "completionWake") == Some("always"))
            })
            .map(|task| &task["id"])
            .collect();
        let generation = number(cohort, "nextGeneration");
        let next_delivery = if pending_task_ids.is_empty() {
            Value::Null
        } else {
            let messages = self
                .projection_store
                .get_message_count(thread_id)
                .await
                .map_err(map_delegated_completion_error)?;
            json!({
                "generation": generation,
                "messageId": self.services.id_allocator.message(thread_id, messages + 1),
                "taskIds": pending_task_ids,
            })
        };
        let accepted_ids = list(delivery, "taskIds");
        for task in &projection.subagents {
            let state = if pending_task_ids.contains(&&task["id"]) {
                "claimed"
            } else if accepted_ids.contains(&task["id"]) && state_of(task) == "claimed" {
                "delivered"
            } else {
                continue;
            };
            let updated = json!({
                "completionDelivery": {"state": state, "observedByRunId": null},
                "updatedAt": now,
            });
            self.emit(
                events,
                command,
                json!({
                    "type": "subagent.updated",
                    "threadId": thread_id,
                    "runId": parent_run_id,
                    "nodeId": task["id"],
                    "driver": task["driver"],
                    "providerInstanceId": task["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(task, updated),
                }),
            );
        }
        let next_cohort = json!({
            "nextGeneration": generation + i64::from(!next_delivery.is_null()),
            "delivery": next_delivery,
        });
        self.emit(
            events,
            command,
            json!({
                "type": "run.updated",
                "threadId": thread_id,
                "runId": parent_run_id,
                "providerInstanceId": parent_run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(
                    parent_run,
                    json!({"delegatedCompletion": spread(cohort, next_cohort)}),
                ),
            }),
        );
        Ok(Some(parent_run_id.to_owned()))
    }
}

#[cfg(test)]
mod tests;

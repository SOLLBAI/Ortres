use super::task_records::{follow_up_owner_run, task_node, task_turn_item};
use crate::orchestrator::prelude::*;
use crate::orchestrator::projection_store::Read;

impl Orchestrator {
    /// `recordSubagentFollowup`: a message that starts a turn of a subagent this app owns gives
    /// its parent a task. `command` is the `message.dispatch` that `events` answer.
    pub(crate) async fn record_subagent_followup(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        if !may_start_subagent_followup(command) {
            return Ok(());
        }
        let message = events
            .iter()
            .rfind(|event| {
                text(event, "type") == Some("message.updated")
                    && event["payload"]["id"] == command["messageId"]
            })
            .map(|event| event["payload"].clone());
        let Some(message) = message.filter(|message| !message["runId"].is_null()) else {
            return Ok(());
        };
        let run_id = &message["runId"];
        // Only new attempts can own tasks; steers join an existing snapshot that cannot settle
        // newly bound tasks.
        let starts_attempt = events.iter().any(|event| match text(event, "type") {
            Some("run.created") => &event["payload"]["id"] == run_id,
            Some("run-attempt.created") => &event["payload"]["runId"] == run_id,
            _ => false,
        });
        if !starts_attempt {
            return Ok(());
        }
        let thread_id = required(command, "threadId");
        let child = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let Some(parent_thread_id) = text(&child["lineage"], "parentThreadId") else {
            return Ok(());
        };
        // A send with no sender thread comes from a client acting for the owner, like a user send.
        let from_another_thread = command.get("notification").is_none()
            && text(command, "createdBy") != Some("user")
            && command.get("usageLimitContinuationOfRunId").is_none()
            && text(command, "senderThreadId").is_some_and(|sender| sender != parent_thread_id);
        if text(&child["lineage"], "relationshipToParent") != Some("subagent")
            || from_another_thread
        {
            return Ok(());
        }
        self.record_followup(command, &child, &message, events)
            .await
    }

    /// The rest of `recordSubagentFollowup`, for the subagent thread `child`.
    async fn record_followup(
        &self,
        command: &Value,
        child: &Value,
        message: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let child_id = required(child, "id");
        let run_id = required(message, "runId");
        let pending = events
            .iter()
            .filter(|event| matches!(text(event, "type"), Some("run.created" | "run.updated")))
            .rfind(|event| event["payload"]["id"] == run_id)
            .map(|event| event["payload"].clone());
        let run = match pending {
            Some(run) => Some(run),
            None => {
                let runs = self
                    .child_runs(child_id)
                    .await
                    .map_err(projection_error(child_id))?;
                find(&runs, Some(run_id)).cloned()
            }
        };
        let Some(run) = run.filter(|run| run.get("delegatedTaskId").is_none()) else {
            return Ok(());
        };
        // A wake continues the latest follow-up while it is open, as it continues the original
        // task.
        let latest_followup_id = match command.get("notification") {
            None => None,
            Some(_) => {
                let runs = self
                    .child_runs(child_id)
                    .await
                    .map_err(map_dispatch_error(command))?;
                runs.iter()
                    .filter(|row| text(row, "id") != Some(run_id))
                    .filter(|row| row.get("delegatedTaskId").is_some())
                    .max_by_key(|row| number(row, "ordinal"))
                    .and_then(|row| text(row, "delegatedTaskId"))
                    .map(str::to_owned)
            }
        };
        let forked_from = &child["forkedFrom"];
        let original_id = text(forked_from, "nodeId")
            .filter(|_| text(forked_from, "type") == Some("node"))
            .map(str::to_owned);
        let parent_thread_id = required(&child["lineage"], "parentThreadId");
        let parent = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Subagents,
                ],
                ProjectionRecordFilter {
                    // Every run `follow_up_owner_run` can pick, so a long parent's history stays
                    // unread.
                    run_statuses: strings(&["preparing", "starting", "running", "waiting"]),
                    include_latest_executed_run: true,
                    subagent_ids: Some(
                        original_id
                            .iter()
                            .chain(&latest_followup_id)
                            .cloned()
                            .collect(),
                    ),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?;
        let task_of_child = |id: Option<&str>| {
            find(&parent.subagents, id).filter(|task| {
                text(task, "origin") == Some("app_owned") && task["childThreadId"] == child["id"]
            })
        };
        let Some(original) = task_of_child(original_id.as_deref()) else {
            return Ok(());
        };
        if original["result"].is_null() {
            return Ok(());
        }
        let now = &message["createdAt"];
        let run_event = |task_id: &Value| {
            json!({
                "type": "run.updated",
                "threadId": child_id,
                "runId": run_id,
                "occurredAt": now,
                "payload": spread(&run, json!({"delegatedTaskId": task_id})),
            })
        };
        let open_followup = task_of_child(latest_followup_id.as_deref())
            .filter(|task| task.get("cancelledRunId").is_none() && task["result"].is_null());
        if let Some(open_followup) = open_followup {
            self.emit(events, command, run_event(&open_followup["id"]));
            return Ok(());
        }
        let Some(owner) = follow_up_owner_run(&parent.runs)? else {
            return Ok(());
        };
        let Some(owner_root_node_id) = text(owner, "rootNodeId") else {
            return Ok(());
        };
        let owner_records = self
            .projection_store
            .get_run_provider_records(parent_thread_id, required(owner, "id"), owner_root_node_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let adapter = self
            .services
            .provider_adapters
            .get(required(&run, "providerInstanceId"))
            .await
            .map_err(map_dispatch_error(command))?;
        let status = match text(&run, "status") {
            Some("queued") if run["queueHeld"] == true => "idle",
            Some("queued") => "pending",
            _ => "running",
        };
        let mut task = spread(
            original,
            json!({
                "createdBy": command["createdBy"],
                "driver": adapter.driver(),
                "id": derive::delegated_task_node(command_id(command)),
                "runId": owner["id"],
                "parentNodeId": owner_root_node_id,
                "providerInstanceId": run["providerInstanceId"],
                "providerThreadId": run["providerThreadId"],
                "model": run["modelSelection"]["model"],
                "modelSelection": run["modelSelection"],
                "prompt": command["text"],
                "title": child["title"],
                "completionWake": "always",
                "completionDelivery": {"state": "pending", "observedByRunId": null},
                "status": status,
                "result": null,
                "startedAt": now,
                "completedAt": null,
                "updatedAt": now,
            }),
        );
        if let Some(task) = task.as_object_mut() {
            for field in ["progress", "cancelledRunId"] {
                task.shift_remove(field);
            }
        }
        let turn_item = task_turn_item(
            command,
            &task,
            owner,
            &owner_records,
            self.next_turn_item_ordinal(&parent).await?,
            required(child, "title"),
        );
        self.emit(events, command, run_event(&task["id"]));
        for (event_type, payload) in [
            ("node.updated", task_node(&task, owner)),
            ("subagent.updated", task.clone()),
            ("turn-item.updated", turn_item),
        ] {
            let event = json!({
                "type": event_type,
                "threadId": parent_thread_id,
                "runId": owner["id"],
                "nodeId": task["id"],
                "occurredAt": now,
                "payload": payload,
            });
            self.emit(events, command, event);
        }
        Ok(())
    }

    async fn child_runs(&self, thread_id: &str) -> Read<Vec<Value>> {
        let filter = ProjectionRecordFilter::default();
        let records = self
            .projection_store
            .get_thread_records(thread_id, &[ProjectionRecordField::Runs], filter)
            .await?;
        Ok(records.runs)
    }
}

#[cfg(test)]
mod tests;

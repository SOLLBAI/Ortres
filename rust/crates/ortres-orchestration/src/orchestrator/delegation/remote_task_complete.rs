use super::remote_stop_owed::remote_task_event;
use crate::orchestrator::delegated_delivery::plan::PlanDelegatedCompletionDelivery;
use crate::orchestrator::delegated_delivery::records::delegated_completion_plan_events;
use crate::orchestrator::helpers::delegated::cancelled_app_owned_task;
use crate::orchestrator::message::records::picked;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskComplete`: the parent half of `finalizeAppOwnedSubagent`, with
    /// the result that the task's thread there ended with.
    pub(crate) async fn dispatch_remote_delegated_task_complete(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let parent_thread_id = required(command, "parentThreadId");
        let task_id = required(command, "taskId");
        let parent = self
            .read_remote_task_parent(parent_thread_id, task_id)
            .await?;
        let task = find(&parent.subagents, Some(task_id))
            .filter(|task| text(task, "origin") == Some("app_owned"));
        let Some((task, remote_child)) =
            task.and_then(|task| Some((task, task.get("remoteChild")?)))
        else {
            return Err(dispatch_error(
                command,
                format!(
                    "Delegated task {task_id} is not a remote task of thread {parent_thread_id}."
                ),
            ));
        };
        let stopped_there = text(command, "stoppedThere");
        if stopped_there == Some("stopped")
            && number(command, "stopCount") != number(remote_child, "stopCount")
        {
            return Ok(());
        }
        // The first result stands; a repeated follower report records nothing, which the
        // dispatcher refuses. A stop there after the result is still recorded, but a run that ended
        // by itself does not settle a stop the task here still owes.
        if !task["result"].is_null() {
            if stopped_there.is_none() {
                // A Stop or cancel here that lost the race to the result still owes its stop.
                return self.emit_remote_stop_owed(command, task, remote_child, events);
            }
            let owes_stop = matches!(text(task, "status"), Some("cancelled" | "interrupted"))
                || remote_child["stoppedThere"] == false;
            if remote_child["stoppedThere"] == true
                || (owes_stop && stopped_there != Some("stopped"))
            {
                return Ok(());
            }
        }
        let remote_child = match stopped_there {
            None => remote_child.clone(),
            Some(_) => spread(remote_child, json!({"stoppedThere": true})),
        };
        let now = &self.now();
        // The parent already knows about its own confirmed cancel. A cancellation on the
        // peer or a warning that the stop didn't reach it still needs to wake the parent.
        let cancelled_here =
            text(command, "status") == Some("cancelled") && stopped_there == Some("stopped");
        let base = if cancelled_here {
            cancelled_app_owned_task(task, now)
        } else {
            task.clone()
        };
        let updated = spread(
            &base,
            json!({"remoteChild": remote_child, "updatedAt": now}),
        );
        if !task["result"].is_null() {
            self.emit(
                events,
                command,
                remote_task_event(command, task, &updated, now),
            );
            return Ok(());
        }
        let result = json!({
            "status": command["status"],
            "result": command["result"],
            "completedAt": now,
        });
        let updated = spread(
            &spread(&updated, result),
            picked(command, &["executedModel"]),
        );
        let plan = self
            .plan_delegated_completion_delivery(PlanDelegatedCompletionDelivery {
                parent_projection: &parent,
                parent_run: find(&parent.runs, text(task, "runId")),
                task,
                updated_task: &updated,
                now,
            })
            .await
            .map_err(map_dispatch_error(command))?;
        self.emit(
            events,
            command,
            remote_task_event(command, task, &plan.task, now),
        );
        for event in delegated_completion_plan_events(
            parent_thread_id,
            &plan,
            required(&parent.thread, "providerInstanceId"),
            now,
        ) {
            self.emit(events, command, event);
        }
        let ended = json!({"status": command["status"], "completedAt": now});
        if let Some(node) = find(&parent.nodes, Some(task_id)) {
            let event = json!({"type": "node.updated", "nodeId": node["id"]});
            let payload = spread(node, ended.clone());
            self.emit(
                events,
                command,
                ended_event(command, task, node, event, payload),
            );
        }
        let item = parent.turn_items.iter().find(|item| {
            text(item, "type") == Some("subagent") && item["subagentId"] == task["id"]
        });
        if let Some(item) = item {
            let node_id = item.get("nodeId").filter(|node_id| !node_id.is_null());
            let event = spread(
                &json!({"type": "turn-item.updated"}),
                optional("nodeId", node_id.cloned()),
            );
            let answered = json!({"result": command["result"], "updatedAt": now});
            let payload = spread(&spread(item, ended), answered);
            self.emit(
                events,
                command,
                ended_event(command, task, item, event, payload),
            );
        }
        Ok(())
    }

    /// What the completion reads: delivery planning needs only this task and the undelivered tasks
    /// of the queued delivery, and the task's own node and turn item are all it updates besides.
    async fn read_remote_task_parent(
        &self,
        parent_thread_id: &str,
        task_id: &str,
    ) -> Dispatched<ThreadRecords> {
        self.projection_store
            .get_thread_records(
                parent_thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Messages,
                    ProjectionRecordField::Subagents,
                    ProjectionRecordField::ProviderTurns,
                    ProjectionRecordField::Nodes,
                    ProjectionRecordField::TurnItems,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["subagent"]),
                    message_roles: strings(&["user"]),
                    omit_settled_subagents: Some(OmitSettledSubagents::Except(vec![
                        task_id.to_owned(),
                    ])),
                    node_ids: strings(&[task_id]),
                    turn_item_node_ids: strings(&[task_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(parent_thread_id))
    }
}

/// `event` for `row`, the node or the turn item of the ended `task`.
fn ended_event(command: &Value, task: &Value, row: &Value, event: Value, payload: Value) -> Value {
    let run_id = row.get("runId").filter(|run_id| !run_id.is_null());
    let event = spread(&event, optional("runId", run_id.cloned()));
    spread(
        &event,
        json!({
            "threadId": command["parentThreadId"],
            "driver": task["driver"],
            "occurredAt": payload["completedAt"],
            "payload": payload,
        }),
    )
}

use crate::orchestrator::delegated_delivery::plan::PlanDelegatedCompletionDelivery;
use crate::orchestrator::delegated_delivery::records::{
    completion_delivery_message, completion_delivery_run, delegated_completion_plan_events,
    is_unobserved_acknowledgement,
};
use crate::orchestrator::prelude::*;

/// The ids of a [`ProjectionRecordFilter`]: none when `id` is null, which reads no row.
fn only(id: Option<&str>) -> Option<Vec<String>> {
    Some(id.map(str::to_owned).into_iter().collect())
}

/// A `subagent.updated` event of the parent thread, without its `id`.
fn task_event(command: &Value, task: &Value, payload: &Value, now: &str) -> Value {
    let mut event = json!({
        "type": "subagent.updated",
        "threadId": command["parentThreadId"],
        "nodeId": task["id"],
        "driver": task["driver"],
        "providerInstanceId": task["providerInstanceId"],
        "occurredAt": now,
        "payload": payload,
    });
    if !task["runId"].is_null() {
        event["runId"] = task["runId"].clone();
    }
    event
}

/// An event about a run of the parent thread, without its `id`.
fn run_event(command: &Value, event_type: &str, run: &Value, payload: Value, now: &str) -> Value {
    let mut event = json!({
        "type": event_type,
        "threadId": command["parentThreadId"],
        "runId": run["id"],
        "providerInstanceId": run["providerInstanceId"],
        "occurredAt": now,
        "payload": payload,
    });
    if !run["rootNodeId"].is_null() {
        event["nodeId"] = run["rootNodeId"].clone();
    }
    event
}

impl Orchestrator {
    /// `dispatchDelegatedTaskCompletionDeliveryResolution`: the parent read a task's result, or
    /// drops it. Answers the parent run whose wake has to be offered again.
    pub(crate) async fn dispatch_delegated_task_completion_delivery_resolution(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        use ProjectionRecordField as Field;
        let task_id = required(command, "taskId");
        let projection = self
            .load_projection_for_command(
                command,
                &[Field::Subagents],
                ProjectionRecordFilter {
                    subagent_ids: strings(&[task_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let task = find(&projection.subagents, Some(task_id))
            .filter(|task| text(task, "origin") == Some("app_owned"));
        let Some(task) = task else {
            return Err(dispatch_error(
                command,
                format!(
                    "Delegated task {task_id} is not an app-owned task of thread {}.",
                    required(command, "parentThreadId")
                ),
            ));
        };
        let acknowledges =
            command_type(command) == "delegated_task.completion-delivery.acknowledge";
        let state = if acknowledges {
            "acknowledged"
        } else {
            "disposed"
        };
        let now = &self.now();
        let parents = self
            .load_projection_for_command(
                command,
                &[Field::Runs],
                ProjectionRecordFilter {
                    run_ids: only(text(task, "runId")),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let parent_run = parents.runs.first();
        // A late wait can arrive after finalization held the result for its still-live spawning
        // run.
        if is_unobserved_acknowledgement(command) {
            return self
                .resolve_unobserved_acknowledgement(
                    command,
                    events,
                    task,
                    parent_run,
                    required(&projection.thread, "providerInstanceId"),
                    now,
                )
                .await;
        }
        // task_status and t3_thread_read use distinct command IDs, so two valid observations can
        // race after their read preflight. Re-emit the existing task row so the second dispatch is
        // a successful idempotent no-op rather than "already acknowledged/disposed" or
        // empty-events.
        let stored_state = text(&task["completionDelivery"], "state");
        if stored_state == Some(state) || (acknowledges && stored_state == Some("disposed")) {
            self.emit(events, command, task_event(command, task, task, now));
            return Ok(None);
        }
        let observed_by_run_id = if acknowledges {
            command["observedByRunId"].clone()
        } else {
            Value::Null
        };
        let updated_task = spread(
            task,
            json!({
                "completionDelivery": {"state": state, "observedByRunId": observed_by_run_id},
                "updatedAt": now,
            }),
        );
        self.emit(
            events,
            command,
            task_event(command, task, &updated_task, now),
        );
        let Some(parent_run) = parent_run else {
            return Ok(None);
        };
        self.take_task_from_wake(command, events, task, parent_run, now)
            .await
    }

    async fn resolve_unobserved_acknowledgement(
        &self,
        command: &Value,
        events: &mut Events,
        task: &Value,
        parent_run: Option<&Value>,
        thread_provider_instance_id: &str,
        now: &str,
    ) -> Dispatched<Option<String>> {
        use ProjectionRecordField as Field;
        if !is_terminal_delegated_task_status(required(task, "status"))
            || text(&task["completionDelivery"], "state") != Some("pending")
            || parent_run.is_some_and(is_live_run)
        {
            return Ok(None);
        }
        let records = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Subagents,
                    Field::Messages,
                    Field::ProviderTurns,
                ],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let plan = self
            .plan_delegated_completion_delivery(PlanDelegatedCompletionDelivery {
                parent_projection: &records,
                parent_run,
                task,
                updated_task: task,
                now,
            })
            .await
            .map_err(map_dispatch_error(command))?;
        if text(&plan.task["completionDelivery"], "state") == Some("pending") {
            return Ok(None);
        }
        self.emit(events, command, task_event(command, task, &plan.task, now));
        for event in delegated_completion_plan_events(
            required(command, "parentThreadId"),
            &plan,
            thread_provider_instance_id,
            now,
        ) {
            self.emit(events, command, event);
        }
        Ok(plan
            .parent_run
            .as_ref()
            .map(|run| required(run, "id").to_owned()))
    }

    /// Takes `task` out of the wake that waits to tell the parent about it. A queued wake without
    /// another task is cancelled.
    async fn take_task_from_wake(
        &self,
        command: &Value,
        events: &mut Events,
        task: &Value,
        parent_run: &Value,
        now: &str,
    ) -> Dispatched<Option<String>> {
        use ProjectionRecordField as Field;
        let cohort = &parent_run["delegatedCompletion"];
        let delivery = &cohort["delivery"];
        let task_ids = list(delivery, "taskIds");
        if !task_ids.contains(&task["id"]) {
            return Ok(None);
        }
        let parent_run_id = required(parent_run, "id");
        let mut wake = self
            .load_projection_for_command(
                command,
                &[Field::Messages],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    message_ids: strings(&[required(delivery, "messageId")]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let wake_run_id =
            completion_delivery_message(&wake, delivery).and_then(|message| text(message, "runId"));
        wake.runs = self
            .load_projection_for_command(
                command,
                &[Field::Runs],
                ProjectionRecordFilter {
                    run_ids: only(wake_run_id),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .runs;
        let remaining_task_ids: Vec<&str> = task_ids
            .iter()
            .filter(|id| **id != task["id"])
            .filter_map(Value::as_str)
            .collect();
        let wake_run = completion_delivery_run(&wake, delivery);
        let queued_run = wake_run.filter(|run| text(run, "status") == Some("queued"));
        let clears_delivery =
            remaining_task_ids.is_empty() && (wake_run.is_none() || queued_run.is_some());
        let next_delivery = if clears_delivery {
            Value::Null
        } else {
            spread(delivery, json!({"taskIds": remaining_task_ids}))
        };
        let next_cohort = spread(cohort, json!({"delivery": next_delivery}));
        self.emit(
            events,
            command,
            run_event(
                command,
                "run.updated",
                parent_run,
                spread(parent_run, json!({"delegatedCompletion": next_cohort})),
                now,
            ),
        );
        let Some(queued_run) = queued_run else {
            return Ok(Some(parent_run_id.to_owned()));
        };
        if remaining_task_ids.is_empty() {
            // Attempts have no id filter; a wake that never started has no attempt to cancel.
            let fields: &[Field] = if queued_run["activeAttemptId"].is_null() {
                &[Field::Nodes]
            } else {
                &[Field::Nodes, Field::Attempts]
            };
            let filter = ProjectionRecordFilter {
                node_ids: only(text(queued_run, "rootNodeId")),
                ..ProjectionRecordFilter::default()
            };
            let records = self
                .load_projection_for_command(command, fields, filter)
                .await?;
            self.emit_queued_run_cancellation(command, events, &records, queued_run, now);
        } else if let Some(message) = completion_delivery_message(&wake, delivery) {
            let remaining = self
                .load_projection_for_command(
                    command,
                    &[Field::Subagents],
                    ProjectionRecordFilter {
                        subagent_ids: strings(&remaining_task_ids),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?;
            let told = json!({
                "text": delegated_completion_wake_detail(
                    &remaining_task_ids,
                    &remaining.subagents,
                ),
                "delegatedCompletion": {
                    "parentRunId": parent_run_id,
                    "generation": delivery["generation"],
                    "taskIds": remaining_task_ids,
                },
                "updatedAt": now,
            });
            self.emit(
                events,
                command,
                run_event(
                    command,
                    "message.updated",
                    queued_run,
                    spread(message, told),
                    now,
                ),
            );
        }
        Ok(Some(parent_run_id.to_owned()))
    }
}

#[cfg(test)]
mod tests;

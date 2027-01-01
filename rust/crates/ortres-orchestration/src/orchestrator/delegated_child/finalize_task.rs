use ortres_provider::provider_core::server_subagent_projection::{
    SUBAGENT_RESULT_TURN_ITEM_TYPES, report_runs_among,
};
use ortres_store::control_reads::contexts::DelegatedChildControlRecords;

use crate::orchestrator::delegated_child::task_runs::{
    awaits_work, delegated_task_runs, run_outcome,
};
use crate::orchestrator::delegated_delivery::records::{
    delegated_completion_plan_events, unobserved,
};
use crate::orchestrator::prelude::*;
use crate::restart_background_note::delegated_task_result_run;

/// The options of `finalizeAppOwnedSubagentTask`.
pub(crate) struct FinalizeAppOwnedSubagentTask<'a> {
    pub settled_continuation_of: Option<&'a str>,
    pub sync_run_id: Option<&'a str>,
    pub task: &'a Value,
    pub result_run: Option<&'a Value>,
}

/// How a run ended, and the status it gives its task.
struct Ending {
    outcome: String,
    status: &'static str,
}

/// The events of the parent's task, its node and its turn item, without their `id`.
fn event_of(scope: &Value, event_type: &str, payload: Value) -> Value {
    spread(scope, json!({"type": event_type, "payload": payload}))
}

fn subagent_item_of<'a>(records: &'a ThreadRecords, task_id: &str) -> Option<&'a Value> {
    records.turn_items.iter().find(|item| {
        text(item, "type") == Some("subagent") && text(item, "subagentId") == Some(task_id)
    })
}

impl Orchestrator {
    /// `finalizeAppOwnedSubagentTask`: records on the parent what one task of this child came to,
    /// and wakes the parent with it.
    ///
    /// Callers must hold the parent thread's dispatch lock: wake-policy updates the same subagent
    /// row with full-row payloads, so unserialized writers clobber policy or terminal status.
    pub(crate) async fn finalize_app_owned_subagent_task(
        &self,
        child_controls: &DelegatedChildControlRecords,
        options: FinalizeAppOwnedSubagentTask<'_>,
    ) -> Dispatched {
        let child = &child_controls.records;
        let task = options.task;
        let task_id = required(task, "id");
        let lineage = &child.thread["lineage"];
        let forked_from = &child.thread["forkedFrom"];
        let (Some("subagent"), Some(parent_thread_id), Some("node")) = (
            text(lineage, "relationshipToParent"),
            text(lineage, "parentThreadId"),
            text(forked_from, "type"),
        ) else {
            return Ok(());
        };
        let is_first_task = text(forked_from, "nodeId") == Some(task_id);
        let task_runs = delegated_task_runs(child, task_id)?;
        let child_run = if task_runs.is_empty() {
            options.result_run.filter(|_| is_first_task)
        } else {
            delegated_task_result_run(&task_runs).and_then(|run| find(&child.runs, Some(&run.id)))
        };
        let Some(child_run) = child_run else {
            return Ok(());
        };
        let outcome = run_outcome(child_run)?;
        let Some(status) = delegated_task_terminal_status(&outcome) else {
            return if child_run.get("delegatedTaskId").is_some()
                && text(child_run, "id") == options.sync_run_id
            {
                self.track_follow_up(parent_thread_id, task, child_run)
                    .await
            } else {
                Ok(())
            };
        };
        // A follow-up ends with the work it awaits, as the original task does.
        if awaits_work(child, &task_runs, task.get("cancelledRunId").is_some())? {
            return Ok(());
        }
        let owned_runs: Vec<Value>;
        let awaited_runs = if task_runs.is_empty() {
            &child.runs
        } else {
            let runs = task_runs
                .iter()
                .filter_map(|run| find(&child.runs, Some(&run.id)));
            owned_runs = runs.cloned().collect();
            &owned_runs
        };
        let awaits_continuation = self
            .child_awaits_restart_continuation(
                awaited_runs,
                child_run,
                options.settled_continuation_of,
            )
            .await
            .map_err(projection_error(required(&child.thread, "id")))?;
        if awaits_continuation {
            return Ok(());
        }
        let ending = Ending { outcome, status };
        self.record_task_result(child_controls, parent_thread_id, task_id, child_run, ending)
            .await
    }

    /// Shows on the parent how far a follow-up is that has not ended.
    async fn track_follow_up(
        &self,
        parent_thread_id: &str,
        task: &Value,
        child_run: &Value,
    ) -> Dispatched {
        let status = match text(child_run, "status") {
            Some("queued") if child_run["queueHeld"] == true => "idle",
            Some("queued") => "pending",
            Some("waiting") => "waiting",
            _ => "running",
        };
        if !task["result"].is_null() || text(task, "status") == Some(status) {
            return Ok(());
        }
        let task_id = required(task, "id");
        let parent = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[
                    ProjectionRecordField::Nodes,
                    ProjectionRecordField::TurnItems,
                ],
                ProjectionRecordFilter {
                    node_ids: strings(&[task_id]),
                    turn_item_node_ids: strings(&[task_id]),
                    turn_item_types: strings(&["subagent"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(parent_thread_id))?;
        let now = self.now();
        let mut scope = json!({
            "threadId": parent_thread_id,
            "nodeId": task_id,
            "providerInstanceId": task["providerInstanceId"],
            "occurredAt": now,
        });
        if !task["runId"].is_null() {
            scope["runId"] = task["runId"].clone();
        }
        let unended = json!({"status": status, "completedAt": null});
        let updated = spread(&unended, json!({"updatedAt": now}));
        let mut events = vec![event_of(
            &scope,
            "subagent.updated",
            spread(task, updated.clone()),
        )];
        if let Some(node) = find(&parent.nodes, Some(task_id)) {
            events.push(event_of(&scope, "node.updated", spread(node, unended)));
        }
        if let Some(item) = subagent_item_of(&parent, task_id) {
            events.push(event_of(&scope, "turn-item.updated", spread(item, updated)));
        }
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(parent_thread_id))
    }

    /// The child as [`subagent_result_for_run`] reads it: its `runs` are those that can hold the
    /// report of `child_run`.
    async fn read_child_result(
        &self,
        child_controls: &DelegatedChildControlRecords,
        child_run: &Value,
        outcome: &str,
    ) -> Dispatched<ThreadRecords> {
        use ProjectionRecordField as Field;
        let child = &child_controls.records;
        let child_thread_id = required(&child.thread, "id");
        // A run queued behind the report can end the task without saying anything.
        let report_from = spread(child_run, json!({"status": outcome}));
        let report_runs = |child: &ThreadRecords| -> Vec<Value> {
            let runs = report_runs_among(&child.runs, &child.messages, &report_from);
            runs.into_iter().cloned().collect()
        };
        let mut runs = report_runs(child);
        if !report_runs_read(
            &child.runs,
            &child.messages,
            child_controls.runs_floor.as_ref(),
            &report_from,
            &runs,
        ) {
            let all = self
                .read_all_delegated_child_controls(child_thread_id)
                .await?;
            runs = report_runs(&all.records);
        }
        let result_runs = || [child_run].into_iter().chain(&runs);
        let result_run_ids: Vec<String> = result_runs()
            .map(|run| required(run, "id").to_owned())
            .collect();
        let attempt_ids = result_runs().filter_map(|run| text(run, "activeAttemptId"));
        let attempt_id = text(child_run, "activeAttemptId");
        let item_types = SUBAGENT_RESULT_TURN_ITEM_TYPES.iter().copied();
        let item_types: Vec<&str> = item_types.chain(["run_interrupt_request"]).collect();
        let read = |fields: &'static [Field], filter| async move {
            self.projection_store
                .get_thread_records(child_thread_id, fields, filter)
                .await
                .map_err(projection_error(child_thread_id))
        };
        let result = read(
            &[
                Field::Messages,
                Field::TurnItems,
                Field::ProviderTurns,
                Field::Attempts,
            ],
            ProjectionRecordFilter {
                message_roles: strings(&["assistant"]),
                message_run_ids: Some(result_run_ids.clone()),
                turn_item_run_ids: Some(result_run_ids.into_iter().map(Some).collect()),
                turn_item_types: strings(&item_types),
                provider_turn_attempt_ids: Some(attempt_ids.map(str::to_owned).collect()),
                attempt_ids: Some(attempt_id.map(str::to_owned).into_iter().collect()),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
        let mut provider_turns = result.provider_turns;
        // A steered run's attempt can point at a provider turn that another attempt started.
        let attempt_turn_id = result
            .attempts
            .first()
            .and_then(|attempt| text(attempt, "providerTurnId"));
        let has_own_turn = provider_turns
            .iter()
            .any(|turn| turn["runAttemptId"] == child_run["activeAttemptId"]);
        if let Some(turn_id) = attempt_turn_id.filter(|_| !has_own_turn) {
            let steered = read(
                &[Field::ProviderTurns],
                ProjectionRecordFilter {
                    provider_turn_ids: strings(&[turn_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
            provider_turns.extend(steered.provider_turns);
        }
        Ok(ThreadRecords {
            runs,
            messages: result.messages,
            turn_items: result.turn_items,
            provider_turns,
            attempts: result.attempts,
            ..child.clone()
        })
    }

    /// The rest of `finalizeAppOwnedSubagentTask`, once the task ended with `child_run`.
    async fn record_task_result(
        &self,
        child_controls: &DelegatedChildControlRecords,
        parent_thread_id: &str,
        task_id: &str,
        child_run: &Value,
        mut ending: Ending,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let child_thread = &child_controls.records.thread;
        let child_thread_id = required(child_thread, "id");
        let child_run_id = required(child_run, "id");
        let child_result = self
            .read_child_result(child_controls, child_run, &ending.outcome)
            .await?;
        // The task's node and turn item share its id.
        let parent_task = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[Field::Subagents, Field::Nodes, Field::TurnItems],
                ProjectionRecordFilter {
                    subagent_ids: strings(&[task_id]),
                    node_ids: strings(&[task_id]),
                    turn_item_node_ids: strings(&[task_id]),
                    turn_item_types: strings(&["subagent"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(parent_thread_id))?;
        let task = find(&parent_task.subagents, Some(task_id)).filter(|task| {
            text(task, "origin") == Some("app_owned")
                && text(task, "childThreadId") == Some(child_thread_id)
        });
        let Some(task) = task else {
            return Ok(());
        };
        // A cancelled task's completed run ends it interrupted, as does one whose provider turn its
        // parent's Stop interrupted to kill background work. Stop's marker on an idle run names no
        // provider turn and interrupted nothing.
        let is_cancelled = text(task, "cancelledRunId") == Some(child_run_id);
        let is_stopped = text(&task["completionDelivery"], "state") == Some("disposed")
            && child_result.turn_items.iter().any(|item| {
                text(item, "runId") == Some(child_run_id)
                    && text(item, "type") == Some("run_interrupt_request")
                    && !item["providerTurnId"].is_null()
            });
        if (is_cancelled || is_stopped) && ending.status == "completed" {
            ending = Ending {
                outcome: "interrupted".to_owned(),
                status: "interrupted",
            };
        }
        // Every result the child sent is among its own transfers, far fewer than the parent's.
        let sent = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[Field::ContextTransfers],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(child_thread_id))?
            .context_transfers;
        let is_first_task = text(&child_thread["forkedFrom"], "nodeId") == Some(task_id);
        let was_sent = sent.iter().any(|transfer| {
            let sent_run_id = transfer["sourcePoint"].get("runId");
            text(transfer, "type") == Some("subagent_result")
                && text(transfer, "sourceThreadId") == Some(child_thread_id)
                && text(transfer, "targetThreadId") == Some(parent_thread_id)
                && match sent_run_id {
                    Some(run_id) => run_id == child_run_id,
                    None => is_first_task,
                }
        });
        if was_sent {
            return Ok(());
        }

        let now = self.now();
        let settled_run = spread(child_run, json!({"status": ending.outcome}));
        let result = subagent_result_for_run(&child_result, &settled_run);
        let DelegatedCompletionPlanRecords {
            parent_projection,
            parent_run,
        } = self
            .read_delegated_completion_plan_records(parent_thread_id, task)
            .await?;
        let mut updated_task = spread(
            task,
            json!({
                "providerThreadId": child_run["providerThreadId"],
                "status": ending.status,
                "result": result["text"],
                "completedAt": now,
                "updatedAt": now,
            }),
        );
        // The cancelling parent gets no wake, and the task records the run it settled from.
        if is_cancelled {
            updated_task["completionDelivery"] = unobserved("disposed");
        }
        let plan = self
            .plan_delegated_completion_delivery(PlanDelegatedCompletionDelivery {
                parent_projection: &parent_projection,
                parent_run: parent_run.as_ref(),
                task,
                updated_task: &updated_task,
                now: &now,
            })
            .await?;
        let transfer_id = self.services.id_allocator.context_transfer(
            child_thread_id,
            parent_thread_id,
            "subagent_result",
        );
        let mut source_point = context_source_point_for_run(&child_result, child_run);
        if !result["turnItemId"].is_null() {
            source_point["turnItemId"] = result["turnItemId"].clone();
        }
        let thread_provider_instance_id = required(&parent_projection.thread, "providerInstanceId");
        let target_provider_instance_id = parent_run
            .as_ref()
            .map_or(thread_provider_instance_id, |run| {
                required(run, "providerInstanceId")
            });
        let transfer = json!({
            "id": transfer_id,
            "type": "subagent_result",
            "sourceThreadId": child_thread_id,
            "targetThreadId": parent_thread_id,
            "sourcePoint": source_point,
            "basePoint": null,
            "sourceProviderInstanceId": child_run["providerInstanceId"],
            "targetProviderInstanceId": target_provider_instance_id,
            "targetRunId": parent_run.as_ref().map(|run| &run["id"]),
            "status": "consumed",
            "resolution": null,
            "createdBy": "system",
            "error": null,
            "createdAt": now,
            "updatedAt": now,
            "consumedAt": now,
        });

        // The scope of a row of the parent: the run and node that it belongs to.
        let scope_of = |run_id: &Value, node_id: &Value| {
            let mut scope = json!({
                "threadId": parent_thread_id,
                "driver": task["driver"],
                "occurredAt": now,
            });
            for (field, id) in [("runId", run_id), ("nodeId", node_id)] {
                if !id.is_null() {
                    scope[field] = id.clone();
                }
            }
            scope
        };
        let mut events = vec![event_of(
            &scope_of(&task["runId"], &task["id"]),
            "subagent.updated",
            plan.task.clone(),
        )];
        events.extend(delegated_completion_plan_events(
            parent_thread_id,
            &plan,
            thread_provider_instance_id,
            &now,
        ));
        if let Some(node) = find(&parent_task.nodes, Some(task_id)) {
            let ended = json!({
                "status": ending.status,
                "providerThreadId": child_run["providerThreadId"],
                "completedAt": now,
            });
            events.push(event_of(
                &scope_of(&node["runId"], &node["id"]),
                "node.updated",
                spread(node, ended),
            ));
        }
        if let Some(item) = subagent_item_of(&parent_task, task_id) {
            let ended = json!({
                "status": ending.status,
                "result": result["text"],
                "completedAt": now,
                "updatedAt": now,
            });
            events.push(event_of(
                &scope_of(&item["runId"], &item["nodeId"]),
                "turn-item.updated",
                spread(item, ended),
            ));
        }
        let mut sent = json!({
            "type": "context-transfer.created",
            "threadId": parent_thread_id,
            "providerInstanceId": child_run["providerInstanceId"],
            "occurredAt": now,
            "payload": transfer,
        });
        if let Some(run) = &parent_run {
            sent["runId"] = run["id"].clone();
        }
        events.push(sent);
        self.write_system_events_with(events, Vec::new(), true)
            .await
            .map_err(projection_error(parent_thread_id))?;
        self.release_finished_delegate_sessions(child_thread_id, child_run_id, task_id)
            .await?;

        if let Some(run) = plan.parent_run.filter(|_| plan.offer) {
            self.offer_delegated_completion_delivery(parent_thread_id, required(&run, "id"), None)
                .await?;
        }
        Ok(())
    }
}

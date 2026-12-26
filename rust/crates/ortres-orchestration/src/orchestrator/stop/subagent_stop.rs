use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::ControlReadError;

use super::cancel_idle_orphans::is_bound_to_child_run;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchSubagentStop`.
    pub(crate) async fn dispatch_subagent_stop(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Subagents,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                ],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let run_id = required(command, "runId");
        let subagent = find(&projection.subagents, text(command, "subagentId"))
            .filter(|subagent| text(subagent, "runId") == Some(run_id));
        if let Some(subagent) = subagent
            && text(subagent, "origin") == Some("app_owned")
            && let Some(child_thread_id) = text(subagent, "childThreadId")
        {
            return self
                .stop_app_owned_task(command, subagent, child_thread_id, events)
                .await;
        }
        let native = subagent.and_then(|subagent| {
            let task = &subagent["nativeTaskRef"];
            let stoppable = text(subagent, "origin") == Some("provider_native")
                && text(subagent, "driver") == Some("claudeAgent")
                && text(task, "strength") == Some("strong");
            Some((subagent, text(task, "nativeId").filter(|_| stoppable)?))
        });
        let Some((subagent, native_task_id)) = native else {
            return Err(dispatch_error(
                command,
                "The requested native subagent cannot be stopped on this run.",
            ));
        };
        if !is_orchestration_v2_work_active(required(subagent, "status")) {
            return Ok(());
        }
        let owner = find(&projection.runs, Some(run_id))
            .and_then(|run| provider_thread_for_run(&projection.provider_threads, run))
            .filter(|thread| {
                thread["driver"] == subagent["driver"]
                    && thread["providerInstanceId"] == subagent["providerInstanceId"]
            });
        let session = owner.and_then(|owner| {
            let turn = projection
                .provider_turns
                .iter()
                .rfind(|turn| turn["providerThreadId"] == owner["id"])?;
            Some((owner, turn, text(owner, "providerSessionId")?))
        });
        let Some((provider_thread, provider_turn, provider_session_id)) = session else {
            return Err(dispatch_error(
                command,
                "The requested native subagent has no owning provider session.",
            ));
        };
        let now = self.now();
        let event = json!({
            "type": "subagent.updated",
            "threadId": command["threadId"],
            "runId": run_id,
            "nodeId": subagent["id"],
            "providerInstanceId": subagent["providerInstanceId"],
            "occurredAt": now,
            "payload": spread(subagent, json!({"updatedAt": now})),
        });
        self.emit(events, command, event);
        let subagent_id = required(subagent, "id");
        effects.push(PendingOrchestrationEffectV2 {
            id: format!("effect:{}:subagent.stop:{subagent_id}", command_id(command)),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id(command).to_owned(),
            request: OrchestrationEffectRequestV2::ProviderTurnInterrupt {
                provider_session_id: provider_session_id.to_owned(),
                provider_thread_id: required(provider_thread, "id").to_owned(),
                provider_turn_id: required(provider_turn, "id").to_owned(),
                subagent: Some(json!({"id": subagent_id, "nativeTaskId": native_task_id})),
            },
            available_at: None,
        });
        Ok(())
    }

    /// User Stop cancels app-owned tasks with no bound child run unless they are the child's
    /// original task, regardless of other child work. Bound runs keep their settlement path because
    /// results may still arrive; the client's next child stop interrupts the run. Ended tasks are
    /// written again so that clients with stale copies see them end.
    async fn stop_app_owned_task(
        &self,
        command: &Value,
        task: &Value,
        child_thread_id: &str,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let child = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[Field::Runs],
                ProjectionRecordFilter::default(),
            )
            .await;
        let child = match child {
            Ok(child) => Some(child),
            Err(ControlReadError::ThreadNotFound(_)) => None,
            Err(cause) => return Err(projection_error(child_thread_id)(cause)),
        };
        let active = is_orchestration_v2_work_active(required(task, "status"));
        if active && child.is_some_and(|child| is_bound_to_child_run(task, &child)) {
            return Ok(());
        }
        let records = self
            .load_projection_for_command(
                command,
                &[Field::Nodes, Field::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["subagent"]),
                    turn_item_run_ids: Some(vec![text(task, "runId").map(str::to_owned)]),
                    omit_settled_leaf_nodes: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let now = self.now();
        let cancelled = active.then(|| cancelled_app_owned_task(task, &now));
        self.write_app_owned_task(WriteAppOwnedTask {
            command,
            events,
            task: cancelled.as_ref().unwrap_or(task),
            nodes: &records.nodes,
            turn_items: &records.turn_items,
            now: &now,
        })
        .await
    }
}

#[cfg(test)]
mod tests;

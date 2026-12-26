use ortres_provider::provider_core::server_subagent_projection::result_of_run::{
    end_orphaned_native_subagent, end_runless_root_turns,
};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::ControlReadError;
use ortres_store::thread_records::records::ProjectionProviderControlTarget;

use super::ACTIVE_STATUSES;
use super::end_native_subagent_trees::dying_native_subagent;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchBackgroundWorkSettle`: what Stop ends once the provider has stopped.
    pub(crate) async fn dispatch_background_work_settle(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let mut projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Attempts,
                    Field::Nodes,
                    Field::Subagents,
                    Field::RuntimeRequests,
                    Field::TurnItems,
                    Field::ProviderThreads,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&[
                        "command_execution",
                        "dynamic_tool",
                        "subagent",
                        "assistant_message",
                        "reasoning",
                    ]),
                    turn_item_statuses: strings(&ACTIVE_STATUSES),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let target = ProjectionProviderControlTarget {
            provider_thread_id: required(command, "providerThreadId").to_owned(),
            provider_turn_id: required(command, "providerTurnId").to_owned(),
            ..ProjectionProviderControlTarget::default()
        };
        let stopped = self
            .projection_store
            .get_provider_control_context(thread_id(command), &target)
            .await
            .map_err(projection_error(thread_id(command)))?;
        if let Some(stopped) = command.get("subagent") {
            return self
                .settle_stopped_subagent(command, stopped, &projection, events)
                .await;
        }
        let Some(provider_turn) = stopped.provider_turn else {
            return Ok(());
        };
        let stopped_run = find(&projection.attempts, text(&provider_turn, "runAttemptId"))
            .and_then(|attempt| find(&projection.runs, text(attempt, "runId")));
        let Some(stopped_run) = stopped_run.cloned() else {
            return Ok(());
        };
        if is_live_run(&stopped_run)
            && stopped_run["activeAttemptId"] != provider_turn["runAttemptId"]
        {
            return Ok(());
        }
        let now = self.now();
        if text(&stopped_run, "status") == Some("running") {
            projection.messages = self
                .projection_store
                .get_thread_records(
                    thread_id(command),
                    &[Field::Messages],
                    ProjectionRecordFilter {
                        message_run_ids: strings(&[required(&stopped_run, "id")]),
                        message_roles: strings(&["assistant"]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await
                .map_err(map_dispatch_error(command))?
                .messages;
            self.settle_interrupted_run(SettleInterruptedRun {
                command,
                projection: &projection,
                provider_turn: &provider_turn,
                events: &mut *events,
                effects,
                now: &now,
            })
            .await?;
        }
        // A new turn may have started since Stop; its work is not this Stop's.
        if (projection.runs.iter()).any(|run| run["id"] != stopped_run["id"] && is_live_run(run)) {
            return Ok(());
        }
        self.settle_background_work(SettleBackgroundWork {
            command,
            events,
            projection: &projection,
            stopped_provider_thread_id: text(command, "providerThreadId"),
            through_run_ordinal: number(&stopped_run, "ordinal"),
            now: &now,
        })
        .await
    }

    /// The part of `dispatchBackgroundWorkSettle` for one native subagent: `stopped` is `{ id,
    /// stoppedAt, outcome }`. One that started since the stop keeps working.
    async fn settle_stopped_subagent(
        &self,
        command: &Value,
        stopped: &Value,
        projection: &ThreadRecords,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let outcome = &stopped["outcome"];
        let subagent = find(&projection.subagents, text(stopped, "id")).filter(|subagent| {
            text(subagent, "origin") == Some("provider_native")
                && is_orchestration_v2_work_active(required(subagent, "status"))
                && (subagent["startedAt"].is_null()
                    || millis(subagent, "startedAt") <= millis(stopped, "stoppedAt"))
        });
        let Some(subagent) = subagent else {
            return Ok(());
        };
        let subagent_id = required(subagent, "id");
        let now = self.now();
        let status = required(outcome, "status");
        let completed_at = text(outcome, "completedAt");
        let allocate_event_id = || Ok::<_, OrchestratorError>(self.allocate_event_id(command));
        let dying = dying_native_subagent(projection, &json!({"subagentId": subagent_id}));
        let ended = end_orphaned_native_subagent(
            &dying["projection"],
            subagent_id,
            status,
            completed_at,
            outcome.get("result").map(Value::as_str),
            &now,
            events,
            allocate_event_id,
        )?;
        events.extend(ended);
        let Some(child_thread_id) = text(subagent, "childThreadId") else {
            return Ok(());
        };
        let child = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[Field::Nodes, Field::ProviderTurns, Field::TurnItems],
                ProjectionRecordFilter {
                    turn_item_run_ids: Some(vec![None]),
                    turn_item_statuses: strings(&ACTIVE_STATUSES),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await;
        let child = match child {
            Ok(child) => child,
            Err(ControlReadError::ThreadNotFound(_)) => return Ok(()),
            Err(cause) => return Err(map_dispatch_error(command)(cause)),
        };
        let ended = end_runless_root_turns(
            child_thread_id,
            required(subagent, "providerInstanceId"),
            &projection_value(&child),
            status,
            completed_at,
            &now,
            events,
            allocate_event_id,
        )?;
        events.extend(ended);
        Ok(())
    }
}

#[cfg(test)]
mod tests;

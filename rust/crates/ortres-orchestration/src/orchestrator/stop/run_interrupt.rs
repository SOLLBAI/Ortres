use super::other_provider_interrupts::provider_turn_interrupt;
use super::{ACTIVE_STATUSES, has_pending_background_work, interrupt_request_item, run_event};
use crate::command_policy::ensure_queued_messages::ensure_interrupt;
use crate::orchestrator::prelude::*;

/// The run that a `run.interrupt` stops, with its records.
#[derive(Clone, Copy)]
pub(super) struct Interrupting<'a> {
    pub command: &'a Value,
    pub projection: &'a ThreadRecords,
    pub run: &'a Value,
    pub root_node: &'a Value,
    pub provider_thread: &'a Value,
    pub now: &'a str,
}

impl Orchestrator {
    /// `dispatchRunInterrupt`.
    pub(crate) async fn dispatch_run_interrupt(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        use ProjectionRecordField as Field;
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Nodes,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                    Field::Messages,
                    Field::Attempts,
                    Field::TurnItems,
                    Field::Subagents,
                    Field::RuntimeRequests,
                ],
                // Thread-wide, like the Waiting strip: a settled thread's background work can
                // belong to an earlier run than the one Stop targets.
                ProjectionRecordFilter {
                    turn_item_types: strings(&[
                        "command_execution",
                        "dynamic_tool",
                        "subagent",
                        "assistant_message",
                        "reasoning",
                    ]),
                    turn_item_statuses: strings(&ACTIVE_STATUSES),
                    // Stop reads root nodes and ends open ones; a settled leaf has nothing left to
                    // end.
                    omit_settled_leaf_nodes: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let not_interruptible = || {
            let run_id = required(command, "runId");
            dispatch_error(command, format!("Run {run_id} is not interruptible."))
        };
        let run = find(&projection.runs, text(command, "runId")).ok_or_else(not_interruptible)?;
        let root_node =
            find(&projection.nodes, text(run, "rootNodeId")).ok_or_else(not_interruptible)?;
        let provider_thread = provider_thread_for_run(&projection.provider_threads, run)
            .ok_or_else(not_interruptible)?;
        let provider_thread_id = required(provider_thread, "id");
        let latest_run =
            (projection.runs.iter()).rfind(|run| text(run, "status") != Some("queued"));
        let has_background_work = latest_run.is_some_and(|latest| latest["id"] == run["id"])
            && has_pending_background_work(&projection, latest_run);
        let is_running = |record: &Value| text(record, "status") == Some("running");
        // A failed start has no provider turn. Background work still belongs to the provider
        // thread, so Stop reaches its latest accepted turn.
        let provider_turn = (projection.provider_turns.iter())
            .rfind(|turn| {
                turn["runAttemptId"] == run["activeAttemptId"]
                    && (is_running(run) || is_running(turn) || has_background_work)
            })
            .or_else(|| {
                (projection.provider_turns.iter()).rfind(|turn| {
                    has_background_work
                        && text(turn, "providerThreadId") == Some(provider_thread_id)
                })
            });
        let now = self.now();
        let now = now.as_str();
        let interrupting = Interrupting {
            command,
            projection: &projection,
            run,
            root_node,
            provider_thread,
            now,
        };
        let request_item = interrupt_request_item(
            command,
            run,
            provider_turn.and_then(|turn| text(turn, "id")),
            self.next_turn_item_ordinal(&projection).await?,
            now,
        );
        let mut other_provider_interrupts = if has_background_work || command["holdQueue"] == true {
            self.other_provider_interrupts(command, &projection, provider_thread_id)
                .await
        } else {
            Vec::new()
        };
        let Some(provider_turn) = provider_turn else {
            if !is_live_run(run) {
                return Err(not_interruptible());
            }
            return self
                .interrupt_before_start(
                    &interrupting,
                    request_item,
                    other_provider_interrupts,
                    events,
                    effects,
                )
                .await;
        };
        let mut session = None;
        if let Some(session_id) = text(provider_thread, "providerSessionId") {
            let found = self.services.provider_sessions.get(session_id).await;
            let found = found.map_err(|cause| OrchestratorError::ProviderAdapter {
                command_id: command_id(command).to_owned(),
                provider_instance_id: required(run, "providerInstanceId").to_owned(),
                cause: Some(cause),
            })?;
            session = found.map(|found| (session_id, found));
        }
        let requested = run_event(command, run, "turn-item.updated", now, request_item);
        let Some((session_id, session)) = session else {
            self.emit(events, command, requested);
            self.stop_remaining_work(&interrupting, events).await?;
            self.settle_interrupted_run(SettleInterruptedRun {
                command,
                projection: &projection,
                provider_turn,
                events: &mut *events,
                effects: &mut *effects,
                now,
            })
            .await?;
            self.settle_background_work(SettleBackgroundWork {
                command,
                events: &mut *events,
                projection: &projection,
                stopped_provider_thread_id: Some(provider_thread_id),
                through_run_ordinal: number(run, "ordinal"),
                now,
            })
            .await?;
            effects.append(&mut other_provider_interrupts);
            return Ok(None);
        };
        ensure_interrupt(
            command_id(command),
            thread_id(command),
            required(run, "providerInstanceId"),
            &policy_capabilities(&session.provider_session()["capabilities"]),
        )
        .map_err(map_dispatch_error(command))?;
        self.emit(events, command, requested);
        self.stop_remaining_work(&interrupting, events).await?;
        effects.push(provider_turn_interrupt(
            command,
            session_id,
            provider_thread_id,
            required(provider_turn, "id"),
        ));
        effects.append(&mut other_provider_interrupts);
        Ok(None)
    }

    /// `stopRemainingWork`.
    pub(super) async fn stop_remaining_work(
        &self,
        interrupting: &Interrupting<'_>,
        events: &mut Events,
    ) -> Dispatched {
        let Interrupting {
            command,
            projection,
            run,
            now,
            ..
        } = *interrupting;
        let run_id = required(run, "id");
        let completion = find(&projection.messages, text(run, "userMessageId"))
            .and_then(|message| message.get("delegatedCompletion"));
        let completion_cohort_run_id = completion
            .and_then(|completion| text(completion, "parentRunId"))
            .unwrap_or(run_id);
        if command["holdQueue"] == true {
            return self
                .hold_stopped_thread(HoldStoppedThread {
                    command,
                    events,
                    projection,
                    cohort_run_ids: &[completion_cohort_run_id.to_owned()],
                    now,
                })
                .await;
        }
        let mut parent_run_ids = vec![completion_cohort_run_id];
        if completion_cohort_run_id != run_id {
            parent_run_ids.push(run_id);
        }
        for parent_run_id in parent_run_ids {
            let current = self
                .get_projection_with_pending_events(thread_id(command), events, None)
                .await?;
            self.dispose_delegated_completion_cohort(DisposeDelegatedCompletionCohort {
                command,
                events: &mut *events,
                projection: &current,
                parent_run_id,
                disposition: "stopped",
                now,
                cancel_queued_delivery: true,
                interrupted_wake_task_ids: completion
                    .filter(|_| parent_run_id != run_id)
                    .map(|completion| list(completion, "taskIds")),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

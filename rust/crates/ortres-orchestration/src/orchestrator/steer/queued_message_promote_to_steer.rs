use ortres_shared::composer_trigger::is_slash_command;

use super::queued_run_reorder::is_automatic_delivery;
use crate::command_policy::ensure_queued_messages::decide_steering_execution;
use crate::command_policy::{
    GoalCommandType, OrchestrationV2GoalCommand, OrchestrationV2ProviderGoalStatus,
    goal_command_stops_active_run,
};
use crate::orchestrator::prelude::*;

/// `goalCommandStopsActiveRun(goalCommand, goal?.status ?? null)`.
fn stops_active_run(goal_command: &Value, goal: &Value) -> bool {
    let type_ = match required(goal_command, "type") {
        "set" => GoalCommandType::Set,
        "resume" => GoalCommandType::Resume,
        "clear" => GoalCommandType::Clear,
        "pause" => GoalCommandType::Pause,
        _ => GoalCommandType::Show,
    };
    let is_active = text(goal, "status") == Some("active");
    goal_command_stops_active_run(
        &OrchestrationV2GoalCommand { type_ },
        is_active.then_some(OrchestrationV2ProviderGoalStatus::Active),
    )
}

/// Whether the run has no turn that takes input yet.
fn waits_for_its_turn(projection: &ThreadRecords, run: &Value) -> bool {
    match text(run, "status") {
        Some("preparing" | "starting") => true,
        Some("running") => !projection.provider_turns.iter().any(|turn| {
            turn["runAttemptId"] == run["activeAttemptId"]
                && text(turn, "status") == Some("running")
        }),
        _ => false,
    }
}

impl Orchestrator {
    /// `dispatchQueuedMessagePromoteToSteer`.
    pub(crate) async fn dispatch_queued_message_promote_to_steer(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Nodes,
                    Field::Attempts,
                    Field::Messages,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                    Field::ProviderSessions,
                    Field::TurnItems,
                    Field::RuntimeRequests,
                    Field::Subagents,
                ],
                // User messages measure a restart's model switch. Steering reads root and live
                // nodes only.
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    message_roles: strings(&["user"]),
                    omit_settled_leaf_nodes: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let thread = &projection.thread;
        if !thread["archivedAt"].is_null() || !thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is not active."),
            ));
        }
        let queued_run_id = required(command, "queuedRunId");
        let queued_run = find(&projection.runs, Some(queued_run_id))
            .filter(|run| text(run, "status") == Some("queued"));
        let Some(queued_run) = queued_run else {
            return Err(dispatch_error(
                command,
                format!("Queued run {queued_run_id} is not queued."),
            ));
        };
        let (Some(queued_root_node), Some(queued_attempt), Some(queued_message)) = (
            find(&projection.nodes, text(queued_run, "rootNodeId")),
            find(&projection.attempts, text(queued_run, "activeAttemptId")),
            find(&projection.messages, text(queued_run, "userMessageId")),
        ) else {
            return Err(dispatch_error(
                command,
                format!("Queued run {queued_run_id} is missing message or execution state."),
            ));
        };
        if is_automatic_delivery(queued_message) {
            return Err(dispatch_error(
                command,
                "Automatic completion deliveries cannot be promoted to Steer.",
            ));
        }

        let now = self.now();
        let event = |event_type: &str, payload: Value| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": queued_run_id,
                "nodeId": queued_root_node["id"],
                "providerInstanceId": queued_run["providerInstanceId"],
                "occurredAt": now,
                "payload": payload,
            })
        };
        let updated_run = |changes: Value| event("run.updated", spread(queued_run, changes));
        // A scheduled delivery steers on the thread's current pick, so /goal must suit that
        // provider.
        let model_selection = queued_run_model_selection(&projection, queued_run);
        let instance_id = required(model_selection, "instanceId");
        let goal_command = match parse_goal_command(queued_message) {
            None => None,
            Some(goal_command) => {
                let driver = self.goal_driver_for(command, instance_id).await?;
                driver.map(|_| goal_command)
            }
        };
        let target = find(&projection.runs, text(command, "targetRunId"));
        let target_message =
            target.and_then(|target| find(&projection.messages, text(target, "userMessageId")));
        // A compacting turn cannot take steering input, so steering skips the compaction instead.
        if let Some(target) = target
            && target_message.is_some_and(is_compaction_command_message)
        {
            if goal_command.is_some() {
                self.ensure_goal_command_supported(command, queued_message, instance_id)
                    .await?;
            }
            self.emit(events, command, updated_run(json!({"queuePosition": 1})));
            let target_run_id = required(target, "id");
            let stops = is_live_run(target)
                && !self
                    .stop_reached_run(command, thread_id, target_run_id)
                    .await?;
            return self
                .stop_run_for_queued_command(StopRunForQueuedCommand {
                    command,
                    events,
                    effects,
                    projection: &projection,
                    queued_run_id,
                    target_run_id: stops.then_some(target_run_id),
                    reason: "Skipped compaction to send a queued message",
                    now: &now,
                })
                .await;
        }
        // Skipping compaction starts the message as its own turn; steering would join the current
        // one.
        if queued_run["freshContext"] == true {
            return Err(dispatch_error(
                command,
                "A message that starts a fresh session can't steer the current turn.",
            ));
        }
        // Steering joins a turn that was not asked for this message's result, so it would be lost.
        if queued_run.get("outputSchema").is_some() {
            return Err(dispatch_error(
                command,
                "A message that asks for a result can't steer the current turn.",
            ));
        }
        // A steered command replaces the turn's task, so promoting one only moves it first.
        let is_command = list(queued_message, "attachments").is_empty()
            && is_slash_command(required(queued_message, "text"));
        if goal_command.is_some() || is_command {
            if goal_command.is_some() {
                self.ensure_goal_command_supported(command, queued_message, instance_id)
                    .await?;
            }
            self.emit(events, command, updated_run(json!({"queuePosition": 1})));
            let mut stops = None;
            if let (Some(goal_command), Some(target)) = (&goal_command, target) {
                let provider_thread = provider_thread_for_run(&projection.provider_threads, target);
                let goal = provider_thread.map_or(&Value::Null, |thread| &thread["goal"]);
                let target_run_id = required(target, "id");
                if is_live_run(target)
                    && stops_active_run(goal_command, goal)
                    && !target_message.is_some_and(is_native_maintenance_command)
                    && !self
                        .stop_reached_run(command, thread_id, target_run_id)
                        .await?
                {
                    stops = Some(target_run_id);
                }
            }
            return self
                .stop_run_for_queued_command(StopRunForQueuedCommand {
                    command,
                    events,
                    effects,
                    projection: &projection,
                    queued_run_id,
                    target_run_id: stops,
                    reason: "Stopped to apply /goal",
                    now: &now,
                })
                .await;
        }
        if let Some(target) = target
            && waits_for_its_turn(&projection, target)
            && !self
                .stop_reached_run(command, thread_id, required(target, "id"))
                .await?
        {
            self.ensure_parked_steer(command, queued_message, target)
                .await?;
            let parked = json!({"steerWhenReadyRunId": target["id"]});
            self.emit(events, command, updated_run(parked));
            return Ok(None);
        }
        let cancelled = json!({"status": "cancelled", "completedAt": now});
        let left_queue = json!({"status": "cancelled", "queuePosition": null, "completedAt": now});
        let attempt = spread(queued_attempt, cancelled.clone());
        let node = spread(queued_root_node, cancelled);
        self.emit(events, command, updated_run(left_queue));
        self.emit(events, command, event("run-attempt.updated", attempt));
        self.emit(events, command, event("node.updated", node));
        self.dispatch_steer_into_run(SteerIntoRun {
            command,
            events,
            effects,
            projection: &projection,
            model_selection,
            target_run_id: required(command, "targetRunId"),
            message_id: required(queued_message, "id"),
            text: required(queued_message, "text"),
            attachments: list(queued_message, "attachments"),
            context: queued_message.get("context"),
            created_by: required(queued_message, "createdBy"),
            creation_source: required(queued_message, "creationSource"),
            scheduled_task_id: text(queued_message, "scheduledTaskId"),
            sender_thread_id: text(queued_message, "senderThreadId"),
            linked_sender: queued_message.get("linkedSender"),
            idle_compaction: queued_message.get("idleCompaction"),
            delegated_completion: None,
            notification: None,
            force_restart: false,
        })
        .await?;
        Ok(None)
    }

    /// Refuses to park `message` until the turn of `target` runs when it could not steer it then.
    async fn ensure_parked_steer(
        &self,
        command: &Value,
        message: &Value,
        target: &Value,
    ) -> Dispatched {
        if self.limit_forbids_parked_steer() {
            return Err(dispatch_error(
                command,
                "The current turn is not running yet. Try again once it is.",
            ));
        }
        self.ensure_steering_message(command, message)?;
        let provider_instance_id = required(target, "providerInstanceId");
        let adapter = self
            .services
            .provider_adapters
            .get(provider_instance_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(map_dispatch_error(command))?;
        decide_steering_execution(
            command_id(command),
            required(command, "threadId"),
            provider_instance_id,
            &policy_capabilities(&capabilities),
            false,
        )
        .map_err(map_dispatch_error(command))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;

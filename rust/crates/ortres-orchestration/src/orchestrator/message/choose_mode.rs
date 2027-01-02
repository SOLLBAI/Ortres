use crate::command_policy::{
    MessageDispatchInput, MessageDispatchMode, resolve_message_dispatch,
    resolve_message_dispatch_intent,
};
use crate::notification_mailbox::is_buffered_provider_notification;
use crate::orchestrator::message::{ChosenDispatch, DispatchMode};
use crate::orchestrator::prelude::*;

impl DispatchMode {
    fn requested(command: &Value) -> Self {
        let mode = &command["dispatchMode"];
        let target_run_id = || required(mode, "targetRunId").to_owned();
        match text(mode, "type") {
            Some("steer_active") => Self::SteerActive {
                target_run_id: target_run_id(),
            },
            Some("restart_active") => Self::RestartActive {
                target_run_id: target_run_id(),
            },
            Some("queue_after_active") => Self::QueueAfterActive,
            Some("defer_start") => Self::DeferStart {
                workspace_strategy: mode.get("workspaceStrategy").cloned(),
            },
            _ => Self::StartImmediately,
        }
    }

    /// `resolveMessageDispatch`, or `resolveMessageDispatchIntent` for a goal command.
    fn resolve(command: &Value, projection: &ThreadRecords, is_goal: bool) -> Dispatched<Self> {
        let requested = Self::requested(command);
        let delivery_intent = text(command, "deliveryIntent");
        let dispatch_mode = match requested.clone() {
            Self::DeferStart { .. } if delivery_intent.is_none() => return Ok(requested),
            // A delivery intent replaces the requested mode.
            Self::StartImmediately | Self::DeferStart { .. } => {
                MessageDispatchMode::StartImmediately
            }
            Self::SteerActive { target_run_id } => {
                MessageDispatchMode::SteerActive { target_run_id }
            }
            Self::RestartActive { target_run_id } => {
                MessageDispatchMode::RestartActive { target_run_id }
            }
            Self::QueueAfterActive => MessageDispatchMode::QueueAfterActive,
        };
        let projection = policy_projection(projection)?;
        let resolved = if is_goal {
            resolve_message_dispatch_intent(&projection, dispatch_mode, delivery_intent)
        } else {
            resolve_message_dispatch(
                &projection,
                &MessageDispatchInput {
                    dispatch_mode,
                    delivery_intent: delivery_intent.map(str::to_owned),
                    text: required(command, "text").to_owned(),
                    attachments: policy_attachments(command),
                },
            )
        };
        Ok(match resolved {
            MessageDispatchMode::StartImmediately => Self::StartImmediately,
            MessageDispatchMode::SteerActive { target_run_id } => {
                Self::SteerActive { target_run_id }
            }
            MessageDispatchMode::RestartActive { target_run_id } => {
                Self::RestartActive { target_run_id }
            }
            MessageDispatchMode::QueueAfterActive => Self::QueueAfterActive,
        })
    }
}

impl Orchestrator {
    /// O:7528–8174: how the message joins the thread. `None` when it was steered into a run, which
    /// ends the command.
    pub(super) async fn choose_message_mode(
        &self,
        command: &Value,
        projection: ThreadRecords,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<ChosenDispatch>> {
        // A run the thread queues for itself continues the task of the run that sent it.
        let restarts = text(command, "restartContinuationOfRunId");
        let continued_task_id = projection
            .runs
            .iter()
            .find(|run| match restarts {
                None => command["senderThreadId"] == command["threadId"] && is_active_run(run),
                Some(run_id) => text(run, "id") == Some(run_id),
            })
            .and_then(|run| run.get("delegatedTaskId"))
            .cloned();
        let projection = self.awaken_thread(command, projection, events);
        let projection = self
            .seed_thread_title(command, projection, events, effects)
            .await?;
        let mut model_selection = command
            .get("modelSelection")
            .unwrap_or(&projection.thread["modelSelection"])
            .clone();
        // Native goal commands must not steer an existing turn.
        let goal_command = match parse_goal_command(command) {
            Some(goal_command)
                if self
                    .goal_driver_for(command, required(&model_selection, "instanceId"))
                    .await?
                    .is_some() =>
            {
                Some(goal_command)
            }
            _ => None,
        };
        // A goal command keeps the run it was sent at; the goal handling below queues it.
        let mut dispatch_mode =
            DispatchMode::resolve(command, &projection, goal_command.is_some())?;
        if dispatch_mode.target_run_id().is_some() {
            dispatch_mode = self
                .settle_steer_target(command, &projection, dispatch_mode)
                .await?;
        }
        let fresh_context = command["freshContext"] == true;
        let output_schema = self.message_output_schema(command, &projection)?;
        // A result is asked of one whole turn, so a send that declares one never joins a running
        // turn.
        if (fresh_context || command.get("outputSchema").is_some())
            && dispatch_mode.target_run_id().is_some()
        {
            dispatch_mode = DispatchMode::QueueAfterActive;
        }
        let mut queued_run_stop = None;
        if let Some(goal_command) = &goal_command {
            dispatch_mode = self
                .choose_goal_mode(
                    command,
                    goal_command,
                    &projection,
                    dispatch_mode,
                    &mut queued_run_stop,
                )
                .await?;
        }
        if command.get("notification").is_some()
            && (text(command, "createdBy") != Some("agent")
                || !matches!(text(command, "creationSource"), Some("server" | "provider"))
                || !(dispatch_mode == DispatchMode::QueueAfterActive
                    || (restarts.is_some() && dispatch_mode == DispatchMode::StartImmediately)))
        {
            return Err(dispatch_error(
                command,
                "Notifications must be server- or provider-created queued messages.",
            ));
        }
        let delegated_completion = command
            .get("delegatedCompletion")
            .map(|_| self.message_delegated_completion(command, &projection, &dispatch_mode))
            .transpose()?;
        if dispatch_mode.target_run_id().is_some() {
            dispatch_mode = self
                .wait_for_turn(command, &projection, dispatch_mode, &mut queued_run_stop)
                .await?;
        }
        if delegated_completion.is_some() || command.get("notification").is_some() {
            dispatch_mode = self
                .steer_notice(
                    command,
                    &projection,
                    delegated_completion.as_ref(),
                    dispatch_mode,
                )
                .await?;
        }
        let resumes = command.get("manualContinuationOfRunId").is_some();
        let notification = if resumes {
            Some(json!({
                "source": {"kind": "system"},
                "outcome": "updated",
                "summary": "Resumed thread",
            }))
        } else {
            command.get("notification").cloned()
        };
        let dispatch_text = match &delegated_completion {
            _ if resumes => String::new(),
            None => required(command, "text").to_owned(),
            Some(completion) => {
                let task_ids: Vec<&str> = list(completion, "taskIds")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                delegated_completion_wake_detail(&task_ids, &projection.subagents)
            }
        };
        let source_plan = match command.get("sourcePlanRef") {
            None => None,
            Some(_) => Some(self.read_source_plan(command, events, &projection).await?),
        };
        let mut steer_when_ready_run_id = None;
        if matches!(dispatch_mode, DispatchMode::SteerActive { .. }) {
            dispatch_mode = self
                .park_steer(
                    command,
                    &projection,
                    dispatch_mode,
                    &mut steer_when_ready_run_id,
                )
                .await?;
        }
        if let Some(target_run_id) = dispatch_mode.target_run_id() {
            self.ensure_goal_command_supported(
                command,
                command,
                required(&model_selection, "instanceId"),
            )
            .await?;
            let target = find(&projection.runs, Some(target_run_id));
            let selection = target
                .filter(|_| delegated_completion.is_some() || notification.is_some())
                .map_or(&model_selection, |run| &run["modelSelection"]);
            self.dispatch_steer_into_run(SteerIntoRun {
                command,
                events,
                effects,
                projection: &projection,
                model_selection: selection,
                target_run_id,
                message_id: required(command, "messageId"),
                text: &dispatch_text,
                attachments: list(command, "attachments"),
                context: command.get("context"),
                created_by: required(command, "createdBy"),
                creation_source: required(command, "creationSource"),
                scheduled_task_id: text(command, "scheduledTaskId"),
                sender_thread_id: text(command, "senderThreadId"),
                linked_sender: command.get("linkedSender"),
                idle_compaction: command.get("idleCompaction"),
                delegated_completion: delegated_completion.as_ref(),
                notification: notification.as_ref(),
                force_restart: matches!(dispatch_mode, DispatchMode::RestartActive { .. }),
            })
            .await?;
            return Ok(None);
        }

        let incoming_message = spread(
            command,
            optional("delegatedCompletion", delegated_completion.clone()),
        );
        let active_provider_thread =
            dispatch_provider_thread(&projection, &incoming_message, fresh_context).cloned();
        let active_run = projection.runs.iter().find(|run| is_active_run(run));
        // Messages after failed or stopped worktree setup must wait for a worktree, rather than
        // start in the project checkout.
        let worktree_missing_run = latest_executed_run(&projection.runs).filter(|latest| {
            active_run.is_none()
                && matches!(
                    dispatch_mode,
                    DispatchMode::QueueAfterActive | DispatchMode::StartImmediately
                )
                && matches!(text(latest, "status"), Some("failed" | "interrupted"))
                && latest["startedAt"].is_null()
                && text(&latest["workspacePreparation"], "type") == Some("worktree")
                && projection.thread["worktreePath"].is_null()
        });
        // A steer whose run already ended still keeps its place in the queue.
        let steer_follow_up_source = text(command, "steerFollowUpOfRunId")
            .and_then(|run_id| find(&projection.runs, Some(run_id)));
        // Client messages resume held queues; server continuations and scheduled tasks do not.
        // Provider failure or usage limits re-hold the queue.
        let worktree_setup_unresolved = worktree_setup_pending(&projection);
        let sent_by_user_from_client = command.get("steerFollowUpOfRunId").is_none()
            && text(command, "createdBy") == Some("user")
            && matches!(text(command, "creationSource"), Some("web" | "mobile"))
            && command.get("scheduledTaskId").is_none();
        let held_runs_to_release: Vec<Value> =
            if sent_by_user_from_client && !worktree_setup_unresolved {
                projection
                    .runs
                    .iter()
                    .filter(|run| text(run, "status") == Some("queued") && run["queueHeld"] == true)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
        // An idle thread's first held message starts after a send releases the queue; the send
        // itself waits behind the held messages. Resuming a run goes ahead of them.
        let released_oldest_run =
            held_runs_to_release
                .iter()
                .filter(|_| !resumes)
                .min_by_key(|run| {
                    run["queuePosition"]
                        .as_i64()
                        .unwrap_or_else(|| number(run, "ordinal"))
                });
        // Every mode that is left starts or queues a run.
        let queue_behind_run = active_run
            .or(worktree_missing_run)
            .or(steer_follow_up_source)
            .or(released_oldest_run);
        let should_queue = queue_behind_run.is_some();
        // An explicit pick queued ahead reaches the thread only when its run starts. A goal or
        // restart command that stops the active run goes first, so nothing queued applies before
        // it. Buffered provider wakes drain output their own provider already produced.
        let follows_queue_tail = should_queue
            && command.get("modelSelection").is_none()
            && !follows_current_conversation(Some(&incoming_message))
            && !is_buffered_provider_notification(&notification_mailbox_message(&incoming_message));
        // A message that names no model runs on the thread's pick when it starts, not a copy from
        // now.
        let follows_thread_selection = command.get("modelSelection").is_none()
            && (command.get("scheduledTaskId").is_some() || follows_queue_tail);
        // A steer whose run ended keeps the thread's selection, as it did before it queued.
        let keeps_selection =
            queue_behind_run.map(|run| &run["id"]) == steer_follow_up_source.map(|run| &run["id"]);
        if follows_queue_tail
            && !keeps_selection
            && steer_when_ready_run_id.is_none()
            && queued_run_stop.is_none()
        {
            model_selection = queue_tail_model_selection(&projection)?.clone();
        }
        self.ensure_goal_command_supported(
            command,
            command,
            required(&model_selection, "instanceId"),
        )
        .await?;
        let released_at = self.now();
        for held in &held_runs_to_release {
            self.emit(
                events,
                command,
                json!({
                    "type": "run.updated",
                    "threadId": command["threadId"],
                    "runId": held["id"],
                    "providerInstanceId": held["providerInstanceId"],
                    "occurredAt": released_at,
                    "payload": spread(held, json!({"queueHeld": false})),
                }),
            );
        }
        let pending_merge_back_transfers = pending_merge_back_transfers_for_thread(&projection)
            .into_iter()
            .cloned()
            .collect();
        Ok(Some(ChosenDispatch {
            dispatch_mode,
            model_selection,
            fresh_context,
            output_schema,
            queued_run_stop,
            delegated_completion,
            notification,
            dispatch_text,
            source_plan,
            steer_when_ready_run_id,
            continued_task_id,
            active_provider_thread,
            active_run: active_run.cloned(),
            worktree_missing_run: worktree_missing_run.cloned(),
            steer_follow_up_source: steer_follow_up_source.cloned(),
            queue_behind_run: queue_behind_run.cloned(),
            pending_merge_back_transfers,
            follows_thread_selection,
            held_runs_to_release,
            worktree_setup_unresolved,
            projection,
        }))
    }

    /// The schema of the result that the message's run owes. A run that continues one cut short
    /// still owes that run's result.
    fn message_output_schema(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<Option<Value>> {
        if let Some(schema) = command.get("outputSchema") {
            let usable = |schema: &Value| self.services.output_schemas.compile(schema);
            return match output_request_problem(schema, command, usable) {
                Some(problem) => Err(dispatch_error(command, problem)),
                None => Ok(Some(schema.clone())),
            };
        }
        let continued_run_id = [
            "restartContinuationOfRunId",
            "usageLimitContinuationOfRunId",
            "manualContinuationOfRunId",
        ]
        .iter()
        .find_map(|field| text(command, field));
        Ok(continued_run_id
            .and_then(|run_id| find(&projection.runs, Some(run_id)))
            .and_then(|run| run.get("outputSchema"))
            .cloned())
    }
}

#[cfg(test)]
mod tests;

use crate::dispatch_mode_limit::is_runtime_mode_above;
use crate::orchestrator::message::records::picked;
use crate::orchestrator::mode_limit::runtime_mode;
use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::{QueuedRunStartError, StartNextQueuedRun};
use crate::provider_session_transition_policy::ProviderSessionTransition;

mod choose;
mod conversation;
mod handoff;
mod hold;
mod records;

use choose::ChosenRun;
use records::StartRecords;

/// A queued run on its way to start.
struct QueuedStart<'a> {
    /// The command that the start's effects and errors name.
    command: &'a Value,
    projection: &'a ThreadRecords,
    /// With the model it starts on.
    run: &'a Value,
    message: &'a Value,
    root_node: &'a Value,
    attempt: &'a Value,
    /// The conversation that the queue reserved for the run.
    stored_provider_thread: &'a Value,
    stored_checkpoint_scope: Option<&'a Value>,
    /// The run's ordinal once it starts.
    ordinal: i64,
    fresh_context: bool,
    context_boundary: i64,
    now: &'a str,
}

impl<'a> QueuedStart<'a> {
    fn thread_id(&self) -> &'a str {
        required(&self.projection.thread, "id")
    }

    fn run_id(&self) -> &'a str {
        required(self.run, "id")
    }

    fn instance_id(&self) -> &'a str {
        required(self.run, "providerInstanceId")
    }
}

impl Orchestrator {
    /// The rest of `startNextQueuedRunOnce`: a run of `projection` waits, and stale question wakes are
    /// cancelled. Answers whether the wake it left can start once it is asked again.
    pub(crate) async fn start_queued_run(
        &self,
        projection: ThreadRecords,
        options: &StartNextQueuedRun,
    ) -> Result<bool, QueuedRunStartError> {
        let Some(ChosenRun { projection, run }) =
            self.choose_queued_run(projection, options).await?
        else {
            return Ok(false);
        };
        let thread = &projection.thread;
        // A limited provider would fail and consume every waiting message.
        let now = (!options.user_started).then(|| self.now());
        if usage_limit_holds_queue(
            &projection,
            required(&run, "providerInstanceId"),
            now.as_deref(),
        ) {
            return Ok(false);
        }
        // Waits without a hold: lowering the thread's mode starts the queue again.
        let ceiling = self.runtime_mode_ceiling.as_ref();
        if is_runtime_mode_above(
            runtime_mode(thread),
            ceiling.map(|ceiling| ceiling.max_runtime_mode),
        ) {
            return Ok(false);
        }
        let settings = match self.services.server_settings.get_settings().await {
            Ok(settings) => settings,
            // TypeScript dies here, which no failed start catches: the run stays queued.
            Err(cause) => {
                tracing::error!(
                    thread_id = required(thread, "id"),
                    run_id = required(&run, "id"),
                    %cause,
                    "Failed to read the settings for a queued run"
                );
                return Ok(false);
            }
        };
        let ended_run_id = if options.latest_run_ended {
            latest_executed_run(&projection.runs).and_then(|run| text(run, "id"))
        } else {
            options.ended_run_id.as_deref()
        };
        let held = self
            .hold_queue_after_failure(&projection, &run, options, ended_run_id, &settings)
            .await?;
        if let Some(wake_left_unheld) = held {
            return Ok(wake_left_unheld);
        }
        self.start_chosen_run(&projection, &run, ended_run_id)
            .await?;
        Ok(false)
    }

    /// Moves queued ordinals after runs that started while they waited, to preserve transcript and
    /// checkpoint order.
    async fn queued_run_ordinal(&self, projection: &ThreadRecords, run: &Value) -> Dispatched<i64> {
        let ordinal = number(run, "ordinal");
        let newer_run_ids: Vec<Option<String>> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") != Some("queued") && number(run, "ordinal") > ordinal)
            .map(|run| text(run, "id").map(str::to_owned))
            .collect();
        if newer_run_ids.is_empty() {
            return Ok(ordinal);
        }
        let thread_id = required(&projection.thread, "id");
        // Started runs have prompts; cancelled queued messages do not.
        let prompts = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message", "notification"]),
                    turn_item_run_ids: Some(newer_run_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        Ok(if prompts.turn_items.is_empty() {
            ordinal
        } else {
            next_run_ordinal(&projection.runs)
        })
    }

    async fn start_chosen_run(
        &self,
        projection: &ThreadRecords,
        run: &Value,
        ended_run_id: Option<&str>,
    ) -> Result<(), QueuedRunStartError> {
        let run_id = required(run, "id");
        let ordinal = self.queued_run_ordinal(projection, run).await?;
        let command = &json!({
            "commandId": format!("command:system:start-queued:{run_id}"),
            "type": "message.dispatch",
            "threadId": projection.thread["id"],
        });
        if ["rootNodeId", "activeAttemptId", "providerThreadId"]
            .iter()
            .any(|key| run[*key].is_null())
        {
            let cause = format!("Queued run {run_id} is missing execution identity.");
            return Err(dispatch_error(command, cause).into());
        }
        let missing_state = || {
            let cause = format!("Queued run {run_id} is missing projection state.");
            QueuedRunStartError::from(dispatch_error(command, cause))
        };
        let (Some(root_node), Some(attempt), Some(message), Some(stored_provider_thread)) = (
            find(&projection.nodes, text(run, "rootNodeId")),
            find(&projection.attempts, text(run, "activeAttemptId")),
            find(&projection.messages, text(run, "userMessageId")),
            find(&projection.provider_threads, text(run, "providerThreadId")),
        ) else {
            return Err(missing_state());
        };
        let checkpoint_scope_id = text(root_node, "checkpointScopeId");
        let stored_checkpoint_scope = find(&projection.checkpoint_scopes, checkpoint_scope_id);
        if checkpoint_scope_id.is_some() && stored_checkpoint_scope.is_none() {
            return Err(missing_state());
        }
        let instance_id = required(run, "providerInstanceId");
        // A scheduled delivery starts on the thread's current pick, so /goal must suit that provider.
        self.ensure_goal_command_supported(command, message, instance_id)
            .await?;
        let now = &self.now();
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let fresh_context = run["freshContext"] == true;
        let start = QueuedStart {
            command,
            projection,
            run,
            message,
            root_node,
            attempt,
            stored_provider_thread,
            stored_checkpoint_scope,
            ordinal,
            fresh_context,
            context_boundary: if fresh_context {
                ordinal
            } else {
                crate::context_boundary::context_boundary_ordinal(
                    &projection.runs,
                    &projection.turn_items,
                )
            },
            now,
        };
        let conversation = self.queued_conversation(&start, adapter.driver()).await?;
        // Nobody waits on a queued start to refuse it. A handoff runs in its own session, so a
        // busy one stays up; a restart resumes the busy session's native thread, so wait instead.
        // A fresh run resumes nothing, so it never waits.
        let restarts = conversation
            .switch_plan
            .as_ref()
            .is_some_and(|plan| plan.transition == ProviderSessionTransition::RestartAndResume);
        if !conversation.busy_session_ids.is_empty() && !fresh_context && restarts {
            tracing::info!(
                thread_id = start.thread_id(),
                run_id,
                provider_session_ids = ?conversation.busy_session_ids,
                "Holding the queue: the replaced provider session still runs background work"
            );
            self.hold_queued_runs(projection, &[], now).await?;
            return Ok(());
        }
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(map_dispatch_error(command))?;
        let handoff = self
            .queued_handoff(&start, &conversation, &capabilities)
            .await?;
        let provider_thread_id = required(&conversation.provider_thread, "id");
        let (checkpoint_scope, reuses_checkpoint_scope) = self
            .queued_checkpoint_scope(&start, provider_thread_id)
            .await?;
        let reusable_session_id = text(&conversation.provider_thread, "providerSessionId")
            .filter(|id| conversation.resumed_from.is_none() && !conversation.releases(id));
        let provider_session_id = match reusable_session_id {
            Some(id) => id.to_owned(),
            None => self
                .provider_session_id_for(adapter.as_ref(), instance_id, start.thread_id())
                .await
                .map_err(map_dispatch_error(command))?,
        };
        let work_started_at = self.queued_work_started_at(&start, ended_run_id).await?;
        let records = StartRecords {
            start: &start,
            conversation: &conversation,
            handoff: &handoff,
            checkpoint_scope: &checkpoint_scope,
            reuses_checkpoint_scope,
            provider_session_id: &provider_session_id,
            work_started_at,
        };
        self.write_queued_start(&records).await?;
        Ok(())
    }

    /// `checkpointScope`, and whether it is the stored one. The thread may have moved between
    /// worktree and checkout while the message waited.
    async fn queued_checkpoint_scope(
        &self,
        start: &QueuedStart<'_>,
        provider_thread_id: &str,
    ) -> Dispatched<(Value, bool)> {
        let thread = &start.projection.thread;
        let stored = start.stored_checkpoint_scope;
        if let Some(stored) = stored
            && stored["cwd"] == thread["worktreePath"]
        {
            return Ok((stored.clone(), true));
        }
        let prepared = self
            .prepare_run_scope(PrepareRunScope {
                command: start.command,
                thread,
                model_selection: &start.run["modelSelection"],
                run_id: start.run_id(),
                root_node_id: required(start.root_node, "id"),
                provider_thread_id,
                session_cwd: None,
                created_at: start.now,
            })
            .await?;
        Ok(match stored {
            Some(stored) if stored["cwd"] == prepared["cwd"] => (stored.clone(), true),
            _ => (prepared, false),
        })
    }

    /// The `workStartedAt` of a wake. Resume can clear the hold before the stopped run ends; its
    /// Stop marker still makes the drain explicit.
    async fn queued_work_started_at(
        &self,
        start: &QueuedStart<'_>,
        ended_run_id: Option<&str>,
    ) -> Dispatched<Option<Value>> {
        let is_explicit = match ended_run_id {
            Some(ended_run_id) if start.run["queueHeld"] != true => {
                let stops = self
                    .projection_store
                    .get_thread_records(
                        start.thread_id(),
                        &[ProjectionRecordField::TurnItems],
                        ProjectionRecordFilter {
                            turn_item_types: strings(&["run_interrupt_request"]),
                            turn_item_run_ids: Some(vec![Some(ended_run_id.to_owned())]),
                            ..ProjectionRecordFilter::default()
                        },
                    )
                    .await
                    .map_err(projection_error(start.thread_id()))?;
                !stops.turn_items.is_empty()
            }
            _ => true,
        };
        let trigger = spread(
            &picked(
                start.message,
                &[
                    "createdBy",
                    "creationSource",
                    "senderThreadId",
                    "notification",
                    "delegatedCompletion",
                ],
            ),
            picked(start.run, &["restartContinuationOfRunId"]),
        );
        Ok(wake_work_started_at(
            start.projection,
            &trigger,
            if is_explicit {
                WakeDelivery::ExplicitQueue
            } else {
                WakeDelivery::AutomaticQueue
            },
        ))
    }
}

#[cfg(test)]
mod tests;

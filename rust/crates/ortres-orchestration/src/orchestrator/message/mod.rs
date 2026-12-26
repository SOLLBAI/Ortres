//! `dispatchMessage`, cut into the stages of a send: read the thread, choose how the message joins
//! it, then queue it, start a run, or start a run that is handed another conversation's context.

use super::prelude::*;

mod awaken;
mod choose_mode;
pub(crate) mod delegated_completion;
pub(crate) mod goal_mode;
pub(crate) mod handoff;
mod idle_compaction;
mod manual_continuation;
mod park_steer;
mod prepare_start;
mod queue_message;
mod read_projection;
pub(crate) mod records;
mod restart_continuation;
mod source_plan;
mod start;
mod steer_follow_up;
mod steer_notice;
mod steer_target;
mod title;
mod usage_limit_continuation;
mod wait_for_turn;

/// `dispatchMode`: a [`crate::command_policy::MessageDispatchMode`] or a start that waits for the
/// workspace.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DispatchMode {
    StartImmediately,
    SteerActive { target_run_id: String },
    RestartActive { target_run_id: String },
    QueueAfterActive,
    DeferStart { workspace_strategy: Option<Value> },
}

impl DispatchMode {
    /// The run that `steer_active` and `restart_active` name.
    pub(crate) fn target_run_id(&self) -> Option<&str> {
        match self {
            Self::SteerActive { target_run_id } | Self::RestartActive { target_run_id } => {
                Some(target_run_id)
            }
            _ => None,
        }
    }
}

/// `queuedRunStop`: the run that a queued message stops, so that it runs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueuedRunStop {
    pub run_id: String,
    pub reason: &'static str,
    pub skips_held_queue: bool,
}

/// What `dispatchMessage` knows once it neither steers nor drops the message. The fields have the
/// names of its variables.
#[derive(Debug, Clone)]
pub(crate) struct ChosenDispatch {
    /// The thread with the events emitted so far, but not with the release of
    /// `held_runs_to_release`.
    pub projection: ThreadRecords,
    pub dispatch_mode: DispatchMode,
    pub model_selection: Value,
    pub fresh_context: bool,
    pub output_schema: Option<Value>,
    pub queued_run_stop: Option<QueuedRunStop>,
    pub delegated_completion: Option<Value>,
    pub notification: Option<Value>,
    pub dispatch_text: String,
    pub source_plan: Option<Value>,
    pub steer_when_ready_run_id: Option<String>,
    pub continued_task_id: Option<Value>,
    pub active_provider_thread: Option<Value>,
    pub active_run: Option<Value>,
    pub worktree_missing_run: Option<Value>,
    pub steer_follow_up_source: Option<Value>,
    /// Set when the message goes to the queue.
    pub queue_behind_run: Option<Value>,
    pub pending_merge_back_transfers: Vec<Value>,
    pub follows_thread_selection: bool,
    pub held_runs_to_release: Vec<Value>,
    pub worktree_setup_unresolved: bool,
}

/// What a start reads before it splits into a plain one and one with a handoff.
#[derive(Debug, Clone)]
pub(crate) struct MessageStart {
    pub pending_fork_transfer: Option<Value>,
    pub pending_merge_back_transfer: Option<Value>,
    pub superseded_merge_back_transfers: Vec<Value>,
    pub supersedes_fork_transfer: bool,
    pub now: String,
    pub ordinal: i64,
    pub run_id: String,
    pub context_boundary: i64,
    pub latest_completed_run: Option<Value>,
    pub latest_handoff_run: Option<Value>,
    pub legacy_import_items: Vec<Value>,
    pub is_provider_switch: bool,
    pub can_resume_across_instances: bool,
    pub sessions_to_detach: Vec<Value>,
}

impl Orchestrator {
    /// `dispatchMessage`: `command` is a `message.dispatch`.
    pub(crate) fn dispatch_message<'a>(
        &'a self,
        command: &'a Value,
        events: &'a mut Events,
        effects: &'a mut Effects,
    ) -> BoxFuture<'a, Dispatched<Option<CancelUnsettledEffects>>> {
        Box::pin(async move {
            let Some(projection) = self.read_message_projection(command, events).await? else {
                return Ok(None);
            };
            let chosen = self
                .choose_message_mode(command, projection, events, effects)
                .await?;
            let Some(chosen) = chosen else {
                return Ok(None);
            };
            if let Some(queue_behind_run) = &chosen.queue_behind_run {
                return self
                    .queue_message(command, &chosen, queue_behind_run, events, effects)
                    .await;
            }
            let start = self.prepare_message_start(command, &chosen, events).await?;
            if start.pending_fork_transfer.is_none()
                && start.pending_merge_back_transfer.is_none()
                && (!start.is_provider_switch || chosen.fresh_context)
            {
                self.start_message(command, &chosen, &start, events, effects)
                    .await?;
            } else {
                self.start_message_with_handoff(command, &chosen, &start, events, effects)
                    .await?;
            }
            Ok(None)
        })
    }

    /// `refuseNativeSubagentMessage`: the thread, unless its provider owns it.
    pub(crate) async fn refuse_native_subagent_message(
        &self,
        command: &Value,
    ) -> Dispatched<Value> {
        let thread_id = required(command, "threadId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if is_provider_native_subagent_thread(&thread) {
            return Err(OrchestratorError::SubagentThreadReadOnly {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id.to_owned(),
            });
        }
        Ok(thread)
    }

    /// Emits the current thread row again, so that a delivery that no longer applies gets an
    /// accepted receipt without changing work.
    pub(crate) fn emit_unchanged_thread(
        &self,
        command: &Value,
        events: &mut Events,
        thread: &Value,
    ) {
        self.emit(
            events,
            command,
            json!({
                "type": "thread.metadata-updated",
                "threadId": required(command, "threadId"),
                "occurredAt": self.now(),
                "payload": thread,
            }),
        );
    }
}

#[cfg(test)]
mod tests;

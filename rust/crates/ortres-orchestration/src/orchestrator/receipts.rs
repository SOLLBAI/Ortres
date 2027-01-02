//! `dispatchWithReceiptEffect`: one command under its thread's lock, once.

use futures::TryStreamExt;

use super::closure::is_defect;
use super::delegated_delivery::records::is_unobserved_acknowledgement;
use super::errors::{CeilingRefusal, runtime_policy_ceiling_cause};
use super::mode_limit::{dispatch_mode_limit, modes};
use super::prelude::*;
use crate::command_receipt_store::{
    self, CommandReceiptStoreV2Shape, CommandReceiptV2, CommandReceiptV2Status,
};
use crate::event_sink::write_effect::{
    CommitCommandInput, CommitNoopCommandInput, CommitRejectedCommandInput,
};
use crate::runtime_policy::RuntimePolicyV2Error;

/// The commands that may plan nothing. A stale visit changes no read state, a watch can be answered
/// again before a push's reopen lands, and closing a share again, or after it ended, is no error.
fn may_plan_no_events(command: &Value) -> bool {
    match command_type(command) {
        "thread.background-work.settle"
        | "thread.visit"
        | "thread.pull-request-watch.checks-reopen"
        | "thread.interrupt.unresponsive"
        | "thread.stop"
        | "subagent.stop"
        | "thread.guest-share.close" => true,
        "thread.delete" => command["onlyIfUnused"] == true,
        _ => is_unobserved_acknowledgement(command),
    }
}

/// Whether the run-end release must place the ended run's messages before this one.
fn waits_behind_the_queue(command: &Value) -> bool {
    command_type(command) == "message.dispatch"
        && command.get("restartContinuationOfRunId").is_none()
        && command.get("steerFollowUpOfRunId").is_none()
        && matches!(
            text(&command["dispatchMode"], "type"),
            Some("start_immediately" | "queue_after_active" | "defer_start")
        )
}

fn claims_a_delivery(stored: &Value) -> bool {
    let event = &stored["event"];
    text(event, "type") == Some("subagent.updated")
        && text(&event["payload"]["completionDelivery"], "state") == Some("claimed")
}

/// A user send released held queued runs and queued itself behind them.
fn releases_held_queue(stored_events: &[Value]) -> bool {
    let mut released = false;
    let mut queued_send = false;
    for stored in stored_events {
        let event = &stored["event"];
        let payload = &event["payload"];
        match text(event, "type") {
            Some("run.updated")
                if payload["status"] == "queued" && payload["queueHeld"] == false =>
            {
                released = true;
            }
            Some("run.created")
                if payload["status"] == "queued" && payload["queueHeld"] != true =>
            {
                queued_send = true;
            }
            _ => {}
        }
    }
    released && queued_send
}

impl Orchestrator {
    async fn command_receipt(&self, command: &Value) -> Dispatched<Option<CommandReceiptV2>> {
        let command_id = command_id(command);
        self.services
            .sql
            .run(|connection| {
                command_receipt_store::layer(connection).get_by_command_id(command_id)
            })
            .await
            .map_err(map_dispatch_error(command))
    }

    /// `startNextQueuedRun` for a `queue.resume` or a `queued-run.start`.
    async fn start_resumed_queue(&self, command: &Value, user_started: bool) -> Dispatched {
        let queued_run_id = (command_type(command) == "queued-run.start")
            .then(|| required(command, "runId").to_owned());
        self.start_next_queued_run(
            required(command, "threadId"),
            StartNextQueuedRun {
                user_started,
                queued_run_id,
                ..StartNextQueuedRun::default()
            },
        )
        .await
        .map_err(map_dispatch_error(command))
    }

    /// `replayCommandReceipt`.
    async fn replay_command_receipt(
        &self,
        command: &Value,
        receipt: CommandReceiptV2,
    ) -> Dispatched<OrchestratorV2DispatchResult> {
        refuse_other_receipt(command, &receipt)?;
        let stored_events = self
            .services
            .event_sink
            .read_by_command_id(command_id(command).to_owned())
            .try_collect()
            .await
            .map_err(map_dispatch_error(command))?;
        if matches!(command_type(command), "queue.resume" | "queued-run.start") {
            self.start_resumed_queue(command, true).await?;
        }
        Ok(OrchestratorV2DispatchResult {
            sequence: receipt.result_sequence,
            stored_events,
            replayed: true,
        })
    }

    /// `dispatchWithReceiptEffect`. The caller holds the lock of the command's thread, and those of
    /// `side_chat_ids`: the live side chats a delete, archive, or unarchive cascades to.
    /// `cancelled_task` is a subagent of the parent that is written with the command.
    pub(crate) fn dispatch_with_receipt_effect<'a>(
        &'a self,
        command: &'a Value,
        side_chat_ids: &'a [String],
        cancelled_task: Option<&'a Value>,
    ) -> BoxFuture<'a, Dispatched<OrchestratorV2DispatchResult>> {
        Box::pin(async move {
            if let Some(receipt) = self.command_receipt(command).await? {
                return self.replay_command_receipt(command, receipt).await;
            }
            // Recheck under the lock; the user may have raised modes since sender preflight.
            if dispatch_mode_limit().is_some() {
                // Fork and merge-back sources are unlocked; validate the modes copied by their
                // dispatch.
                let thread_id = thread_id(command);
                let shell = self
                    .projection_store
                    .get_thread_shell(thread_id)
                    .await
                    .map_err(projection_error(thread_id))?;
                if let Some(shell) = shell {
                    self.refuse_above_dispatch_mode_limit(command, thread_id, &modes(&shell))?;
                }
            }
            // The run-end release can lag behind a new send; start the queue first so the send
            // waits behind it. A restart continuation resumes the ended run, so it must not be
            // overtaken by the queue. A steer follow-up takes its place first and starts the queue
            // after it commits. A send that beats the run-end reaction places the ended run's
            // unread steers before it starts anything.
            if waits_behind_the_queue(command) {
                let thread_id = required(command, "threadId");
                self.requeue_unread_steers(thread_id, None)
                    .await
                    .map_err(map_dispatch_error(command))?;
                self.start_after_latest_run(command).await?;
            }
            let plan = match self.checked_plan(command, side_chat_ids).await {
                Ok(plan) => plan,
                Err(cause) => return Err(self.reject(command, cause).await),
            };
            if plan.events.is_empty() && plan.effects.is_empty() && cancelled_task.is_none() {
                return self.accept_without_changes(command).await;
            }
            self.commit_plan(command, plan, cancelled_task).await
        })
    }

    async fn start_after_latest_run(&self, command: &Value) -> Dispatched {
        self.start_next_queued_run(
            required(command, "threadId"),
            StartNextQueuedRun {
                latest_run_ended: true,
                ..StartNextQueuedRun::default()
            },
        )
        .await
        .map_err(map_dispatch_error(command))
    }

    async fn checked_plan(&self, command: &Value, side_chat_ids: &[String]) -> Dispatched<Plan> {
        let plan = self.dispatch_once(command, side_chat_ids).await?;
        self.refuse_above_runtime_mode_ceiling(command, &plan.events)
            .await?;
        if plan.events.is_empty() && !may_plan_no_events(command) {
            return Err(dispatch_error(
                command,
                "Command produced no domain events.",
            ));
        }
        Ok(plan)
    }

    /// Records the rejection of `command`, and answers what its caller gets.
    async fn reject(&self, command: &Value, cause: OrchestratorError) -> OrchestratorError {
        // Refusals depend on modes the user can change; a recorded rejection would block the retry.
        if matches!(
            cause,
            OrchestratorError::ThreadAboveModeLimit { .. }
                | OrchestratorError::RuntimeModeAboveCeiling { .. }
        ) {
            return cause;
        }
        // The command may well succeed once the service answers again.
        if is_defect(&cause) {
            return cause;
        }
        // Resolving a turn's policy refuses the same way, from inside the decision.
        if let Some(RuntimePolicyV2Error::AboveCeiling {
            thread_id,
            runtime_mode,
            max_runtime_mode,
            organization,
        }) = runtime_policy_ceiling_cause(&cause)
        {
            return OrchestratorError::RuntimeModeAboveCeiling {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id.clone(),
                refused: CeilingRefusal::Turn,
                runtime_mode: *runtime_mode,
                max_runtime_mode: *max_runtime_mode,
                organization: organization.clone(),
            };
        }
        let receipt = self
            .services
            .event_sink
            .commit_rejected_command(CommitRejectedCommandInput {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id(command).to_owned(),
                command_type: command_type(command).to_owned(),
                rejected_at: self.now(),
                error: cause.to_string(),
            })
            .await;
        let receipt = match receipt {
            Ok(receipt) => receipt,
            Err(receipt_cause) => return map_dispatch_error(command)(receipt_cause),
        };
        match cause {
            OrchestratorError::Dispatch {
                command_id,
                command_type,
                cause,
            } if self::command_type(command) == "queued-run.edit"
                && receipt.status == CommandReceiptV2Status::Rejected =>
            {
                OrchestratorError::CommandRejected {
                    command_id,
                    command_type,
                    cause,
                }
            }
            cause => cause,
        }
    }

    /// A settle that ended nothing still records its receipt: a replayed Stop effect then finds it
    /// instead of settling work that appeared since.
    async fn accept_without_changes(
        &self,
        command: &Value,
    ) -> Dispatched<OrchestratorV2DispatchResult> {
        let result = self
            .services
            .event_sink
            .writes
            .commit_noop_command_effect(CommitNoopCommandInput {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id(command).to_owned(),
                command_type: command_type(command).to_owned(),
                accepted_at: self.now(),
            })
            .await
            .map_err(map_dispatch_error(command))?;
        if !result.committed {
            return self.replay_command_receipt(command, result.receipt).await;
        }
        Ok(OrchestratorV2DispatchResult {
            sequence: result.receipt.result_sequence,
            stored_events: Vec::new(),
            replayed: false,
        })
    }

    async fn commit_plan(
        &self,
        command: &Value,
        plan: Plan,
        cancelled_task: Option<&Value>,
    ) -> Dispatched<OrchestratorV2DispatchResult> {
        let accepted_at = plan.events.last().map_or_else(
            || self.now(),
            |event| required(event, "occurredAt").to_owned(),
        );
        let mut events = plan.events;
        if let Some(task) = cancelled_task {
            events.push(self.make_system_event(json!({
                "type": "subagent.updated",
                "threadId": task["threadId"],
                "nodeId": task["id"],
                "occurredAt": task["updatedAt"],
                "payload": task,
            })));
        }
        let committed = self
            .services
            .event_sink
            .commit_command(CommitCommandInput {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id(command).to_owned(),
                command_type: command_type(command).to_owned(),
                accepted_at,
                events,
                effects: plan.effects,
                cancel_unsettled_effects: plan.cancel_unsettled_effects,
                update_delegated_completion_only_run_id: plan
                    .update_delegated_completion_only_run_id,
            })
            .await
            .map_err(map_dispatch_error(command))?;
        // A concurrent command with this id for another thread can commit first, under that
        // thread's lock; its receipt is not this command's result.
        refuse_other_receipt(command, &committed.receipt)?;
        self.follow_up(command, &committed.stored_events).await?;
        Ok(OrchestratorV2DispatchResult {
            sequence: committed.receipt.result_sequence,
            stored_events: committed.stored_events,
            replayed: !committed.committed,
        })
    }

    /// What a committed command starts or offers.
    async fn follow_up(&self, command: &Value, stored_events: &[Value]) -> Dispatched {
        let kind = command_type(command);
        if matches!(kind, "queue.resume" | "queued-run.start")
            || (kind == "thread.runtime-mode.set" && self.runtime_mode_ceiling.is_some())
        {
            self.start_resumed_queue(command, kind != "thread.runtime-mode.set")
                .await?;
        }
        if kind == "message.dispatch"
            && command.get("steerFollowUpOfRunId").is_none()
            && releases_held_queue(stored_events)
        {
            self.start_resumed_queue(command, true).await?;
        }
        // A steer restart that settled a wake can reserve the next one for its siblings.
        let reserves = matches!(kind, "message.dispatch" | "queued-message.promote-to-steer")
            && stored_events.iter().any(claims_a_delivery);
        if kind == "notification.delivery.accept" || reserves {
            self.offer_delegated_completion_deliveries(required(command, "threadId"))
                .await
                .map_err(map_dispatch_error(command))?;
        }
        if matches!(
            kind,
            "delegated_task.wake-policy" | "delegated_task.remote.complete"
        ) || is_unobserved_acknowledgement(command)
        {
            self.offer_delegated_completion_deliveries(required(command, "parentThreadId"))
                .await
                .map_err(map_dispatch_error(command))?;
        }
        if kind == "message.dispatch" && command.get("steerFollowUpOfRunId").is_some() {
            self.start_after_latest_run(command).await?;
        }
        Ok(())
    }
}

/// Receipts only prove execution for the thread they were recorded against.
fn refuse_other_receipt(command: &Value, receipt: &CommandReceiptV2) -> Dispatched {
    let (command_id, command_type) = (
        command_id(command).to_owned(),
        command_type(command).to_owned(),
    );
    if receipt.status == CommandReceiptV2Status::Rejected {
        return Err(OrchestratorError::CommandPreviouslyRejected {
            command_id,
            command_type,
            detail: receipt
                .error
                .clone()
                .unwrap_or_else(|| "Previously rejected.".to_owned()),
        });
    }
    if receipt.thread_id != thread_id(command) {
        return Err(OrchestratorError::CommandIdConflict {
            command_id,
            command_type,
            receipt_thread_id: receipt.thread_id.clone(),
            command_thread_id: thread_id(command).to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;

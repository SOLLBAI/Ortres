use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

/// Whether a run that a message would steer or restart is over. The client may still show a running
/// turn while its completion is being projected.
fn has_ended(projection: &ThreadRecords, target: &Value, restarts: bool) -> bool {
    match text(target, "status") {
        Some("completed") => true,
        Some("running" | "waiting") => {
            let turns: Vec<Value> = projection
                .provider_turns
                .iter()
                .filter(|turn| turn["nodeId"] == target["rootNodeId"])
                .cloned()
                .collect();
            let turn = latest_provider_turn_for_attempt(&turns, text(target, "activeAttemptId"));
            match turn.map(|turn| required(turn, "status")) {
                None => false,
                Some("completed") => true,
                Some(status) => restarts && !matches!(status, "pending" | "running"),
            }
        }
        _ => restarts && !is_active_run(target),
    }
}

impl Orchestrator {
    /// O:7665–7738: the mode of a message that would steer or restart a run which ended, which Stop
    /// reached, or behind which the same agent already queued one. `dispatch_mode` is
    /// `steer_active` or `restart_active`.
    pub(super) async fn settle_steer_target(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
    ) -> Dispatched<DispatchMode> {
        let thread_id = required(command, "threadId");
        let Some(target_run_id) = dispatch_mode.target_run_id() else {
            return Ok(dispatch_mode);
        };
        let restarts = matches!(dispatch_mode, DispatchMode::RestartActive { .. });
        // Preserve the submission as a new turn when steering is too late.
        if find(&projection.runs, Some(target_run_id))
            .is_some_and(|target| has_ended(projection, target, restarts))
        {
            return Ok(DispatchMode::StartImmediately);
        }
        let automatic = text(command, "deliveryIntent") == Some("auto");
        let stop_reached = (automatic || restarts)
            && self
                .stop_reached_run(command, thread_id, target_run_id)
                .await?;
        // Stop leaves the run reading as running until its provider stops. A plain send in that
        // window queues behind the stopped queue instead of steering text the agent never receives,
        // and like any user send it releases the hold; an explicit steer still fails below.
        if automatic && stop_reached {
            return Ok(DispatchMode::QueueAfterActive);
        }
        // An agent's automatic send must not overtake its own earlier message still queued (e.g.
        // behind /compact), or the agent receives them out of send order.
        if automatic
            && text(command, "createdBy") == Some("agent")
            && self
                .has_queued_message_of_sender(command, projection)
                .await?
        {
            return Ok(DispatchMode::QueueAfterActive);
        }
        // An explicit restart that Stop reached has only its start left, so it queues behind the
        // stopping run like any other start.
        if restarts && stop_reached {
            return Ok(DispatchMode::StartImmediately);
        }
        Ok(dispatch_mode)
    }

    /// Whether a message of the agent that sent `command` waits in the queue and will run.
    async fn has_queued_message_of_sender(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let message_ids: Vec<String> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued") && run["queueHeld"] != true)
            .map(|run| required(run, "userMessageId").to_owned())
            .collect();
        if message_ids.is_empty() {
            return Ok(false);
        }
        let queued_messages = self
            .projection_store
            .get_messages_by_id(required(command, "threadId"), &message_ids)
            .await
            .map_err(map_dispatch_error(command))?;
        Ok(queued_messages.values().any(|message| {
            text(message, "createdBy") == Some("agent")
                && message.get("senderThreadId") == command.get("senderThreadId")
        }))
    }
}

#[cfg(test)]
mod tests;

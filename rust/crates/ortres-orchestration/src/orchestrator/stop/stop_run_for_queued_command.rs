use crate::orchestrator::prelude::*;
use crate::queued_run_order::{is_automatic_completion_run, queued_runs_in_delivery_order};

/// `command` is a `message.dispatch` or a `queued-message.promote-to-steer`.
pub(crate) struct StopRunForQueuedCommand<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub effects: &'a mut Effects,
    pub projection: &'a ThreadRecords,
    pub queued_run_id: &'a str,
    pub target_run_id: Option<&'a str>,
    pub reason: &'a str,
    pub now: &'a str,
}

impl Orchestrator {
    /// `stopRunForQueuedCommand`: puts a queued command first and, given a target, stops the run in
    /// its way.
    pub(crate) async fn stop_run_for_queued_command(
        &self,
        input: StopRunForQueuedCommand<'_>,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let StopRunForQueuedCommand {
            command,
            events,
            effects,
            projection,
            now,
            ..
        } = input;
        let views = queued_run_projection(projection)?;
        let queued = queued_runs_in_delivery_order(&views);
        let others = queued
            .iter()
            .filter(|run| {
                run.id != input.queued_run_id && !is_automatic_completion_run(&views, run)
            })
            .filter_map(|run| find(&projection.runs, Some(&run.id)));
        for (queue_position, run) in (2..).zip(others) {
            if run["queuePosition"] == queue_position {
                continue;
            }
            let mut event = json!({
                "type": "run.updated",
                "threadId": command["threadId"],
                "runId": run["id"],
            });
            if !run["rootNodeId"].is_null() {
                event["nodeId"] = run["rootNodeId"].clone();
            }
            event["providerInstanceId"] = run["providerInstanceId"].clone();
            event["occurredAt"] = json!(now);
            event["payload"] = spread(run, json!({"queuePosition": queue_position}));
            self.emit(events, command, event);
        }
        let Some(target_run_id) = input.target_run_id else {
            return Ok(None);
        };
        let interrupt = json!({
            "type": "run.interrupt",
            "commandId": command["commandId"],
            "threadId": command["threadId"],
            "runId": target_run_id,
            "reason": input.reason,
        });
        let mut written = Vec::new();
        let mut enqueued = Vec::new();
        let interrupted = self
            .dispatch_run_interrupt(&interrupt, &mut written, &mut enqueued)
            .await;
        match interrupted {
            Ok(cancels) => {
                events.append(&mut written);
                effects.append(&mut enqueued);
                // Like Stop: a run stopped before its provider started also abandons that start.
                Ok(cancels)
            }
            // A failed interrupt may have written part of its events, so they are kept apart. The
            // queued command then waits for the turn to end.
            Err(cause) => {
                tracing::warn!(
                    thread_id = thread_id(command),
                    run_id = target_run_id,
                    %cause,
                    "queued command could not stop the running turn"
                );
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests;

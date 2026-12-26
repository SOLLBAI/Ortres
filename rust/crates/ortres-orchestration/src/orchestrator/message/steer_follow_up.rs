use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7353–7378: whether a steer that its turn declined still runs. The command has a
    /// `steerFollowUpOfRunId`.
    pub(super) async fn steer_follow_up_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let thread = &projection.thread;
        let Some(source) = find(&projection.runs, text(command, "steerFollowUpOfRunId")) else {
            return Ok(false);
        };
        let was_sent_to_source = projection.messages.iter().any(|message| {
            message["id"] == command["messageId"] && message["runId"] == source["id"]
        });
        if text(&command["dispatchMode"], "type") != Some("queue_after_active")
            || !was_sent_to_source
            || !thread["archivedAt"].is_null()
            || !thread["deletedAt"].is_null()
        {
            return Ok(false);
        }
        let stopped = self
            .stop_reached_run(
                command,
                required(command, "threadId"),
                required(source, "id"),
            )
            .await?;
        Ok(!stopped)
    }
}

#[cfg(test)]
mod tests;

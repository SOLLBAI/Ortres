use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7404–7425: refuses to resume a run that the thread moved on from. The command has a
    /// `manualContinuationOfRunId`.
    pub(super) fn check_manual_continuation(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched {
        let thread = &projection.thread;
        let resumable = |source: &Value| {
            let limited = latest_root_provider_failure(source, &projection.turn_items);
            let stopped = match text(source, "status") {
                Some("interrupted") => true,
                Some("failed") => {
                    limited.is_some_and(|failure| text(failure, "class") == Some("usage_limit"))
                }
                _ => false,
            };
            stopped
                && latest_executed_run(&projection.runs)
                    .is_some_and(|latest| latest["id"] == source["id"])
        };
        let source = find(&projection.runs, text(command, "manualContinuationOfRunId"));
        if text(&command["dispatchMode"], "type") != Some("start_immediately")
            || !source.is_some_and(resumable)
            || !thread["archivedAt"].is_null()
            || !thread["deletedAt"].is_null()
            || has_pending_request(projection)
        {
            return Err(dispatch_error(
                command,
                "This thread can no longer be resumed from that run.",
            ));
        }
        Ok(())
    }
}

/// Whether the thread waits for an answer.
pub(super) fn has_pending_request(projection: &ThreadRecords) -> bool {
    projection
        .runtime_requests
        .iter()
        .any(|request| text(request, "status") == Some("pending"))
}

#[cfg(test)]
mod tests;

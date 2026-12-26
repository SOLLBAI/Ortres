use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `backgroundSubagentOutlivesRun`: a native background subagent keeps working, and
    /// delegating, after the latest run settles.
    pub(super) async fn background_subagent_outlives_run(&self, run: &Value) -> Dispatched<bool> {
        let thread_id = required(run, "threadId");
        let shell = self
            .projection_store
            .get_thread_shell(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        Ok(shell.is_some_and(|shell| {
            shell["archivedAt"].is_null()
                && shell["activeRunId"].is_null()
                && shell["latestRunId"] == run["id"]
                && has_pending_background_subagent(
                    shell.get("pendingBackgroundTasks"),
                    text(run, "providerInstanceId"),
                )
        }))
    }
}

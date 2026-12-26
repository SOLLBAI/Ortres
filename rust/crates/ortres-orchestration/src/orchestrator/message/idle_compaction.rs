use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7499–7526: whether the thread is still idle. The command has the `idleCompaction`
    /// `beforeCacheExpires`, and `projection` is the whole thread.
    ///
    /// The service checked idleness before this command; a run or a delegated result that landed
    /// since makes the thread busy, and that turn refreshes the cache anyway.
    pub(super) fn idle_compaction_applies(
        &self,
        _command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let owes_a_result = |run: &Value| {
            let cohort = &run["delegatedCompletion"];
            let delivery = &cohort["delivery"];
            text(cohort, "disposition") == Some("open")
                && !delivery.is_null()
                && find(&projection.messages, text(delivery, "messageId")).is_none()
        };
        Ok(!projection.runs.iter().any(|run| {
            text(run, "status") == Some("queued") || is_active_run(run) || owes_a_result(run)
        }))
    }
}

#[cfg(test)]
mod tests;

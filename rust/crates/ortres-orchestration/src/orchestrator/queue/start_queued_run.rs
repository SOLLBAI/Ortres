use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// The rest of `startNextQueuedRunOnce`: a run of `projection` waits, and stale question wakes are
    /// cancelled. Answers whether the wake it left can start once it is asked again.
    pub(crate) async fn start_queued_run(
        &self,
        projection: ThreadRecords,
        options: &StartNextQueuedRun,
    ) -> Dispatched<bool> {
        let _ = (projection, options);
        Err(unported_system("startNextQueuedRunOnce"))
    }
}

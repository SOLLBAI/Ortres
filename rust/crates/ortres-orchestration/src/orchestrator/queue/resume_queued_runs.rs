use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `resumeQueuedRuns`.
    pub(crate) async fn resume_queued_runs(&self) -> Dispatched<i64> {
        Err(unported_system("resumeQueuedRuns"))
    }
}

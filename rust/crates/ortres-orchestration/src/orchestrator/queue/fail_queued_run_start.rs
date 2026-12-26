use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::QueuedRunStartError;

impl Orchestrator {
    /// `failQueuedRunStart`.
    pub(crate) async fn fail_queued_run_start(
        &self,
        thread_id: &str,
        cause: &QueuedRunStartError,
        queued_run_id: Option<&str>,
    ) -> Dispatched {
        let _ = (thread_id, cause, queued_run_id);
        Err(unported_system("failQueuedRunStart"))
    }
}

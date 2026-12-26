use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `failQueuedRunStart`.
    pub(crate) async fn fail_queued_run_start(
        &self,
        thread_id: &str,
        cause: &OrchestratorError,
        queued_run_id: Option<&str>,
    ) -> Dispatched {
        let _ = (thread_id, cause, queued_run_id);
        Err(unported_system("failQueuedRunStart"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `retryContinuationStart`.
    pub(crate) async fn retry_continuation_start(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Dispatched {
        let _ = (thread_id, run_id);
        Err(unported_system("retryContinuationStart"))
    }
}

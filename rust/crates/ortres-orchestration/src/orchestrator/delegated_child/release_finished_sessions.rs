use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `releaseFinishedDelegateSessions`.
    pub(crate) async fn release_finished_delegate_sessions(
        &self,
        child_thread_id: &str,
        result_run_id: &str,
        task_id: &str,
    ) -> Dispatched {
        let _ = (child_thread_id, result_run_id, task_id);
        Err(unported_system("releaseFinishedDelegateSessions"))
    }
}

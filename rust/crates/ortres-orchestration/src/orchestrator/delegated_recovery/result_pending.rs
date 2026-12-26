use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `delegatedTaskResultPending`.
    pub(crate) async fn delegated_task_result_pending(
        &self,
        child_thread_id: &str,
        task_id: Option<&str>,
    ) -> Dispatched<bool> {
        let _ = (child_thread_id, task_id);
        Err(unported_system("delegatedTaskResultPending"))
    }
}

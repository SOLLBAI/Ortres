use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `offerChildTaskDeliveries`.
    pub(crate) async fn offer_child_task_deliveries(
        &self,
        parent_thread_id: &str,
        child_thread_id: &str,
    ) -> Dispatched {
        let _ = (parent_thread_id, child_thread_id);
        Err(unported_system("offerChildTaskDeliveries"))
    }
}

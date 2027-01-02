use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `offerChildTaskDeliveries`: offers again the wakes that can hold a result of this child. A
    /// task's wake lives on the run that requested it; the parent's other wakes are not this
    /// child's.
    pub(crate) async fn offer_child_task_deliveries(
        &self,
        parent_thread_id: &str,
        child_thread_id: &str,
    ) -> Dispatched {
        let tasks = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[ProjectionRecordField::Subagents],
                ProjectionRecordFilter {
                    subagent_child_thread_ids: strings(&[child_thread_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(parent_thread_id))?
            .subagents;
        let mut parent_run_ids: Vec<&str> = Vec::new();
        for task in &tasks {
            if let Some(run_id) = text(task, "runId")
                && text(task, "childThreadId") == Some(child_thread_id)
                && !parent_run_ids.contains(&run_id)
            {
                parent_run_ids.push(run_id);
            }
        }
        for parent_run_id in parent_run_ids {
            self.offer_delegated_completion_delivery(parent_thread_id, parent_run_id, None)
                .await?;
        }
        Ok(())
    }
}

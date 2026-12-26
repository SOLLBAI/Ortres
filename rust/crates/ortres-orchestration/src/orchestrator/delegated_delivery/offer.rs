use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `offerDelegatedCompletionDeliveries`.
    pub(crate) async fn offer_delegated_completion_deliveries(
        &self,
        thread_id: &str,
    ) -> Dispatched {
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(thread_id))?;
        for run in &projection.runs {
            if !run["delegatedCompletion"]["delivery"].is_null() {
                self.offer_delegated_completion_delivery(thread_id, required(run, "id"))
                    .await?;
            }
        }
        Ok(())
    }

    /// `offerDelegatedCompletionDelivery`.
    pub(crate) async fn offer_delegated_completion_delivery(
        &self,
        thread_id: &str,
        parent_run_id: &str,
    ) -> Dispatched {
        let _ = (thread_id, parent_run_id);
        Err(unported_system("offerDelegatedCompletionDelivery"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `finalizeDelegatedCompletionDelivery`. Ordinary turns do not own a delegated delivery, so
    /// this reads just their input first.
    pub(crate) async fn finalize_delegated_completion_delivery(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Dispatched {
        let message = self
            .projection_store
            .get_run_message(thread_id, run_id)
            .await
            .map_err(projection_error(thread_id))?;
        match message {
            Some(message) if message.get("delegatedCompletion").is_some() => {
                self.finalize_delivery(thread_id, run_id, &message).await
            }
            _ => Ok(()),
        }
    }

    /// The rest of `finalizeDelegatedCompletionDelivery`; `message` has a `delegatedCompletion`.
    async fn finalize_delivery(
        &self,
        thread_id: &str,
        run_id: &str,
        message: &Value,
    ) -> Dispatched {
        let _ = (thread_id, run_id, message);
        Err(unported_system("finalizeDelegatedCompletionDelivery"))
    }
}

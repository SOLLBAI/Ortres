use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunRetry`.
    pub(crate) async fn dispatch_prepared_run_retry(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchPreparedRunRetry"))
    }
}

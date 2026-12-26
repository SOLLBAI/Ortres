use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunProgress`.
    pub(crate) async fn dispatch_prepared_run_progress(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchPreparedRunProgress"))
    }
}

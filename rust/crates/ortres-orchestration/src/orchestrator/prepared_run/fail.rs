use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunFail`.
    pub(crate) async fn dispatch_prepared_run_fail(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchPreparedRunFail"))
    }
}

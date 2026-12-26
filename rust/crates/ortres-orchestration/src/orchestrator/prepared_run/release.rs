use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunRelease`.
    pub(crate) async fn dispatch_prepared_run_release(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchPreparedRunRelease"))
    }
}

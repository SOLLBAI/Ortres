use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchQueuedRunEdit`.
    pub(crate) async fn dispatch_queued_run_edit(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchQueuedRunEdit"))
    }
}

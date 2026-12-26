use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchQueuedRunReorder`.
    pub(crate) async fn dispatch_queued_run_reorder(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchQueuedRunReorder"))
    }
}

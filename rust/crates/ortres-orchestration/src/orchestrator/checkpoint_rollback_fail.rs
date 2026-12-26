use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCheckpointRollbackFail`.
    pub(crate) async fn dispatch_checkpoint_rollback_fail(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchCheckpointRollbackFail"))
    }
}

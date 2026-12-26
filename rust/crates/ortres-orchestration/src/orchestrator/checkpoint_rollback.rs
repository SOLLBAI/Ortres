use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCheckpointRollback`.
    pub(crate) async fn dispatch_checkpoint_rollback(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchCheckpointRollback"))
    }
}

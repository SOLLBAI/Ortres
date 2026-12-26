use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchQueuedMessagePromoteToSteer`.
    pub(crate) async fn dispatch_queued_message_promote_to_steer(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let _ = (events, effects);
        Err(unported(command, "dispatchQueuedMessagePromoteToSteer"))
    }
}

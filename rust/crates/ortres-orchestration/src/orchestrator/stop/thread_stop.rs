use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadStop`.
    pub(crate) async fn dispatch_thread_stop(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let _ = (events, effects);
        Err(unported(command, "dispatchThreadStop"))
    }
}

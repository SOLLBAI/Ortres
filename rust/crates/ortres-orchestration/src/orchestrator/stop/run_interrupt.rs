use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRunInterrupt`.
    pub(crate) async fn dispatch_run_interrupt(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let _ = (events, effects);
        Err(unported(command, "dispatchRunInterrupt"))
    }
}

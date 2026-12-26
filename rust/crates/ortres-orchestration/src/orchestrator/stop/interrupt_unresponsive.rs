use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchInterruptUnresponsive`.
    pub(crate) async fn dispatch_interrupt_unresponsive(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchInterruptUnresponsive"))
    }
}

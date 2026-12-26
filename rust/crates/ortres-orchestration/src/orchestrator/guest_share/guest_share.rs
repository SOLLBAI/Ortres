use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchGuestShare`.
    pub(crate) async fn dispatch_guest_share(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchGuestShare"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchProviderSessionDetach`.
    pub(crate) async fn dispatch_provider_session_detach(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchProviderSessionDetach"))
    }
}

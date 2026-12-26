use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchLinkRequestRecord`.
    pub(crate) async fn dispatch_link_request_record(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchLinkRequestRecord"))
    }
}

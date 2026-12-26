use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchBackgroundWorkSettle`.
    pub(crate) async fn dispatch_background_work_settle(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchBackgroundWorkSettle"))
    }
}

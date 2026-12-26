use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCreatedThreadRecord`.
    pub(crate) async fn dispatch_created_thread_record(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchCreatedThreadRecord"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchDelegatedTaskRequest`.
    pub(crate) async fn dispatch_delegated_task_request(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchDelegatedTaskRequest"))
    }
}

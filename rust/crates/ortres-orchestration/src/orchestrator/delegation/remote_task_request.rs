use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskRequest`.
    pub(crate) async fn dispatch_remote_delegated_task_request(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchRemoteDelegatedTaskRequest"))
    }
}

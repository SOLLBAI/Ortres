use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskComplete`.
    pub(crate) async fn dispatch_remote_delegated_task_complete(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchRemoteDelegatedTaskComplete"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskStop`.
    pub(crate) async fn dispatch_remote_delegated_task_stop(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchRemoteDelegatedTaskStop"))
    }
}

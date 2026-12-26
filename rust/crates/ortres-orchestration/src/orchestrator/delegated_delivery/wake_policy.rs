use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchDelegatedTaskWakePolicy`.
    pub(crate) async fn dispatch_delegated_task_wake_policy(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        let _ = events;
        Err(unported(command, "dispatchDelegatedTaskWakePolicy"))
    }
}

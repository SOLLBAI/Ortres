use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchDelegatedTaskCompletionDeliveryResolution`.
    pub(crate) async fn dispatch_delegated_task_completion_delivery_resolution(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        let _ = events;
        Err(unported(
            command,
            "dispatchDelegatedTaskCompletionDeliveryResolution",
        ))
    }
}

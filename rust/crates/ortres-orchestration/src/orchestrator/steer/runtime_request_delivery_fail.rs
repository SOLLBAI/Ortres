use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRuntimeRequestDeliveryFail`.
    pub(crate) async fn dispatch_runtime_request_delivery_fail(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchRuntimeRequestDeliveryFail"))
    }
}

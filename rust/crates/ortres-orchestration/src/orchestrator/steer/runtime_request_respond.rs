use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRuntimeRequestRespond`.
    pub(crate) fn dispatch_runtime_request_respond<'a>(
        &'a self,
        command: &'a Value,
        events: &'a mut Events,
        effects: &'a mut Effects,
    ) -> BoxFuture<'a, Dispatched> {
        Box::pin(async move {
            let _ = (events, effects);
            Err(unported(command, "dispatchRuntimeRequestRespond"))
        })
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchSecretRequestRecord`.
    pub(crate) async fn dispatch_secret_request_record(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchSecretRequestRecord"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRunOutputSubmit`.
    pub(crate) async fn dispatch_run_output_submit(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchRunOutputSubmit"))
    }
}

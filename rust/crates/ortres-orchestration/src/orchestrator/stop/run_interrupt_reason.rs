use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `runInterruptReason`.
    pub(crate) async fn run_interrupt_reason(
        &self,
        command: &Value,
        events: &Events,
        run_id: &str,
    ) -> Dispatched<Option<String>> {
        let _ = (events, run_id);
        Err(unported(command, "runInterruptReason"))
    }
}

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7465–7497: whether the run that a restart cut short is still the thread's latest work. The
    /// command has a `restartContinuationOfRunId`.
    pub(super) async fn restart_continuation_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let _ = projection;
        Err(unported(
            command,
            "dispatchMessage: restartContinuationOfRunId",
        ))
    }
}

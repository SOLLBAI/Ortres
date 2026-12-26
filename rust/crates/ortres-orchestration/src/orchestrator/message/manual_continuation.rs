use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7404–7425: refuses to resume a run that the thread moved on from. The command has a
    /// `manualContinuationOfRunId`.
    pub(super) fn check_manual_continuation(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched {
        let _ = projection;
        Err(unported(
            command,
            "dispatchMessage: manualContinuationOfRunId",
        ))
    }
}

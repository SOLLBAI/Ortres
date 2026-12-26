use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7426–7463: whether the thread still waits for its usage limit to end. When not, it emits
    /// what TypeScript emits there, and the command ends. The command has a
    /// `usageLimitContinuationOfRunId`.
    pub(super) fn usage_limit_continuation_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        events: &mut Events,
    ) -> Dispatched<bool> {
        let _ = (projection, events);
        Err(unported(
            command,
            "dispatchMessage: usageLimitContinuationOfRunId",
        ))
    }
}

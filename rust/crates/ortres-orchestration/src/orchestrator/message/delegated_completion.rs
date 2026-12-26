use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7823–7864: the `delegatedCompletion` of the message, `{parentRunId, generation, taskIds}`.
    /// The command has one.
    pub(super) fn message_delegated_completion(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: &DispatchMode,
    ) -> Dispatched<Value> {
        let _ = (projection, dispatch_mode);
        Err(unported(command, "dispatchMessage: delegatedCompletion"))
    }
}

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7928–7985: steers a delegated task's result or question, or a command notice, into the
    /// running turn. The command has a `notification` or a `delegatedCompletion`.
    pub(super) async fn steer_notice(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        delegated_completion: Option<&Value>,
        dispatch_mode: DispatchMode,
    ) -> Dispatched<DispatchMode> {
        let _ = (projection, delegated_completion, dispatch_mode);
        Err(unported(command, "dispatchMessage: steer a notice"))
    }
}

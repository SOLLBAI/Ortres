use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7774–7805: a goal command never joins a running turn. `goal_command` is what
    /// [`parse_goal_command`] read, for a provider that runs `/goal` natively.
    pub(super) async fn choose_goal_mode(
        &self,
        command: &Value,
        goal_command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        queued_run_stop: &mut Option<QueuedRunStop>,
    ) -> Dispatched<DispatchMode> {
        let _ = (goal_command, projection, dispatch_mode, queued_run_stop);
        Err(unported(command, "dispatchMessage: goal command"))
    }
}

use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7865–7927: a steer that switches provider, or a restart that the provider cannot do, runs
    /// as the next turn. `dispatch_mode` is `steer_active` or `restart_active`.
    pub(super) async fn wait_for_turn(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        queued_run_stop: &mut Option<QueuedRunStop>,
    ) -> Dispatched<DispatchMode> {
        let _ = (projection, dispatch_mode, queued_run_stop);
        Err(unported(command, "dispatchMessage: wait for the turn"))
    }
}

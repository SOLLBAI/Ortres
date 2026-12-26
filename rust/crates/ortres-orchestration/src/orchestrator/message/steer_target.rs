use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7665–7738: the mode of a message that would steer or restart a run which ended, which Stop
    /// reached, or behind which the same agent already queued one. `dispatch_mode` is
    /// `steer_active` or `restart_active`.
    pub(super) async fn settle_steer_target(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
    ) -> Dispatched<DispatchMode> {
        let _ = (projection, dispatch_mode);
        Err(unported(command, "dispatchMessage: steer target"))
    }
}

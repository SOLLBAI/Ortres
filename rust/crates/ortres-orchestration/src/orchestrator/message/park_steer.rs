use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:8053–8088: a steer whose run has no turn yet waits in the queue; the run it waits for goes
    /// into `steer_when_ready_run_id`. `dispatch_mode` is `steer_active`.
    pub(super) async fn park_steer(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        steer_when_ready_run_id: &mut Option<String>,
    ) -> Dispatched<DispatchMode> {
        let _ = (projection, dispatch_mode, steer_when_ready_run_id);
        Err(unported(command, "dispatchMessage: park a steer"))
    }
}

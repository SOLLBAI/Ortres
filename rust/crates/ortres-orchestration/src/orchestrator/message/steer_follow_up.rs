use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7353–7378: whether a steer that its turn declined still runs. The command has a
    /// `steerFollowUpOfRunId`.
    pub(super) async fn steer_follow_up_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let _ = projection;
        Err(unported(command, "dispatchMessage: steerFollowUpOfRunId"))
    }
}

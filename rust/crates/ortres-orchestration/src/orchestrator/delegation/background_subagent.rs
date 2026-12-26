use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `backgroundSubagentOutlivesRun`: a native background subagent keeps working, and
    /// delegating, after the latest run settles.
    pub(super) async fn background_subagent_outlives_run(&self, run: &Value) -> Dispatched<bool> {
        let _ = run;
        Err(unported_system("backgroundSubagentOutlivesRun"))
    }
}

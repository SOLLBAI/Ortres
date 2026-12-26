use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct HoldStoppedThread<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub cohort_run_ids: &'a [String],
    pub now: &'a str,
}

impl Orchestrator {
    /// `holdStoppedThread`.
    pub(crate) async fn hold_stopped_thread(&self, input: HoldStoppedThread<'_>) -> Dispatched {
        Err(unported(input.command, "holdStoppedThread"))
    }
}

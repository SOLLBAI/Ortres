use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.background-work.settle`.
pub(crate) struct SettleInterruptedRun<'a> {
    pub command: &'a Value,
    pub projection: &'a ThreadRecords,
    pub provider_turn: &'a Value,
    pub events: &'a mut Events,
    pub effects: &'a mut Effects,
    pub now: &'a str,
}

impl Orchestrator {
    /// `settleInterruptedRun`.
    pub(crate) async fn settle_interrupted_run(
        &self,
        input: SettleInterruptedRun<'_>,
    ) -> Dispatched {
        Err(unported(input.command, "settleInterruptedRun"))
    }
}

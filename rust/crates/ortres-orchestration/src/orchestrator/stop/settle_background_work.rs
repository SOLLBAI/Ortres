use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.background-work.settle`.
pub(crate) struct SettleBackgroundWork<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub stopped_provider_thread_id: Option<&'a str>,
    pub through_run_ordinal: i64,
    pub now: &'a str,
}

impl Orchestrator {
    /// `settleBackgroundWork`.
    pub(crate) async fn settle_background_work(
        &self,
        input: SettleBackgroundWork<'_>,
    ) -> Dispatched {
        Err(unported(input.command, "settleBackgroundWork"))
    }
}

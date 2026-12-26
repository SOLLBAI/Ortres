use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct CancelIdleOrphans<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
}

impl Orchestrator {
    /// `cancelIdleOrphans`.
    pub(crate) async fn cancel_idle_orphans(&self, input: CancelIdleOrphans<'_>) -> Dispatched {
        Err(unported(input.command, "cancelIdleOrphans"))
    }
}

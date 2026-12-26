use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct MarkStoppedRun<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub thread: &'a Value,
    pub run: &'a Value,
    pub now: &'a str,
}

impl Orchestrator {
    /// `markStoppedRun`.
    pub(crate) async fn mark_stopped_run(&self, input: MarkStoppedRun<'_>) -> Dispatched {
        Err(unported(input.command, "markStoppedRun"))
    }
}

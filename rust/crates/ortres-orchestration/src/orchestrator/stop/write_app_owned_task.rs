use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt`, a `thread.stop` or a `subagent.stop`.
pub(crate) struct WriteAppOwnedTask<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub task: &'a Value,
    pub nodes: &'a [Value],
    pub turn_items: &'a [Value],
    pub now: &'a str,
}

impl Orchestrator {
    /// `writeAppOwnedTask`.
    pub(crate) async fn write_app_owned_task(&self, input: WriteAppOwnedTask<'_>) -> Dispatched {
        Err(unported(input.command, "writeAppOwnedTask"))
    }
}

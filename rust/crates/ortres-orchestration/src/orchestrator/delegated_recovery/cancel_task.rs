use crate::orchestrator::prelude::*;

/// `command` is the child's `thread.stop`.
pub(crate) struct CancelDelegatedTask<'a> {
    pub parent_thread_id: &'a str,
    pub task_id: &'a str,
    pub command: &'a Value,
    pub stop_descendants: StopDescendants<'a>,
}

impl Orchestrator {
    /// `cancelDelegatedTask`.
    pub(crate) async fn cancel_delegated_task(&self, input: CancelDelegatedTask<'_>) -> Dispatched {
        Err(unported(input.command, "cancelDelegatedTask"))
    }
}

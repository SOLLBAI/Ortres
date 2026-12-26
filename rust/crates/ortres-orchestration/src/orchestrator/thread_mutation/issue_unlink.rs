use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.issue.unlink` of `dispatchThreadMutation`.
    pub(super) async fn thread_issue_unlink(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (thread, events, effects);
        Err(unported(command, "dispatchThreadMutation"))
    }
}

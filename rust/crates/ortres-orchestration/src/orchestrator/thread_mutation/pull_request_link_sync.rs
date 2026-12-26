use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request-link.sync` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_link_sync(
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

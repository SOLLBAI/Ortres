use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request.watch` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_watch(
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

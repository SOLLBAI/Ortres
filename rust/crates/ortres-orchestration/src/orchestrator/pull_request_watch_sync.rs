use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPullRequestWatchSync`.
    pub(crate) async fn dispatch_pull_request_watch_sync(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchPullRequestWatchSync"))
    }
}

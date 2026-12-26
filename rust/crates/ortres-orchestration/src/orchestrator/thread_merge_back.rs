use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadMergeBack`.
    pub(crate) async fn dispatch_thread_merge_back(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchThreadMergeBack"))
    }
}

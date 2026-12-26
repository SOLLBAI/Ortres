use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadFork`.
    pub(crate) async fn dispatch_thread_fork(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchThreadFork"))
    }
}

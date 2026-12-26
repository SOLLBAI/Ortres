use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `recoverDelegatedTasks`.
    pub(crate) async fn recover_delegated_tasks(&self) -> Dispatched {
        Err(unported_system("recoverDelegatedTasks"))
    }
}

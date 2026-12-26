use crate::orchestrator::prelude::*;

/// The options of `recoverDelegatedTask`.
pub(crate) struct RecoverDelegatedTask<'a> {
    pub source_run_id: Option<&'a str>,
    pub completed_run_id: Option<&'a str>,
}

impl Orchestrator {
    /// `recoverDelegatedTask`.
    pub(crate) async fn recover_delegated_task(
        &self,
        thread_id: &str,
        options: RecoverDelegatedTask<'_>,
    ) -> Dispatched {
        let _ = (thread_id, options);
        Err(unported_system("recoverDelegatedTask"))
    }
}

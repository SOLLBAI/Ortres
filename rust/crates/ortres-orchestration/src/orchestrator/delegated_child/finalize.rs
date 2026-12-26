use crate::orchestrator::prelude::*;

/// The options of `finalizeAppOwnedSubagent`.
pub(crate) struct FinalizeAppOwnedSubagent<'a> {
    pub settled_continuation_of: Option<&'a str>,
    pub sync_run_id: Option<&'a str>,
}

impl Orchestrator {
    /// `finalizeAppOwnedSubagent`.
    pub(crate) async fn finalize_app_owned_subagent(
        &self,
        child_thread_id: &str,
        options: FinalizeAppOwnedSubagent<'_>,
    ) -> Dispatched {
        let _ = (child_thread_id, options);
        Err(unported_system("finalizeAppOwnedSubagent"))
    }
}

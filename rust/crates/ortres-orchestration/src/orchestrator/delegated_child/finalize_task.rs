use ortres_store::control_reads::contexts::DelegatedChildControlRecords;

use crate::orchestrator::prelude::*;

/// The options of `finalizeAppOwnedSubagentTask`.
pub(crate) struct FinalizeAppOwnedSubagentTask<'a> {
    pub settled_continuation_of: Option<&'a str>,
    pub sync_run_id: Option<&'a str>,
    pub task: &'a Value,
    pub result_run: Option<&'a Value>,
}

impl Orchestrator {
    /// `finalizeAppOwnedSubagentTask`.
    pub(crate) async fn finalize_app_owned_subagent_task(
        &self,
        child_controls: &DelegatedChildControlRecords,
        options: FinalizeAppOwnedSubagentTask<'_>,
    ) -> Dispatched {
        let _ = (child_controls, options);
        Err(unported_system("finalizeAppOwnedSubagentTask"))
    }
}

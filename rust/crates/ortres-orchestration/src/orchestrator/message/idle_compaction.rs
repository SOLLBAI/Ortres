use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:7499–7526: whether the thread is still idle. The command has the `idleCompaction`
    /// `beforeCacheExpires`, and `projection` is the whole thread.
    pub(super) fn idle_compaction_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let _ = projection;
        Err(unported(command, "dispatchMessage: idleCompaction"))
    }
}

use crate::orchestrator::prelude::*;

/// `dying` are `DyingNativeSubagent` records.
pub(crate) struct EndNativeSubagentTrees<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub dying: &'a [Value],
    pub child_thread_ids: &'a mut Vec<String>,
    pub now: &'a str,
}

impl Orchestrator {
    /// `endNativeSubagentTrees`.
    pub(crate) async fn end_native_subagent_trees(
        &self,
        input: EndNativeSubagentTrees<'_>,
    ) -> Dispatched {
        Err(unported(input.command, "endNativeSubagentTrees"))
    }
}

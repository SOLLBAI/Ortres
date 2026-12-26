use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchSubagentStop`.
    pub(crate) async fn dispatch_subagent_stop(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchSubagentStop"))
    }
}

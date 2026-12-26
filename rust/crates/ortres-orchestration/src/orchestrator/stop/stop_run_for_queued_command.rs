use crate::orchestrator::prelude::*;

/// `command` is a `message.dispatch` or a `queued-message.promote-to-steer`.
pub(crate) struct StopRunForQueuedCommand<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub effects: &'a mut Effects,
    pub projection: &'a ThreadRecords,
    pub queued_run_id: &'a str,
    pub target_run_id: Option<&'a str>,
    pub reason: &'a str,
    pub now: &'a str,
}

impl Orchestrator {
    /// `stopRunForQueuedCommand`.
    pub(crate) async fn stop_run_for_queued_command(
        &self,
        input: StopRunForQueuedCommand<'_>,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        Err(unported(input.command, "stopRunForQueuedCommand"))
    }
}

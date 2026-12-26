use crate::orchestrator::message::ChosenDispatch;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:8175–8532: queues the message behind `queue_behind_run`.
    pub(super) async fn queue_message(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        queue_behind_run: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let _ = (chosen, queue_behind_run, events, effects);
        Err(unported(command, "dispatchMessage: queue"))
    }
}

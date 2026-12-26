use crate::orchestrator::message::{ChosenDispatch, MessageStart};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:9041–10077: starts a run that continues a fork, takes in a merge, or is handed the
    /// thread's history because its provider changed.
    pub(super) async fn start_message_with_handoff(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        start: &MessageStart,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (chosen, start, events, effects);
        Err(unported(command, "dispatchMessage: start with a handoff"))
    }
}

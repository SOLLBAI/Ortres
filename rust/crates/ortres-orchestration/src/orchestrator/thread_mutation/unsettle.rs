use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.unsettle` of `dispatchThreadMutation`.
    pub(super) async fn thread_unsettle(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (thread, events, effects);
        Err(unported(command, "dispatchThreadMutation"))
    }
}

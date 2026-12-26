use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pin` of `dispatchThreadMutation`.
    pub(super) async fn thread_pin(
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

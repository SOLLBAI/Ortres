use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.active.reorder` of `dispatchThreadMutation`.
    pub(super) async fn thread_active_reorder(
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

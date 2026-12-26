use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.auto-settle.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_auto_settle_set(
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

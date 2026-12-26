use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.interaction-mode.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_interaction_mode_set(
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

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.title.regeneration.complete` of `dispatchThreadMutation`.
    pub(super) async fn thread_title_regeneration_complete(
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

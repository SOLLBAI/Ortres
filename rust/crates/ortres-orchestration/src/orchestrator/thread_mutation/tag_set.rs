use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.tag.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_tag_set(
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

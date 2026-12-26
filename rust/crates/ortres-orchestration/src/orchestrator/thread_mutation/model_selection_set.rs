use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.model-selection.set` and `provider.switch` of `dispatchThreadMutation`.
    pub(super) async fn thread_model_selection_set(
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

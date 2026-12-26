use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadUserInputDismiss`.
    pub(crate) async fn dispatch_thread_user_input_dismiss(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = (events, effects);
        Err(unported(command, "dispatchThreadUserInputDismiss"))
    }
}

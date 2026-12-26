use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchNotificationAccepted`.
    pub(crate) async fn dispatch_notification_accepted(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        let _ = events;
        Err(unported(command, "dispatchNotificationAccepted"))
    }
}

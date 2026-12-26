use crate::orchestrator::delegated_delivery::accept::AcceptDelegatedCompletionDelivery;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchNotificationAccepted`: the provider took the message. Answers the run whose
    /// row changes only in its `delegatedCompletion`.
    pub(crate) async fn dispatch_notification_accepted(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        let thread_id = required(command, "threadId");
        let projection = self
            .get_projection_with_pending_events(thread_id, events, None)
            .await?;
        let now = self.now();
        let parent_run_id = self
            .accept_delegated_completion_delivery(AcceptDelegatedCompletionDelivery {
                command,
                events,
                projection: &projection,
                message_id: required(command, "messageId"),
                now: &now,
            })
            .await?;
        if parent_run_id.is_none() {
            self.emit(
                events,
                command,
                json!({
                    "type": "thread.metadata-updated",
                    "threadId": thread_id,
                    "occurredAt": now,
                    "payload": projection.thread,
                }),
            );
        }
        Ok(parent_run_id)
    }
}

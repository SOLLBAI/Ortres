use crate::guest_share_decider::decide_guest_message_send;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `emitGuestMessageSent`.
    pub(crate) async fn emit_guest_message_sent(
        &self,
        command: &Value,
        guest_message_id: &str,
        thread: &Value,
        events: &mut Events,
    ) -> Dispatched<GuestSend> {
        let now = self.now();
        let (updated, text, guest) = decide_guest_message_send(thread, guest_message_id, &now)
            .map_err(|cause| dispatch_error(command, cause))?;
        self.emit(
            events,
            command,
            json!({
                "type": "thread.guest-share-updated",
                "threadId": command["threadId"],
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": updated,
            }),
        );
        Ok(GuestSend { text, guest })
    }
}

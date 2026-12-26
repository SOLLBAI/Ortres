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
        let _ = (guest_message_id, thread, events);
        Err(unported(command, "emitGuestMessageSent"))
    }
}

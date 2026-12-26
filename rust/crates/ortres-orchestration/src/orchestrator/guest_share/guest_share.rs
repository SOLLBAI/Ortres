use crate::guest_share_decider::decide_guest_share_command;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchGuestShare`.
    pub(crate) async fn dispatch_guest_share(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let projection = self
            .projection_store
            .get_thread_records(thread_id, &[], ProjectionRecordFilter::default())
            .await
            .map_err(projection_error(thread_id))?;
        let thread = projection.thread;
        let now = self.now();
        let decided = if thread["deletedAt"].is_null() {
            decide_guest_share_command(&thread, command, &now)
        } else {
            Err(format!("Thread {thread_id} is deleted."))
        };
        let decided = decided.map_err(|cause| dispatch_error(command, cause))?;
        if decided == thread {
            return Ok(());
        }
        self.emit(
            events,
            command,
            json!({
                "type": "thread.guest-share-updated",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": decided,
            }),
        );
        self.release_guest_attachments(
            command,
            thread.get("guestShare"),
            decided.get("guestShare"),
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;

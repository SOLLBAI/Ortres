use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pin.reorder` of `dispatchThreadMutation`.
    pub(super) async fn thread_pin_reorder(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        // A raced request after an unpin must not restore the cleared pin.
        if thread["pinnedAt"].is_null() {
            let thread_id = required(command, "threadId");
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is not pinned and cannot be reordered."),
            ));
        }
        let now = self.now();
        let mut updated = spread(thread, json!({"pinOrderKey": command["orderKey"]}));
        if thread["pinOrderKey"] != command["orderKey"] {
            updated["updatedAt"] = json!(now);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.pin-reordered",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;

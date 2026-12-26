use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.active.reorder` of `dispatchThreadMutation`.
    pub(super) async fn thread_active_reorder(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        if !thread["pinnedAt"].is_null() || text(thread, "settledOverride") == Some("settled") {
            let thread_id = required(command, "threadId");
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is not active and cannot be reordered."),
            ));
        }
        let now = self.now();
        let updated = spread(thread, json!({"activeOrderKey": command["orderKey"]}));
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.active-reordered",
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

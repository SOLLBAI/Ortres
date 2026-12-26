use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.unarchive` of `dispatchThreadMutation`.
    pub(super) async fn thread_unarchive(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        if thread["archivedAt"].is_null() {
            let thread_id = required(command, "threadId");
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is not archived."),
            ));
        }
        let now = self.now();
        let updated = spread(thread, json!({"archivedAt": null, "updatedAt": now}));
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.unarchived",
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

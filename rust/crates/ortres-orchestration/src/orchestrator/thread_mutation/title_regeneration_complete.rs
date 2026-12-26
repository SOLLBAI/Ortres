use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.title.regeneration.complete` of `dispatchThreadMutation`.
    pub(super) async fn thread_title_regeneration_complete(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let mut updated = thread.clone();
        // A marker that was cleared or re-armed since leaves the thread as it is.
        if thread["titleRegeneration"]["requestId"] == command["requestId"] {
            updated = spread(thread, json!({"titleRegeneration": null, "updatedAt": now}));
            if let Some(title) = command.get("title") {
                updated = spread(&updated, json!({"title": title, "titleRenamed": false}));
            }
            if let Some(outcome) = command.get("outcome") {
                let changes = json!({"requestId": command["requestId"], "completedAt": now});
                updated["lastTitleRegeneration"] = spread(outcome, changes);
            }
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.metadata-updated",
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

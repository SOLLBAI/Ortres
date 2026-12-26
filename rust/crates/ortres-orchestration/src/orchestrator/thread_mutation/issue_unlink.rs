use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.issue.unlink` of `dispatchThreadMutation`.
    pub(super) async fn thread_issue_unlink(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let mut links = list(thread, "issues").to_vec();
        let mut updated = thread.clone();
        if let Some(existing) = links
            .iter()
            .position(|link| thread_issue_keys_equal(link, command))
        {
            links.remove(existing);
            updated = spread(thread, json!({"issues": links, "updatedAt": now}));
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.issue-synced",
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

use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.tag.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_tag_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let tag = &command["tag"];
        let mut tags = list(thread, "tags").to_vec();
        if command["tagged"] != true {
            tags.retain(|current| current != tag);
        } else if !tags.contains(tag) {
            tags.push(tag.clone());
        }
        let updated = spread(thread, json!({"tags": tags}));
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.tags-updated",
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

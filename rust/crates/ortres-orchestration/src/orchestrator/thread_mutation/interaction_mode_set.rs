use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.interaction-mode.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_interaction_mode_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let changes = json!({"interactionMode": command["interactionMode"], "updatedAt": now});
        let updated = spread(thread, changes);
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.interaction-mode-updated",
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

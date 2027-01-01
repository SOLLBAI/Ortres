use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.unsnooze` of `dispatchThreadMutation`.
    pub(super) async fn thread_unsnooze(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        let woke = is_snoozed(thread);
        let mut updated = spread(
            thread,
            woke_snooze(thread, json!({"snoozedUntil": null, "snoozedAt": null})),
        );
        if woke {
            updated = spread(&updated, json!({"lastSnoozeWakeAt": now, "updatedAt": now}));
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.unsnoozed",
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

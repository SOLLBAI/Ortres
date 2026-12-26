use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.auto-settle.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_auto_settle_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        let enabled = command["enabled"] == true;
        let disabled_at = &thread["autoSettleDisabledAt"];
        let mut updated = spread(
            thread,
            json!({"autoSettleDisabledAt": if enabled {
                Value::Null
            } else if disabled_at.is_null() {
                json!(now)
            } else {
                disabled_at.clone()
            }}),
        );
        if enabled != disabled_at.is_null() {
            updated["updatedAt"] = json!(now);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.auto-settle-set",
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

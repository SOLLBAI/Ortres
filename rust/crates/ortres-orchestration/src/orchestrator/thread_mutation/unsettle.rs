use super::shared::{UpdatedThread, encoded_time, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.unsettle` of `dispatchThreadMutation`.
    pub(super) async fn thread_unsettle(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        // Undo of a settle restores the Active anchor the settle cleared.
        let restored = match command.get("restoreUnsettledAt") {
            None => None,
            Some(Value::Null) => Some(Value::Null),
            Some(anchor) => {
                let anchor = anchor.as_str().unwrap_or_default();
                let Some(time) = encoded_time(anchor) else {
                    let thread_id = required(command, "threadId");
                    return Err(dispatch_error(
                        command,
                        format!("Thread {thread_id} unsettle anchor {anchor} is not a valid time."),
                    ));
                };
                Some(Value::String(time))
            }
        };
        let already_active = text(thread, "settledOverride") == Some("active");
        let unsettled_at = if already_active {
            thread["unsettledAt"].clone()
        } else {
            restored.unwrap_or_else(|| json!(now))
        };
        let mut updated = spread(
            thread,
            json!({
                "settledOverride": "active",
                "settledAt": null,
                "unsettledAt": unsettled_at,
            }),
        );
        if !already_active {
            updated["updatedAt"] = json!(now);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.unsettled",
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

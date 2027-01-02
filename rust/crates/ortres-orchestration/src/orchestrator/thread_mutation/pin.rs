use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pin` of `dispatchThreadMutation`.
    pub(super) async fn thread_pin(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        let already_pinned = !thread["pinnedAt"].is_null();
        let settled = text(thread, "settledOverride") == Some("settled");
        let snoozed = is_snoozed(thread);
        let mut updated = spread(
            thread,
            woke_snooze(thread, json!({"snoozedUntil": null, "snoozedAt": null})),
        );
        if !already_pinned {
            updated["pinnedAt"] = json!(now);
            if let Some(order_key) = command.get("orderKey") {
                updated["pinOrderKey"] = order_key.clone();
            }
        }
        if settled {
            let changes =
                json!({"settledOverride": "active", "settledAt": null, "unsettledAt": now});
            updated = spread(&updated, changes);
        }
        if snoozed {
            updated["lastSnoozeWakeAt"] = json!(now);
        }
        if !already_pinned || settled || snoozed {
            updated["updatedAt"] = json!(now);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.pinned",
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

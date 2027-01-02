use ortres_store::payload_scalars::format_iso_millis;

use crate::orchestrator::prelude::*;
use crate::orchestrator::projection_in_memory::apply_to_projection;

impl Orchestrator {
    /// Emits `event` and applies it to `projection`, as `dispatchMessage` does before it decides.
    pub(super) fn emit_and_apply(
        &self,
        command: &Value,
        events: &mut Events,
        projection: ThreadRecords,
        event: Value,
    ) -> ThreadRecords {
        let event = self.make_event(command, event);
        let hosts = self.services.change_request_hosts.as_ref();
        let projection = apply_to_projection(projection, &event, hosts);
        events.push(event);
        projection
    }

    /// O:7528–7605: a message marks a thread as read for the first time, and ends its settled and
    /// snoozed states.
    pub(super) fn awaken_thread(
        &self,
        command: &Value,
        mut projection: ThreadRecords,
        events: &mut Events,
    ) -> ThreadRecords {
        let thread_id = required(command, "threadId");
        let changed = |event_type: &str, thread: &Value, now: &str, changes: Value| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(thread, changes),
            })
        };
        if projection.thread["lastVisitedAt"].is_null() && !is_native_maintenance_command(command) {
            let now = self.services.clock.now();
            // Null keeps imported history read. The first fresh dispatch establishes a read
            // watermark so its completion can be unread on every client. Offset it so a completion
            // in the same millisecond is still unread.
            let event = changed(
                "thread.metadata-updated",
                &projection.thread,
                &format_iso_millis(now),
                json!({"lastVisitedAt": format_iso_millis(now - 1)}),
            );
            projection = self.emit_and_apply(command, events, projection, event);
        }
        if !projection.thread["settledOverride"].is_null() {
            let now = self.now();
            let unsettled_at = if projection.thread["settledOverride"] == "active" {
                projection.thread["unsettledAt"].clone()
            } else {
                json!(now)
            };
            let event = changed(
                "thread.unsettled",
                &projection.thread,
                &now,
                json!({
                    "settledOverride": null,
                    "settledAt": null,
                    "unsettledAt": unsettled_at,
                    "updatedAt": now,
                }),
            );
            projection = self.emit_and_apply(command, events, projection, event);
        }
        // Background wakes and delegated completions continue work the user already snoozed, so
        // only a message someone actually sent ends the snooze.
        let automatic_wake =
            command.get("notification").is_some() || command.get("delegatedCompletion").is_some();
        if is_snoozed(&projection.thread) && !automatic_wake {
            let now = self.now();
            let event = changed(
                "thread.unsnoozed",
                &projection.thread,
                &now,
                woke_snooze(
                    &projection.thread,
                    json!({"snoozedUntil": null, "snoozedAt": null, "updatedAt": now}),
                ),
            );
            projection = self.emit_and_apply(command, events, projection, event);
        }
        projection
    }
}

use ortres_shared::date_parse::date_parse;
use ortres_store::payload_scalars::format_iso_millis;

use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.mark-unread` of `dispatchThreadMutation`.
    pub(super) async fn thread_mark_unread(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let shell = self
            .projection_store
            .get_thread_shell(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let Some(completed_at) = shell
            .as_ref()
            .and_then(|shell| text(shell, "latestRunCompletedAt"))
            .and_then(date_parse)
        else {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} has no completed run to mark unread."),
            ));
        };
        let now = self.now();
        let mut updated = spread(
            thread,
            json!({"lastVisitedAt": format_iso_millis(completed_at - 1)}),
        );
        // Retire the wake before rewinding the visit, preserving its settlement timer.
        let snoozed_until = text(thread, "snoozedUntil").and_then(date_parse);
        if snoozed_until.is_some() && snoozed_until <= date_parse(&now) {
            let changes = woke_snooze(
                thread,
                json!({
                    "snoozedUntil": null,
                    "snoozedAt": null,
                    "lastSnoozeWakeAt": thread["snoozedUntil"],
                }),
            );
            updated = spread(&updated, changes);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.marked-unread",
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

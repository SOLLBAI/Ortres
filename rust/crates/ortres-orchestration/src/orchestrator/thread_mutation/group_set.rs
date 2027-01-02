use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.group.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_group_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let current = thread.get("group").cloned().unwrap_or(Value::Null);
        if let Some(expected) = command.get("expectedGroup") {
            let expected = if expected.is_null() {
                Value::Null
            } else {
                expected.clone()
            };
            if expected != current {
                return Err(dispatch_error(
                    command,
                    "This thread's group changed. Try again.",
                ));
            }
        }
        let group = if command["group"].is_null() {
            Value::Null
        } else {
            command["group"].clone()
        };
        let updated = spread(thread, json!({"group": group}));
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

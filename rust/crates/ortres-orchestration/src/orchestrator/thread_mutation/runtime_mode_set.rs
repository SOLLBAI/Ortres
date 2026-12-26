use super::shared::{DetachReason, UpdatedThread, is_live_session};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.runtime-mode.set` of `dispatchThreadMutation`.
    pub(super) async fn thread_runtime_mode_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let context = self
            .projection_store
            .get_thread_provider_context(required(command, "threadId"), None)
            .await
            .map_err(map_dispatch_error(command))?;
        let live_sessions: Vec<Value> = context
            .provider_sessions
            .iter()
            .filter(|session| {
                session["capabilities"]["sessions"]["supportsRuntimeModeSwitchInSession"] != true
            })
            .filter(is_live_session)
            .cloned()
            .collect();
        self.refuse_live_background_work(command, &live_sessions)
            .await?;
        let now = self.now();
        let changes = json!({"runtimeMode": command["runtimeMode"], "updatedAt": now});
        let updated = spread(thread, changes);
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.runtime-mode-updated",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::RuntimeModeChanged,
            &now,
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;

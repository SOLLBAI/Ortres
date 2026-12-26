//! What a change of the Linked environments setting does to live sessions: they read their MCP
//! tools only once, so an idle one is loaded again.

use std::sync::Arc;

use serde_json::Value;

use super::live_sessions::{LinkedEnvironments, LiveSessionEntry, SessionRuntime};
use super::manager::Manager;

impl Manager {
    /// `readLinkedEnvironments`
    pub(super) async fn read_linked_environments(&self) -> LinkedEnvironments {
        if !self.configure_mcp {
            return LinkedEnvironments::NotConfigured;
        }
        let Some(server_settings) = &self.services.server_settings else {
            return LinkedEnvironments::NotConfigured;
        };
        match server_settings.get_settings().await {
            Ok(settings) => {
                let enabled = settings
                    .get("linkedEnvironmentsEnabled")
                    .and_then(Value::as_bool);
                LinkedEnvironments::Enabled(enabled == Some(true))
            }
            Err(_) => LinkedEnvironments::Unknown,
        }
    }

    /// `unloadForLinkedEnvironments`: a shared runtime reloads only this idle thread so the others
    /// keep their processes. It takes `thread_attachment`.
    pub(super) async fn unload_for_linked_environments(
        &self,
        runtime: &Arc<SessionRuntime>,
        thread_id: &str,
        provider_thread: &Value,
    ) {
        let Some(entry) = self.sessions.get(&runtime.provider_session_id) else {
            return;
        };
        let loaded_with = entry.linked_environments_by_thread.get(thread_id);
        if !entry.supports_multiple_provider_threads
            || loaded_with.is_none()
            || provider_thread["nativeThreadRef"].is_null()
            || !entry.runtime.can_unload_thread(provider_thread)
        {
            return;
        }
        todo!("X198: unload_for_linked_environments")
    }

    /// `releaseForLinkedEnvironments`: an exclusive runtime configures MCP at open, so it reopens
    /// once nothing would be lost. The caller holds `session_open`.
    pub(super) async fn release_for_linked_environments(
        self: &Arc<Self>,
        entry: &LiveSessionEntry,
    ) {
        let can_resume = (entry.runtime).with(|runtime| runtime.can_resume_after_restart());
        if entry.supports_multiple_provider_threads
            || can_resume.flatten() == Some(false)
            || entry.opened_with_linked_environments == LinkedEnvironments::NotConfigured
            || !entry.busy_turns.is_empty()
        {
            return;
        }
        todo!("X198: release_for_linked_environments")
    }
}

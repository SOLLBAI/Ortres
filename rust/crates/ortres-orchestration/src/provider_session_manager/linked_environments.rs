//! What a change of the Linked environments setting does to live sessions: they read their MCP
//! tools only once, so an idle one is loaded again.

use std::sync::Arc;

use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions, ProviderAdapterV2UnloadThreadInput,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::text_cause;
use super::live_sessions::{LinkedEnvironments, LiveSessionEntry, SessionRuntime};
use super::manager::Manager;
use super::release_entry::{ReleaseEntryInput, log_release_failure};
use super::thread_attachment::has_busy_turn;
use super::{Cause, ProviderSessionReleaseReason, UNLOAD_THREAD_TIMEOUT_MS};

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
        let Some(&loaded_with) = entry.linked_environments_by_thread.get(thread_id) else {
            return;
        };
        if !entry.supports_multiple_provider_threads
            || provider_thread["nativeThreadRef"].is_null()
            || !entry.runtime.can_unload_thread(provider_thread)
            || !self.linked_environments_changed_from(loaded_with).await
        {
            return;
        }
        let key = Self::thread_attachment_key(&runtime.provider_session_id, thread_id);
        let unload = self.unload_loaded_with(&entry, thread_id, provider_thread, loaded_with);
        self.thread_attachment.with_lock(key, unload).await;
    }

    /// Whether the setting is known, and not what a session or thread was loaded with.
    async fn linked_environments_changed_from(&self, loaded_with: LinkedEnvironments) -> bool {
        let current = self.read_linked_environments().await;
        matches!(current, LinkedEnvironments::Enabled(_)) && current != loaded_with
    }

    /// The caller holds the thread's `thread_attachment`.
    async fn unload_loaded_with(
        &self,
        entry: &LiveSessionEntry,
        thread_id: &str,
        provider_thread: &Value,
        loaded_with: LinkedEnvironments,
    ) {
        let provider_thread_id = provider_thread["id"].as_str().unwrap_or_default();
        if has_busy_turn(entry, provider_thread_id) {
            return;
        }
        // Unloading ends the thread's background work.
        let options = ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions {
            include_subagents: Some(true),
        };
        let probe = entry.runtime.with(|runtime| {
            runtime.has_pending_background_work_for_thread(provider_thread.clone(), Some(options))
        });
        if let Some(pending) = probe.flatten()
            && pending.await
        {
            return;
        }
        // Forget the load first so a timed-out unload still resumes natively next turn.
        let unloading = self.sessions.update_same(&entry.runtime, |latest| {
            let unloading = latest.linked_environments_by_thread.get(thread_id)
                == Some(&loaded_with)
                && !has_busy_turn(latest, provider_thread_id);
            if unloading {
                let loaded = &mut latest.loaded_provider_thread_key_by_thread;
                loaded.remove(thread_id);
            }
            unloading
        });
        if unloading != Some(true) {
            return;
        }
        let input = ProviderAdapterV2UnloadThreadInput {
            provider_thread: provider_thread.clone(),
            archive: None,
        };
        let unload = entry.runtime.with(|runtime| runtime.unload_thread(input));
        let Some(unload) = unload.flatten() else {
            return;
        };
        let cause = match self.within(UNLOAD_THREAD_TIMEOUT_MS, unload).await {
            Some(Ok(())) => {
                self.sessions.update_same(&entry.runtime, |latest| {
                    latest.linked_environments_by_thread.remove(thread_id);
                });
                return;
            }
            Some(Err(error)) => Cause::from(error),
            None => text_cause("The provider did not unload the thread in time."),
        };
        tracing::warn!(
            provider_session_id = entry.runtime.provider_session_id,
            thread_id,
            ?cause,
            "orchestration-v2.driver-session.links-unload-failed"
        );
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
        let opened_with = entry.opened_with_linked_environments;
        if !self.linked_environments_changed_from(opened_with).await {
            return;
        }
        // Any activity during these reads bumps the generation and keeps the runtime.
        let generation = entry.idle.generation();
        let probe = (entry.runtime).with(|runtime| runtime.has_pending_background_work());
        if let Some(pending) = probe.flatten()
            && pending.await
        {
            return;
        }
        let provider_session_id = &entry.runtime.provider_session_id;
        let (manager, checked) = (Arc::clone(self), entry.clone());
        let released = self.release_entry(ReleaseEntryInput {
            detail: Some("Linked environments changed; reopening the provider session.".to_owned()),
            only_if_idle_generation: Some(generation),
            // Checked under the request permit so a runless request mid-persist is not cancelled.
            keep_if: Some(Arc::new(move || {
                let (manager, checked) = (Arc::clone(&manager), checked.clone());
                Box::pin(async move { manager.has_unfinished_records(&checked).await })
            })),
            ..ReleaseEntryInput::new(
                provider_session_id,
                ProviderSessionReleaseReason::IdleTimeout,
            )
        });
        log_release_failure(provider_session_id, released.await);
    }

    /// `hasUnfinishedRecords`; an unreadable thread may have some.
    async fn has_unfinished_records(&self, entry: &LiveSessionEntry) -> bool {
        let provider_session_id = entry.runtime.provider_session_id.as_str();
        let fields = [
            ProjectionRecordField::RuntimeRequests,
            ProjectionRecordField::ProviderThreads,
        ];
        let pending = ProjectionRecordFilter {
            runtime_request_statuses: Some(vec!["pending".to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        for thread_id in &entry.attached_thread_ids {
            let records = self.get_thread_records(thread_id, &fields, &pending).await;
            let Ok(records) = records else {
                return true;
            };
            let has_live_request = records.runtime_requests.iter().any(|request| {
                let capability = &request["responseCapability"];
                capability["type"] == "live"
                    && capability["providerSessionId"] == provider_session_id
            });
            let has_background_task = records.provider_threads.iter().any(|provider_thread| {
                let tasks = provider_thread["pendingBackgroundTasks"].as_array();
                provider_thread["providerSessionId"] == provider_session_id
                    && tasks.is_some_and(|tasks| !tasks.is_empty())
            });
            if has_live_request || has_background_task {
                return true;
            }
        }
        false
    }
}

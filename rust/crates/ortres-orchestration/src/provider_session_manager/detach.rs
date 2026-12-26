//! `detach` and `otherWorkingThreads`: a thread leaves a session that others may still use.

use std::sync::Arc;

use ortres_provider::provider_adapter_input::ProviderAdapterV2InterruptInput;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2UnloadThreadInput,
};
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::text_cause;
use super::fibers::Fiber;
use super::live_sessions::{LiveSessionEntry, OrderedMap};
use super::manager::Manager;
use super::release_entry::ReleaseEntryInput;
use super::{
    Cause, DetachProviderSessionInput, ProviderSessionManagerV2Error,
    ProviderSessionManagerV2Result, ProviderSessionReleaseReason, UNLOAD_THREAD_TIMEOUT_MS,
    WORKING_RUN_STATUSES,
};

impl Manager {
    /// `detach`. It takes `thread_attachment` of each thread it unloads, one after another.
    pub(super) async fn detach(
        self: Arc<Self>,
        input: DetachProviderSessionInput,
    ) -> ProviderSessionManagerV2Result<()> {
        let provider_session_id = &input.provider_session_id;
        let thread_id = &input.thread_id;
        let revokes_mcp_credential = input.revoke_mcp_credential == Some(true);
        let provider_threads = match self.sessions.get(provider_session_id) {
            Some(entry) if entry.supports_multiple_provider_threads => {
                self.interrupt_detached_turns(&entry, thread_id).await
            }
            _ => OrderedMap::default(),
        };
        let removed =
            self.remove_detached_thread(provider_session_id, thread_id, revokes_mcp_credential);
        if let Some((_, idle_unload_fibers)) = &removed {
            for fiber in idle_unload_fibers {
                fiber.interrupt().await;
            }
        }
        // Plain detaches preserve credentials held by live shared providers across workspace
        // handoffs.
        if revokes_mcp_credential {
            self.clear_mcp_session(thread_id, None).await;
        }
        let Some((detached, _)) = removed else {
            return Ok(());
        };
        let shared = detached.supports_multiple_provider_threads;
        if !shared && detached.attached_thread_ids.is_empty() {
            let reason = ProviderSessionReleaseReason::ManualShutdown;
            let release = self.release_entry(ReleaseEntryInput {
                detail: input.detail.clone(),
                detached_thread_id: Some(thread_id.clone()),
                ..ReleaseEntryInput::new(provider_session_id, reason)
            });
            return (release.await).map_err(|error| ProviderSessionManagerV2Error::Release {
                provider_session_id: provider_session_id.clone(),
                reason,
                cause: Some(error.into()),
            });
        }
        if shared {
            // The projection includes native children owned by other app threads; lock each owner
            // so an attached child stays loaded and later attaches wait.
            for provider_thread in provider_threads.values() {
                if provider_thread["nativeThreadRef"].is_null() {
                    continue;
                }
                let owner_thread_id = provider_thread["appThreadId"].as_str();
                let owner_thread_id = owner_thread_id.unwrap_or(thread_id);
                let key = Self::thread_attachment_key(provider_session_id, owner_thread_id);
                let unload = self.unload_detached(&detached, owner_thread_id, provider_thread);
                self.thread_attachment.with_lock(key, unload).await;
            }
        }
        self.schedule_idle_release_internal(provider_session_id, false);
        Ok(())
    }

    /// Stops the turns that the thread's provider threads run in this session, and answers those
    /// provider threads by id. An unreadable thread has none.
    async fn interrupt_detached_turns(
        &self,
        entry: &LiveSessionEntry,
        thread_id: &str,
    ) -> OrderedMap<Value> {
        let provider_session_id = &entry.runtime.provider_session_id;
        let fields = [
            ProjectionRecordField::ProviderThreads,
            ProjectionRecordField::ProviderTurns,
        ];
        let everything = ProjectionRecordFilter::default();
        let projection = self.get_thread_records(thread_id, &fields, &everything);
        let projection = projection.await.unwrap_or_default();
        let mut provider_threads = OrderedMap::default();
        for provider_thread in projection.provider_threads {
            if provider_thread["providerSessionId"] == provider_session_id.as_str() {
                let id = provider_thread["id"].as_str().unwrap_or_default();
                provider_threads.insert(id, provider_thread.clone());
            }
        }
        for turn in &projection.provider_turns {
            let provider_thread_id = turn["providerThreadId"].as_str().unwrap_or_default();
            let Some(provider_thread) = provider_threads.get(provider_thread_id) else {
                continue;
            };
            if turn["status"] != "running" {
                continue;
            }
            let provider_turn_id = turn["id"].as_str().unwrap_or_default();
            let interrupted =
                (entry.exposed_runtime).interrupt_turn(ProviderAdapterV2InterruptInput {
                    provider_thread: provider_thread.clone(),
                    provider_turn_id: provider_turn_id.to_owned(),
                    request_runtime_restart: None,
                });
            if let Err(error) = interrupted.await {
                let cause = Cause::from(error);
                tracing::warn!(
                    provider_session_id,
                    thread_id,
                    provider_turn_id,
                    ?cause,
                    "orchestration-v2.driver-session.detach-interrupt-failed"
                );
            }
        }
        provider_threads
    }

    /// Answers the session without the thread, and the unload timers that went with it; `None` when
    /// the thread was not attached.
    fn remove_detached_thread(
        &self,
        provider_session_id: &str,
        thread_id: &str,
        revokes_mcp_credential: bool,
    ) -> Option<(LiveSessionEntry, Vec<Fiber>)> {
        let removed = self.sessions.update(provider_session_id, |entry| {
            if !entry.is_attached(thread_id) {
                return None;
            }
            entry.attached_thread_ids.retain(|id| id != thread_id);
            entry.loaded_provider_thread_key_by_thread.remove(thread_id);
            entry.linked_environments_by_thread.remove(thread_id);
            if revokes_mcp_credential {
                entry.mcp_credential_id_by_thread.remove(thread_id);
            }
            let unloads = &mut entry.idle_thread_unloads;
            let of_thread: Vec<String> = (unloads.iter())
                .filter(|(_, pending)| pending.thread_id == thread_id)
                .map(|(provider_thread_id, _)| provider_thread_id.to_owned())
                .collect();
            let idle_unload_fibers = (of_thread.iter())
                .filter_map(|provider_thread_id| unloads.remove(provider_thread_id)?.fiber)
                .collect();
            Some((entry.clone(), idle_unload_fibers))
        });
        removed.flatten()
    }

    /// The caller holds the `thread_attachment` of the owner.
    async fn unload_detached(
        &self,
        detached: &LiveSessionEntry,
        owner_thread_id: &str,
        provider_thread: &Value,
    ) {
        let provider_session_id = &detached.runtime.provider_session_id;
        let Some(entry) = self.sessions.get(provider_session_id) else {
            return;
        };
        if !entry.is_same_session(&detached.runtime) || entry.is_attached(owner_thread_id) {
            return;
        }
        let unload = (detached.exposed_runtime).unload_thread(ProviderAdapterV2UnloadThreadInput {
            provider_thread: provider_thread.clone(),
            archive: None,
        });
        let Some(unload) = unload else {
            return;
        };
        let cause = match self.within(UNLOAD_THREAD_TIMEOUT_MS, unload).await {
            Some(Ok(())) => return,
            Some(Err(error)) => error.into(),
            None => text_cause("The provider did not unload the thread in time."),
        };
        tracing::warn!(
            provider_session_id,
            thread_id = owner_thread_id,
            provider_thread_id = provider_thread["id"].as_str(),
            ?cause,
            "orchestration-v2.driver-session.detach-unload-failed"
        );
    }

    /// `otherWorkingThreads`
    pub(super) async fn other_working_threads(
        self: Arc<Self>,
        provider_session_id: String,
        thread_id: String,
    ) -> Vec<String> {
        let entry = self.sessions.get(&provider_session_id);
        let Some(entry) = entry.filter(|entry| entry.supports_multiple_provider_threads) else {
            return Vec::new();
        };
        let mut working = Vec::new();
        for attached in entry.attached_thread_ids {
            // An unreadable thread may still be working; never kill it unseen.
            if attached != thread_id && self.is_thread_working(&attached).await.unwrap_or(true) {
                working.push(attached);
            }
        }
        working
    }

    /// `None` when the thread is unreadable.
    async fn is_thread_working(&self, thread_id: &str) -> Option<bool> {
        // Runs, not the shell's activeRunId: the shell omits silent runs such as idle compaction.
        // Background work outlives its run and still needs the process.
        let fields = [ProjectionRecordField::Runs];
        let everything = ProjectionRecordFilter::default();
        let records = self.get_thread_records(thread_id, &fields, &everything);
        let runs = records.await.ok()?.runs;
        let read = |connection: &_| get_thread_shell_by_value(connection, thread_id);
        let shell = self.services.projection_store.read(read).await?;
        let mut statuses = runs.iter().filter_map(|run| run["status"].as_str());
        let has_background_tasks = shell.is_some_and(|shell| {
            let tasks = shell["pendingBackgroundTasks"].as_array();
            tasks.is_some_and(|tasks| !tasks.is_empty())
        });
        Some(statuses.any(|status| WORKING_RUN_STATUSES.contains(&status)) || has_background_tasks)
    }
}

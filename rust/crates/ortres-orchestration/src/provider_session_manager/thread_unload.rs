//! A shared session's idle threads: each unloads on a timer of its own, and a finished delegated
//! child is archived once its parent has the result.

use std::sync::Arc;

use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2UnloadThreadInput;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::text_cause;
use super::exposed_runtime::call;
use super::live_sessions::{IdleThreadUnload, SessionRuntime};
use super::manager::Manager;
use super::thread_attachment::has_busy_turn;
use super::{Cause, UNLOAD_THREAD_TIMEOUT_MS, is_load_key_for};

/// What `delegatedChildArchive` answers, besides `undefined`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DelegatedChildArchive {
    AwaitingDelivery,
    Ready,
}

/// The input of `unloadIdleThread`.
#[derive(Debug, Clone)]
pub(super) struct UnloadIdleThreadInput {
    pub(super) provider_session_id: String,
    pub(super) thread_id: String,
    pub(super) provider_thread_id: String,
    pub(super) generation: u64,
    /// Session release unloads only the threads it would archive, and never waits.
    pub(super) archive_only: bool,
}

impl Manager {
    /// `updateIdleThreadUnload`: answers the unload before the change.
    pub(super) fn update_idle_thread_unload(
        &self,
        provider_session_id: &str,
        provider_thread_id: &str,
        update: impl FnOnce(Option<&IdleThreadUnload>) -> Option<IdleThreadUnload>,
    ) -> Option<IdleThreadUnload> {
        let previous = self.sessions.update(provider_session_id, |entry| {
            let unloads = &mut entry.idle_thread_unloads;
            match update(unloads.get(provider_thread_id)) {
                Some(next) => unloads.insert(provider_thread_id, next),
                None => unloads.remove(provider_thread_id),
            }
        });
        previous.flatten()
    }

    /// `holdThreadLoaded`: called before the thread is resumed or given a turn, so an unload cannot
    /// land between a resume that found the thread loaded and the turn that relies on it.
    pub(super) async fn hold_thread_loaded(
        &self,
        provider_session_id: &str,
        thread_id: &str,
        provider_thread: &Value,
    ) {
        let Some(entry) = self.sessions.get(provider_session_id) else {
            return;
        };
        if !entry.supports_multiple_provider_threads
            || provider_thread["nativeThreadRef"].is_null()
            || !entry.runtime.can_unload_thread(provider_thread)
        {
            return;
        }
        let provider_thread_id = provider_thread["id"].as_str().unwrap_or_default();
        let previous =
            self.update_idle_thread_unload(provider_session_id, provider_thread_id, |current| {
                Some(IdleThreadUnload {
                    thread_id: thread_id.to_owned(),
                    provider_thread: provider_thread.clone(),
                    generation: current.map_or(0, |current| current.generation) + 1,
                    fiber: None,
                })
            });
        if let Some(fiber) = previous.and_then(|previous| previous.fiber) {
            fiber.interrupt().await;
        }
    }

    /// `scheduleThreadUnload`. A timer it replaces is aborted without waiting for its end, so that
    /// this stays one step with the change of the session.
    pub(super) fn schedule_thread_unload(
        self: &Arc<Self>,
        provider_session_id: &str,
        provider_thread_id: &str,
    ) {
        let Some(entry) = self.sessions.get(provider_session_id) else {
            return;
        };
        if has_busy_turn(&entry, provider_thread_id) {
            return;
        }
        let Some(pending) = entry.idle_thread_unloads.get(provider_thread_id) else {
            return;
        };
        let generation = pending.generation + 1;
        let input = UnloadIdleThreadInput {
            provider_session_id: provider_session_id.to_owned(),
            thread_id: pending.thread_id.clone(),
            provider_thread_id: provider_thread_id.to_owned(),
            generation,
            archive_only: false,
        };
        let thread_ids = std::slice::from_ref(&pending.thread_id);
        let idle_timeout = self.sleep(self.idle_timeout_for(&entry.runtime, thread_ids));
        let manager = Arc::clone(self);
        let fiber = self.fibers.fork(async move {
            idle_timeout.await;
            manager.unload_idle_thread(&input).await;
        });
        let previous =
            self.update_idle_thread_unload(provider_session_id, provider_thread_id, |current| {
                let mut next = current?.clone();
                if next.generation == pending.generation {
                    next.generation = generation;
                    next.fiber = Some(fiber.clone());
                }
                Some(next)
            });
        match previous {
            Some(previous) if previous.generation == pending.generation => {
                if let Some(fiber) = previous.fiber {
                    fiber.abort();
                }
            }
            _ => fiber.abort(),
        }
    }

    /// `delegatedChildArchive`: provider clients list a delegated child as an ordinary
    /// conversation, so a finished one is archived once its parent has the result. An unreadable
    /// child is not one.
    pub(super) async fn delegated_child_archive(
        &self,
        thread_id: &str,
    ) -> Option<DelegatedChildArchive> {
        let latest_run = ProjectionRecordFilter {
            run_statuses: Some(Vec::new()),
            include_latest_run: true,
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::Runs];
        let child = self
            .get_thread_records(thread_id, &fields, &latest_run)
            .await
            .ok()?;
        let parent_thread_id = child.thread["lineage"]["parentThreadId"].as_str()?;
        // Follow-up tasks name their run; the initial task is the node the child forked from.
        let run = child.runs.last();
        let task_id = run
            .and_then(|run| run["delegatedTaskId"].as_str())
            .or_else(|| {
                let forked_from = &child.thread["forkedFrom"];
                (forked_from["type"] == "node").then(|| forked_from["nodeId"].as_str())?
            })?;
        let task = ProjectionRecordFilter {
            subagent_ids: Some(vec![task_id.to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::Subagents];
        let parent = self
            .get_thread_records(parent_thread_id, &fields, &task)
            .await
            .ok()?;
        let task = parent.subagents.first()?;
        if task["origin"] != "app_owned"
            || task["childThreadId"] != thread_id
            || task["status"] != "completed"
        {
            return None;
        }
        match task["completionDelivery"]["state"].as_str() {
            Some("pending" | "claimed") => Some(DelegatedChildArchive::AwaitingDelivery),
            Some("delivered" | "acknowledged") => Some(DelegatedChildArchive::Ready),
            _ => None,
        }
    }

    /// `unloadIdleThread`. It takes `thread_attachment`, and waits for work outside of it, so the
    /// next attach is not blocked.
    pub(super) async fn unload_idle_thread(&self, input: &UnloadIdleThreadInput) {
        loop {
            let key = Self::thread_attachment_key(&input.provider_session_id, &input.thread_id);
            let unload = self.unload_unless_working(input);
            let retry_after_ms = self.thread_attachment.with_lock(key, unload).await;
            let Some(retry_after_ms) = retry_after_ms.filter(|_| !input.archive_only) else {
                return;
            };
            self.sleep(retry_after_ms).await;
        }
    }

    /// Answers when to try again, for a thread that still has work.
    async fn unload_unless_working(&self, input: &UnloadIdleThreadInput) -> Option<i64> {
        let entry = self.sessions.get(&input.provider_session_id)?;
        let pending = entry.idle_thread_unloads.get(&input.provider_thread_id)?;
        let provider_thread = &pending.provider_thread;
        if pending.generation != input.generation
            || !entry.runtime.can_unload_thread(provider_thread)
            || !entry.is_attached(&input.thread_id)
            || has_busy_turn(&entry, &input.provider_thread_id)
        {
            return None;
        }
        // Unloading kills background terminals; keep threads with pending work loaded.
        let probe = entry.runtime.with(|runtime| {
            runtime.has_pending_background_work_for_thread(provider_thread.clone(), None)
        });
        if let Some(pending) = probe.flatten()
            && pending.await
        {
            return Some(self.idle_timeout_for(&entry.runtime, &[]));
        }
        let child = self.delegated_child_archive(&input.thread_id).await;
        // Unloading now would miss the archive once the parent takes the result.
        if child == Some(DelegatedChildArchive::AwaitingDelivery) {
            return Some(self.idle_timeout_for(&entry.runtime, &[]));
        }
        let archive = child == Some(DelegatedChildArchive::Ready);
        if input.archive_only && !archive {
            return None;
        }
        let unloads_loaded_thread = self.sessions.update_same(&entry.runtime, |latest| {
            let unloads = &mut latest.idle_thread_unloads;
            let generation = unloads.get(&input.provider_thread_id)?.generation;
            if generation != input.generation {
                return None;
            }
            unloads.remove(&input.provider_thread_id);
            // A native thread a fresh session replaced is not what the app thread has loaded.
            let loaded = &mut latest.loaded_provider_thread_key_by_thread;
            let load_key = loaded.get(&input.thread_id).map(String::as_str);
            let is_current = is_load_key_for(load_key, provider_thread);
            if is_current {
                loaded.remove(&input.thread_id);
            }
            Some(is_current)
        });
        let unloads_loaded_thread = unloads_loaded_thread.flatten()?;
        let mut unloaded = self.unload(&entry.runtime, provider_thread, archive).await;
        if archive && let Err(cause) = &unloaded {
            tracing::warn!(
                provider_session_id = input.provider_session_id,
                thread_id = input.thread_id,
                provider_thread_id = input.provider_thread_id,
                ?cause,
                "orchestration-v2.driver-session.idle-archive-failed"
            );
            // A failed or timed-out archive may have left the thread loaded.
            unloaded = self.unload(&entry.runtime, provider_thread, false).await;
        }
        match unloaded {
            Ok(()) if unloads_loaded_thread => {
                self.sessions.update_same(&entry.runtime, |latest| {
                    latest
                        .linked_environments_by_thread
                        .remove(&input.thread_id);
                });
            }
            Ok(()) => {}
            Err(cause) => tracing::warn!(
                provider_session_id = input.provider_session_id,
                thread_id = input.thread_id,
                provider_thread_id = input.provider_thread_id,
                ?cause,
                "orchestration-v2.driver-session.idle-unload-failed"
            ),
        }
        None
    }

    async fn unload(
        &self,
        runtime: &SessionRuntime,
        provider_thread: &Value,
        archive: bool,
    ) -> Result<(), Cause> {
        let input = ProviderAdapterV2UnloadThreadInput {
            provider_thread: provider_thread.clone(),
            archive: Some(archive),
        };
        let unload = call(runtime, |runtime| {
            (runtime.unload_thread(input)).unwrap_or_else(|| Box::pin(async { Ok(()) }))
        });
        match self.within(UNLOAD_THREAD_TIMEOUT_MS, unload).await {
            Some(unloaded) => unloaded.map_err(Cause::from),
            None => Err(text_cause(
                "The provider did not unload the thread in time.",
            )),
        }
    }
}

//! When an idle session is released: its timer, the activity that moves the deadline, and the work
//! that keeps it.

use std::sync::{Arc, OnceLock};

use super::fibers::Fiber;
use super::live_sessions::{IdleTimer, LiveSessionEntry, SessionRuntime};
use super::manager::Manager;
use super::release_entry::ReleaseEntryInput;
use super::thread_unload::{DelegatedChildArchive, UnloadIdleThreadInput};
use super::{ProviderIdleTimeoutInput, ProviderSessionReleaseReason, provider_idle_timeout_ms};

impl Manager {
    /// `idleTimeoutFor`
    pub(super) fn idle_timeout_for(&self, runtime: &SessionRuntime, thread_ids: &[String]) -> i64 {
        provider_idle_timeout_ms(ProviderIdleTimeoutInput {
            configured_ms: self.configured_idle_timeout_ms,
            supports_native_resume: runtime.supports_native_resume(),
            team_member: thread_ids.iter().any(|id| self.mcp.is_team_member(id)),
        })
    }

    /// `hasPendingWorkForRelease`: background work or a delivered child still awaiting pickup;
    /// closing the session would lose it.
    pub(super) async fn has_pending_work_for_release(&self, entry: &LiveSessionEntry) -> bool {
        let probe = entry
            .runtime
            .with(|runtime| runtime.has_pending_background_work());
        if let Some(pending) = probe.flatten()
            && pending.await
        {
            return true;
        }
        // Closing now would skip the archive of a child whose parent has not taken its result.
        for unload in entry.idle_thread_unloads.values() {
            let child = self.delegated_child_archive(&unload.thread_id).await;
            if child == Some(DelegatedChildArchive::AwaitingDelivery) {
                return true;
            }
        }
        false
    }

    /// `archiveIdleThreadsForRelease`: archives delivered children whose idle unloads a release
    /// would otherwise skip.
    pub(super) async fn archive_idle_threads_for_release(
        self: &Arc<Self>,
        entry: &LiveSessionEntry,
    ) {
        for (provider_thread_id, pending) in entry.idle_thread_unloads.iter() {
            self.unload_idle_thread(&UnloadIdleThreadInput {
                provider_session_id: entry.runtime.provider_session_id.clone(),
                thread_id: pending.thread_id.clone(),
                provider_thread_id: provider_thread_id.to_owned(),
                generation: pending.generation,
                archive_only: true,
            })
            .await;
        }
    }

    /// `releaseIfStillIdle`. It runs on the session's idle fiber, so it releases with
    /// `keep_idle_fiber`; the fiber stays the session's idle sleeper while work pins it.
    async fn release_if_still_idle(self: &Arc<Self>, provider_session_id: &str, generation: u64) {
        loop {
            let Some(entry) = self.sessions.get(provider_session_id) else {
                return;
            };
            if !entry.busy_turns.is_empty() || entry.idle.generation() != generation {
                return;
            }
            if self.has_pending_work_for_release(&entry).await {
                let now = self.now();
                let pinned_since_ms = entry.pinned_since_ms.unwrap_or(now);
                let pinned_for_ms = now - pinned_since_ms;
                if pinned_for_ms < self.max_idle_pin_ms {
                    let pinned = self.sessions.update_same(&entry.runtime, |latest| {
                        let idle =
                            latest.busy_turns.is_empty() && latest.idle.generation() == generation;
                        if idle {
                            latest.pinned_since_ms = Some(pinned_since_ms);
                        }
                        idle
                    });
                    if pinned != Some(true) {
                        return;
                    }
                    tracing::info!(
                        provider_session_id,
                        pinned_for_ms,
                        "orchestration-v2.driver-session.idle-release-deferred"
                    );
                    self.sleep(self.idle_timeout_for(&entry.runtime, &[])).await;
                    continue;
                }
                tracing::warn!(
                    provider_session_id,
                    pinned_for_ms,
                    "orchestration-v2.driver-session.idle-release-pin-expired"
                );
            }
            // Closing skips the threads' own idle unloads, so archive delivered children first.
            self.archive_idle_threads_for_release(&entry).await;
            // The probes above waited; the generation guards against activity since.
            let release = self.release_entry(ReleaseEntryInput {
                keep_idle_fiber: true,
                only_if_idle_generation: Some(generation),
                ..ReleaseEntryInput::new(
                    provider_session_id,
                    ProviderSessionReleaseReason::IdleTimeout,
                )
            });
            if let Err(error) = release.await {
                tracing::warn!(
                    provider_session_id,
                    cause = ?error.to_cause(),
                    "orchestration-v2.driver-session.idle-release-failed"
                );
            }
            return;
        }
    }

    /// `runIdleTimer`: sleeps until the idle deadline, which activity keeps moving, then tries the
    /// release.
    async fn run_idle_timer(
        self: Arc<Self>,
        provider_session_id: String,
        idle: Arc<IdleTimer>,
        me: Arc<OnceLock<Fiber>>,
    ) {
        let timer = RunningTimer { idle, me };
        loop {
            let idle = &timer.idle;
            let (generation, deadline_ms) = idle.with(|idle| (idle.generation, idle.deadline_ms));
            let remaining_ms = deadline_ms - self.now();
            if remaining_ms > 0 {
                self.sleep(remaining_ms).await;
                continue;
            }
            (self.release_if_still_idle(&provider_session_id, generation)).await;
            // Activity during the release checks re-armed the deadline; keep watching it.
            if timer.end_unless_active_since(generation) {
                return;
            }
        }
    }

    /// `scheduleIdleReleaseInternal`. Provider activity restarts the pin budget, so background work
    /// that keeps reporting progress (a long Claude workflow) is never cut off; only work that went
    /// silent for `max_idle_pin_ms` is released.
    pub(super) fn schedule_idle_release_internal(
        self: &Arc<Self>,
        provider_session_id: &str,
        provider_activity: bool,
    ) {
        let Some(entry) = self.sessions.get(provider_session_id) else {
            return;
        };
        if !entry.busy_turns.is_empty() {
            return;
        }
        let active_at_ms = self.now();
        let idle_timeout_ms = self.idle_timeout_for(&entry.runtime, &entry.attached_thread_ids);
        if provider_activity && entry.pinned_since_ms.is_some() {
            self.sessions
                .update_same(&entry.runtime, |latest| latest.pinned_since_ms = None);
        }
        let started = entry.idle.with(|idle| {
            idle.generation += 1;
            idle.active_at_ms = active_at_ms;
            idle.deadline_ms = active_at_ms + idle_timeout_ms;
            if idle.fiber.is_some() {
                return false;
            }
            let me = Arc::new(OnceLock::new());
            let fiber = self.fibers.fork(Arc::clone(self).run_idle_timer(
                provider_session_id.to_owned(),
                Arc::clone(&entry.idle),
                Arc::clone(&me),
            ));
            let _ = me.set(fiber.clone());
            idle.fiber = Some(fiber);
            true
        });
        if started {
            self.signal_capacity();
        }
    }

    /// `touchActivity`
    pub(super) fn touch_activity(
        self: &Arc<Self>,
        provider_session_id: &str,
        provider_activity: bool,
    ) {
        self.schedule_idle_release_internal(provider_session_id, provider_activity);
    }
}

/// Clears `idle.fiber` however the timer ends, unless another one took its place.
struct RunningTimer {
    idle: Arc<IdleTimer>,
    /// Set before the timer can take the lock of `idle`.
    me: Arc<OnceLock<Fiber>>,
}

impl RunningTimer {
    /// Decides under the lock, so that activity either finds the timer running and is seen here,
    /// or starts another one.
    fn end_unless_active_since(&self, generation: u64) -> bool {
        self.idle.with(|idle| {
            if idle.generation != generation {
                return false;
            }
            let me = self.me.get();
            idle.fiber
                .take_if(|fiber| me.is_some_and(|me| me.is(fiber)));
            true
        })
    }
}

impl Drop for RunningTimer {
    fn drop(&mut self) {
        let me = self.me.get();
        self.idle.with(|idle| {
            idle.fiber
                .take_if(|fiber| me.is_some_and(|me| me.is(fiber)));
        });
    }
}

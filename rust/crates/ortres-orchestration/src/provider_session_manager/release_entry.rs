//! `releaseEntry`, `closeScopeWithin` and `releaseUnlessBusy`: how a session ends, whoever asks.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use serde_json::json;

use super::errors::{Cause, text_cause};
use super::event_subscribers::AfterDrain;
use super::live_sessions::{LiveSessionEntry, SessionRuntime, lock};
use super::manager::Manager;
use super::release_records::ReleaseRecords;
use super::released_work::ReleasedProviderThread;
use super::remove_live_entry::RemoveLiveEntryInput;
use super::{
    KeepIf, OwnBusyTurns, ProviderSessionManagerV2Error, ProviderSessionManagerV2Result,
    ProviderSessionReleaseReason, RELEASE_SCOPE_CLOSE_TIMEOUT_MS, ReleaseUnlessBusyInput,
};

/// The input of `releaseEntry`.
#[derive(Clone)]
pub(super) struct ReleaseEntryInput {
    pub(super) provider_session_id: String,
    pub(super) reason: ProviderSessionReleaseReason,
    pub(super) detail: Option<String>,
    pub(super) detached_thread_id: Option<String>,
    /// `cancelIdleFiber === false`: the idle timer itself releases the session.
    pub(super) keep_idle_fiber: bool,
    pub(super) only_if_idle_generation: Option<u64>,
    pub(super) keep_if_busy_other_than: Option<OwnBusyTurns>,
    pub(super) keep_if: Option<KeepIf>,
    pub(super) graceful_subscribers: bool,
    pub(super) event_stream_cause: Option<ProviderAdapterV2Error>,
}

impl ReleaseEntryInput {
    pub(super) fn new(provider_session_id: &str, reason: ProviderSessionReleaseReason) -> Self {
        Self {
            provider_session_id: provider_session_id.to_owned(),
            reason,
            detail: None,
            detached_thread_id: None,
            keep_idle_fiber: false,
            only_if_idle_generation: None,
            keep_if_busy_other_than: None,
            keep_if: None,
            graceful_subscribers: false,
            event_stream_cause: None,
        }
    }
}

impl Manager {
    /// `releaseEntry`. The release runs to its end even when the caller goes away: once the session
    /// left the live map, nobody else would close it.
    pub(super) fn release_entry(
        self: &Arc<Self>,
        input: ReleaseEntryInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        let manager = Arc::clone(self);
        self.owned.run(move |_| async move {
            let removal = RemoveLiveEntryInput {
                provider_session_id: input.provider_session_id.clone(),
                only_if_idle_generation: input.only_if_idle_generation,
                keep_if_busy_other_than: input.keep_if_busy_other_than.clone(),
                keep_if: input.keep_if.clone(),
            };
            let mut released = Ok(());
            if let (Some(entry), released_at) = manager.remove_live_entry(&removal).await {
                released = manager.end_session(&entry, released_at, &input).await;
                manager.revoke_released_credentials(&entry).await;
            }
            manager.signal_capacity();
            released.map_err(|cause| ProviderSessionManagerV2Error::Release {
                provider_session_id: input.provider_session_id,
                reason: input.reason,
                cause: Some(cause),
            })
        })
    }

    /// `releaseEntry.onSome`
    async fn end_session(
        self: &Arc<Self>,
        entry: &LiveSessionEntry,
        released_at: i64,
        input: &ReleaseEntryInput,
    ) -> Result<(), Cause> {
        let detached_thread_id = input.detached_thread_id.as_deref();
        let released_provider_threads = self
            .read_released_provider_threads(entry, input.reason, detached_thread_id)
            .await;
        if !input.keep_idle_fiber {
            entry.idle.cancel().await;
        }
        let released_provider_threads = Arc::new(released_provider_threads);
        let after_drain = self.after_drain(
            &input.provider_session_id,
            &released_provider_threads,
            released_at,
        );
        if input.graceful_subscribers {
            entry.event_subscribers.end(&after_drain);
        } else if input.reason == ProviderSessionReleaseReason::ServerShutdown {
            entry.event_subscribers.interrupt();
        } else {
            let failure = input.event_stream_cause.clone().unwrap_or_else(|| {
                let detail = (input.detail.clone()).unwrap_or_else(|| {
                    format!("Provider session released: {}.", input.reason.as_str())
                });
                ProviderAdapterV2Error::EventStream {
                    driver: entry.runtime.driver.clone(),
                    provider_session_id: entry.runtime.provider_session_id.clone(),
                    detached_thread_id: input.detached_thread_id.clone(),
                    raised_by_t3: Some(true),
                    cause: Some(Box::new(json!(detail))),
                }
            });
            entry.event_subscribers.fail(&failure, &after_drain);
        }
        let closed = (self.close_scope_within(&entry.runtime, input.reason.as_str())).await;
        let records = ReleaseRecords {
            entry: entry.clone(),
            reason: input.reason,
            detail: input.detail.clone(),
            released_provider_threads,
            released_at,
            detached_thread_id: input.detached_thread_id.clone(),
        };
        if let Err(cause) = self.write_release_records(&records, false).await {
            self.retry_release_records(records);
            return Err(cause);
        }
        closed
    }

    /// `afterDrain`: queued events can persist tool calls after the release-time scan.
    fn after_drain(
        self: &Arc<Self>,
        provider_session_id: &str,
        released: &Arc<Vec<ReleasedProviderThread>>,
        released_at: i64,
    ) -> AfterDrain {
        let manager = Arc::clone(self);
        let provider_session_id = provider_session_id.to_owned();
        let released = Arc::clone(released);
        Arc::new(move || {
            let manager = Arc::clone(&manager);
            let provider_session_id = provider_session_id.clone();
            let released = Arc::clone(&released);
            Box::pin(async move {
                let written = async {
                    for thread in released.iter() {
                        manager
                            .write_released_tool_call_events(thread, released_at)
                            .await?;
                        manager
                            .write_released_subagent_events(thread, released_at)
                            .await?;
                    }
                    Ok::<(), Cause>(())
                };
                log_release_failure(&provider_session_id, written.await);
            })
        })
    }

    /// `closeScopeWithin`: closing can wedge on a misbehaving adapter, for example on a provider
    /// process that never yields its message stream. It then goes on without the caller.
    pub(super) async fn close_scope_within(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime>,
        reason: &'static str,
    ) -> Result<(), Cause> {
        let provider_session_id = runtime.provider_session_id.clone();
        let mut closing = tokio::spawn({
            let runtime = Arc::clone(runtime);
            async move { runtime.close().await }
        });
        let closed = self.within(RELEASE_SCOPE_CLOSE_TIMEOUT_MS, &mut closing);
        if let Some(closed) = closed.await {
            return closed.map_err(|error| text_cause(error.to_string()));
        }
        tracing::warn!(
            provider_session_id,
            reason,
            timeout_ms = RELEASE_SCOPE_CLOSE_TIMEOUT_MS,
            "orchestration-v2.provider-session-scope-close-timeout"
        );
        lock(&self.closing_late).insert(provider_session_id.clone(), runtime.instance_id.clone());
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let closed = closing.await;
            lock(&manager.closing_late).remove(&provider_session_id);
            match closed {
                Ok(()) => tracing::info!(
                    provider_session_id,
                    reason,
                    "orchestration-v2.provider-session-scope-close-completed-late"
                ),
                Err(cause) => tracing::warn!(
                    provider_session_id,
                    reason,
                    %cause,
                    "orchestration-v2.provider-session-scope-close-failed"
                ),
            }
        });
        Ok(())
    }

    /// Revokes recorded credentials after process death, except those held by live replacements.
    async fn revoke_released_credentials(&self, entry: &LiveSessionEntry) {
        let live = self.sessions.values();
        for (thread_id, mcp_credential_id) in entry.mcp_credential_id_by_thread.iter() {
            // Only holders of this credential may prevent its revocation; stale credentials must
            // not leak it.
            let held_elsewhere = self.mcp.is_reserved(thread_id, mcp_credential_id)
                || live.iter().any(|other| {
                    let held = other.mcp_credential_id_by_thread.get(thread_id);
                    other.is_attached(thread_id) || held == Some(mcp_credential_id)
                });
            if !held_elsewhere {
                self.clear_mcp_session(thread_id, Some(mcp_credential_id))
                    .await;
            }
        }
    }

    /// `releaseUnlessBusy`
    pub(super) async fn release_unless_busy(
        self: Arc<Self>,
        input: ReleaseUnlessBusyInput,
    ) -> ProviderSessionManagerV2Result<bool> {
        let key = input.provider_session_id;
        let before = self.sessions.get(&key);
        let release = self.release_entry(ReleaseEntryInput {
            detail: input.detail,
            keep_if_busy_other_than: Some(OwnBusyTurns {
                provider_thread_ids: input.own_provider_thread_ids,
                through_run_ordinal: input.through_run_ordinal,
            }),
            keep_if: input.keep_if,
            ..ReleaseEntryInput::new(&key, input.reason)
        });
        release.await?;
        // The session, not its presence: open can install a replacement under the same id
        // meanwhile.
        let now = self.sessions.get(&key);
        let released = before
            .is_some_and(|before| !now.is_some_and(|entry| entry.is_same_session(&before.runtime)));
        // The stopped turn's mark_busy cancelled the idle timer and its mark_idle may never come.
        if !released {
            self.schedule_idle_release_internal(&key, false);
        }
        Ok(released)
    }
}

/// `logReleaseFailure`
pub(super) fn log_release_failure(
    provider_session_id: &str,
    released: Result<(), impl Into<Cause>>,
) {
    if let Err(cause) = released {
        let cause: Cause = cause.into();
        tracing::warn!(
            provider_session_id,
            ?cause,
            "orchestration-v2.provider-session-release-failed"
        );
    }
}

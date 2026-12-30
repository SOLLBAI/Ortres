//! The state that the functions of `layerWithOptions` share, and the service around them.
//!
//! Locks, outermost first. Take none while holding one below it.
//! 1. `session_open[session]`: opening a session, and retrying the records of a released one.
//! 2. `thread_attachment[session, thread]`: attaching a thread, or unloading its native threads.
//! 3. `mcp_prepare[thread]`: checking or replacing a thread's MCP credential.
//! 4. `request_event_permit` of a session: what must not run while the session leaves the map.
//!    `admission.permit` stands beside it; neither is held while the other is taken.
//! 5. `sessions`, then `idle` of a session: plain mutexes, never held across an `await`.
//!
//! `release_entry` takes only 4 and 5, so it may run while its caller holds 1, 2 or 3.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;
use tokio::sync::watch;

use super::admission::Admission;
use super::errors::text_cause;
use super::fibers::{FiberScope, OwnedWork};
use super::live_sessions::{Sessions, lock};
use super::mcp_credentials::McpCredentials;
use super::prompt_suggestions::PromptSuggestions;
use super::release_entry::ReleaseEntryInput;
use super::{
    Cause, DEFAULT_MAX_IDLE_PIN_MS, DetachProviderSessionInput, ENV_IDLE_TIMEOUT_MS,
    ENV_MAX_LIVE_SESSIONS, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Error, ProviderSessionManagerV2LayerOptions,
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Services,
    ProviderSessionManagerV2Shape, ProviderSessionReleaseReason, RELEASE_SCOPE_CLOSE_TIMEOUT_MS,
    ReleaseProviderSessionInput, ReleaseUnlessBusyInput,
};

pub(super) struct Manager {
    pub(super) services: ProviderSessionManagerV2Services,
    /// `options.idleTimeoutMs`, or the operator's setting.
    pub(super) configured_idle_timeout_ms: Option<i64>,
    pub(super) max_idle_pin_ms: i64,
    pub(super) max_live_sessions: i64,
    /// `options.configureMcp !== false`.
    pub(super) configure_mcp: bool,
    pub(super) without_browser: bool,
    pub(super) sessions: Sessions,
    /// By provider session id.
    pub(super) session_open: KeyedLock<String>,
    /// By provider session id and thread id.
    pub(super) thread_attachment: KeyedLock<(String, String)>,
    pub(super) mcp: McpCredentials,
    pub(super) admission: Admission,
    pub(super) prompt_suggestions: PromptSuggestions,
    /// `capacityLatch`: how often room may have been made.
    capacity: watch::Sender<u64>,
    /// `shutdownSignal.received`
    shutdown_signal_received: AtomicBool,
    /// `layerScope`: event pumps, idle and unload timers, the memory sampler.
    pub(super) fibers: FiberScope,
    /// Retries per released entry; reusing ids must not lose cleanup for earlier threads.
    pub(super) release_record_retries: FiberScope,
    /// Opens, attaches, native loads and releases: work that cleans up after itself.
    pub(super) owned: OwnedWork,
    /// The released sessions whose agent did not end in time and may still run, with their
    /// instance.
    pub(super) closing_late: Mutex<HashMap<String, String>>,
}

impl Manager {
    pub(super) fn now(&self) -> i64 {
        self.services.clock.now()
    }

    pub(super) fn sleep(&self, duration_ms: i64) -> BoxFuture<'static, ()> {
        let duration = Duration::from_millis(duration_ms.max(0).unsigned_abs());
        self.services.clock.sleep(duration)
    }

    /// `projectionStore.getThreadRecords`
    pub(super) async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: &ProjectionRecordFilter,
    ) -> Result<ThreadRecords, Cause> {
        let read = |connection: &_| get_thread_records(connection, thread_id, fields, filter);
        let records = self.services.projection_store.read(read).await;
        records.map_err(|error| ProjectionStoreV2Error::from(error).into())
    }

    /// `Effect.timeoutOption`: `None` when the step took too long, which drops it.
    pub(super) async fn within<T>(
        &self,
        duration_ms: i64,
        step: impl Future<Output = T> + Send,
    ) -> Option<T> {
        tokio::select! {
            biased;
            done = step => Some(done),
            () = self.sleep(duration_ms) => None,
        }
    }

    /// The latch an open waits on; take it before looking for room, so that no signal is missed.
    pub(super) fn capacity_latch(&self) -> watch::Receiver<u64> {
        self.capacity.subscribe()
    }

    /// `signalCapacity`
    pub(super) fn signal_capacity(&self) {
        self.capacity.send_modify(|signals| *signals += 1);
    }

    pub(super) fn shutdown_signal_received(&self) -> bool {
        self.shutdown_signal_received.load(Ordering::SeqCst)
    }

    /// `shutdown`: it must fit the launcher's 5 s deadline with up to 15 sessions.
    async fn shutdown(self: Arc<Self>) {
        let releases = self.sessions.values().into_iter().map(|entry| {
            let provider_session_id = entry.runtime.provider_session_id.clone();
            let release = self.release_entry(ReleaseEntryInput::new(
                &provider_session_id,
                ProviderSessionReleaseReason::ServerShutdown,
            ));
            async move {
                if let Err(error) = release.await {
                    tracing::warn!(
                        provider_session_id,
                        cause = ?error.to_cause(),
                        "orchestration-v2.driver-session.shutdown-release-failed"
                    );
                }
            }
        });
        join_all(releases).await;
    }

    /// The layer's finalizers. The fibers stop first, so no pump reads the end of its session as a
    /// failure; the opens in flight then clean up after themselves.
    async fn close_layer(self: Arc<Self>) {
        self.fibers.close().await;
        Arc::clone(&self).shutdown().await;
        self.owned.interrupt_all();
        let settled = self.within(RELEASE_SCOPE_CLOSE_TIMEOUT_MS, self.owned.settled());
        if settled.await.is_none() {
            tracing::warn!(
                reason = "server_shutdown",
                timeout_ms = RELEASE_SCOPE_CLOSE_TIMEOUT_MS,
                "orchestration-v2.provider-session-scope-close-timeout"
            );
        }
        // An open that finished meanwhile was not among the sessions above.
        Arc::clone(&self).shutdown().await;
        self.release_record_retries.close().await;
    }

    async fn get(
        self: Arc<Self>,
        provider_session_id: String,
    ) -> ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>> {
        let Some(entry) = self.sessions.get(&provider_session_id) else {
            return Ok(None);
        };
        self.touch_activity(&provider_session_id, false);
        Ok(Some(entry.exposed_runtime))
    }

    async fn close_instance(
        self: Arc<Self>,
        instance_id: String,
    ) -> ProviderSessionManagerV2Result<()> {
        let mut active = self.sessions.values();
        active.retain(|entry| entry.runtime.instance_id == instance_id);
        let outcomes = join_all(active.iter().map(|entry| {
            self.release_entry(ReleaseEntryInput {
                detail: Some(format!("Provider instance {instance_id} logged out.")),
                ..ReleaseEntryInput::new(
                    &entry.runtime.provider_session_id,
                    ProviderSessionReleaseReason::ManualShutdown,
                )
            })
        }))
        .await;
        match outcomes.into_iter().find_map(Result::err) {
            None => Ok(()),
            Some(error) => Err(close_error(
                format!("provider-session:provider-instance:{instance_id}"),
                error,
            )),
        }
    }
}

fn close_error(
    provider_session_id: String,
    cause: ProviderSessionManagerV2Error,
) -> ProviderSessionManagerV2Error {
    ProviderSessionManagerV2Error::Close {
        provider_session_id,
        cause: Some(cause.into()),
    }
}

/// `ProviderSessionManagerV2`. Close it before dropping it: a drop ends the providers without
/// recording that they stopped, as a killed server does.
pub struct ProviderSessionManagerV2 {
    pub(super) manager: Arc<Manager>,
}

pub fn layer_with_options(
    services: ProviderSessionManagerV2Services,
    options: ProviderSessionManagerV2LayerOptions,
) -> ProviderSessionManagerV2 {
    let max_live_sessions = options.max_live_sessions.or(*ENV_MAX_LIVE_SESSIONS);
    let manager = Arc::new(Manager {
        services,
        configured_idle_timeout_ms: options.idle_timeout_ms.or(*ENV_IDLE_TIMEOUT_MS),
        max_idle_pin_ms: options
            .max_idle_pin_ms
            .unwrap_or(DEFAULT_MAX_IDLE_PIN_MS)
            .max(0),
        max_live_sessions: max_live_sessions.unwrap_or(0).max(0),
        configure_mcp: options.configure_mcp != Some(false),
        without_browser: options.without_browser,
        sessions: Sessions::default(),
        session_open: keyed_lock::make(),
        thread_attachment: keyed_lock::make(),
        mcp: McpCredentials::new(),
        admission: Admission::default(),
        prompt_suggestions: PromptSuggestions::default(),
        capacity: watch::Sender::new(0),
        shutdown_signal_received: AtomicBool::new(false),
        fibers: FiberScope::new(),
        release_record_retries: FiberScope::new(),
        owned: OwnedWork::new(),
        closing_late: Mutex::default(),
    });
    manager.start_host_memory_sampler();
    ProviderSessionManagerV2 { manager }
}

impl ProviderSessionManagerV2 {
    /// `onShutdownSignal`, for the owner to call on SIGINT and SIGTERM. Group signals stop
    /// providers before restart capture; dropping the events after the signal leaves that state to
    /// recovery.
    pub fn on_shutdown_signal(&self) {
        (self.manager.shutdown_signal_received).store(true, Ordering::SeqCst);
    }

    /// Whether an agent of these instances did not end in time and may still run. Its release
    /// answered success, as in Node, so a caller that needs the agents gone asks this.
    pub fn is_closing_late(&self, instance_ids: &[String]) -> bool {
        let closing = lock(&self.manager.closing_late);
        closing.values().any(|id| instance_ids.contains(id))
    }

    /// `Scope.close` of the layer.
    pub fn close_layer(&self) -> BoxFuture<'static, ()> {
        Box::pin(Arc::clone(&self.manager).close_layer())
    }
}

impl Drop for ProviderSessionManagerV2 {
    fn drop(&mut self) {
        self.manager.owned.interrupt_all();
        self.manager.fibers.abandon();
        self.manager.release_record_retries.abandon();
        self.manager.sessions.abandon();
    }
}

impl ProviderSessionManagerV2Shape for ProviderSessionManagerV2 {
    fn shutdown(&self) -> BoxFuture<'static, ()> {
        Box::pin(Arc::clone(&self.manager).shutdown())
    }

    fn open(
        &self,
        input: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>
    {
        self.manager.open(input)
    }

    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<
        'static,
        ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>,
    > {
        Box::pin(Arc::clone(&self.manager).get(provider_session_id.to_owned()))
    }

    fn is_live(&self, provider_session_id: &str) -> bool {
        self.manager.sessions.contains(provider_session_id)
    }

    fn close(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        let provider_session_id = provider_session_id.to_owned();
        let release = self.manager.release_entry(ReleaseEntryInput::new(
            &provider_session_id,
            ProviderSessionReleaseReason::ManualShutdown,
        ));
        Box::pin(async move {
            let released = release.await;
            released.map_err(|error| close_error(provider_session_id, error))
        })
    }

    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(Arc::clone(&self.manager).close_instance(instance_id.to_owned()))
    }

    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        self.manager.release_entry(ReleaseEntryInput {
            detail: input.detail,
            ..ReleaseEntryInput::new(&input.provider_session_id, input.reason)
        })
    }

    fn detach(
        &self,
        input: DetachProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(Arc::clone(&self.manager).detach(input))
    }

    fn release_unless_busy(
        &self,
        input: ReleaseUnlessBusyInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<bool>> {
        Box::pin(Arc::clone(&self.manager).release_unless_busy(input))
    }

    fn other_working_threads(
        &self,
        provider_session_id: &str,
        thread_id: &str,
    ) -> BoxFuture<'static, Vec<String>> {
        Box::pin(
            Arc::clone(&self.manager)
                .other_working_threads(provider_session_id.to_owned(), thread_id.to_owned()),
        )
    }

    fn forget_loaded_provider_thread(&self, input: ForgetLoadedProviderThreadInput) {
        self.manager.forget_loaded_provider_thread(&input);
    }

    fn subscribe_prompt_suggestion(&self, thread_id: &str) -> BoxStream<'static, Option<Value>> {
        self.manager.subscribe_prompt_suggestion(thread_id)
    }
}

/// A cause of an error that has only its message.
pub(super) fn message_cause(error: &(impl std::fmt::Display + ?Sized)) -> Cause {
    text_cause(error.to_string())
}

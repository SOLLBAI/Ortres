#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The state of `make` in `packages/provider-acp/src/server/AcpSessionRuntime.ts`: termination,
//! logged requests and the filter in front of the session updates. A prompt, a cancel and a config
//! change run at the same time, so everything here is shared.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::BoxStream;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{OwnedMutexGuard, mpsc, watch};
use tokio::time::Instant;

use super::connection::{
    AcpActivePrompt, AcpConnectionHooks, AcpFiber, AcpInitializeStateRef, AcpRuntimeConnection,
    AcpStartState,
};
use super::events::{AcpSessionUpdateState, is_startup_metadata_update};
use super::load_gate::SessionLoadGateRef;
use super::startup_auth::with_startup_timeout;
use crate::acp_content::{session_update_counts_as_load_replay_activity, session_update_is_replay};
use crate::acp_session_config::AcpSessionModeState;
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp::server_adapter::acp_runtime::AcpSessionRuntimeEvent;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::{AcpPermit, AcpScope, lock};
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp::server_adapter::{AcpSessionRequestLogEvent, AcpSessionRequestStatus};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::server_acp_session_router::{AcpClient as _, AcpError, Notify};

const STARTUP_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_STARTUP_METADATA_UPDATES: usize = 32;

/// The value of `lateSessionLoadRef`. When replay idle makes a loaded session usable first, the
/// agent's real `session/load` response is still pending; it is adopted once it arrives.
#[derive(Clone)]
pub struct AcpLateSessionLoad {
    /// A `LoadSessionRequest`.
    pub payload: Value,
    /// A `LoadSessionResponse`, as is what `response` gives; `None` when that timed out.
    pub provisional: Value,
    pub response: AcpFiber<Option<Value>>,
}

/// The refs of `make`. The connection's callbacks hold only this, so they never keep the
/// connection itself alive.
pub struct AcpRuntimeCore {
    pub options: AcpSessionRuntimeOptions,
    events: mpsc::UnboundedSender<AcpSessionRuntimeEvent>,
    queued_events: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<AcpSessionRuntimeEvent>>>,
    updates: Mutex<AcpSessionUpdateState>,
    /// What subscribers of `configOptionsRef` see.
    config_options: watch::Sender<Arc<Vec<Value>>>,
    pub start_state: Mutex<AcpStartState>,
    /// The `modelConfigId` of `AcpStartedState`, written before `start_state` becomes `Started`.
    pub model_config_id: Mutex<Option<String>>,
    startup_metadata: Mutex<Vec<Value>>,
    /// `notificationSemaphore`; see `take_notification_permit`.
    notification_permit: AcpPermit,
    /// Session updates that no permit holder has filtered yet.
    received: Mutex<VecDeque<Value>>,
    termination_error: Mutex<Option<AcpError>>,
    stopping: AtomicBool,
    termination_recorded: AcpDeferred,
    pub runtime_closed: AcpDeferred,
    pub prompt_serialization_permit: AcpPermit,
    pub session_load_permit: AcpPermit,
    pub prompt_dispatch_permit: AcpPermit,
    pub active_prompt: Mutex<Option<AcpActivePrompt>>,
    pub assistant_updates_open: AtomicBool,
    pub session_load_gate: SessionLoadGateRef,
    pub late_session_load: Mutex<Option<AcpLateSessionLoad>>,
    /// Counts mode, config, and model writes sent to the agent and the mode and config
    /// notifications it sent back. A late `session/load` response predates all of them, even a
    /// write still pending or a notification that left the mode state unchanged.
    session_change_count: AtomicU64,
    /// Counts applied `config_option_update`s; see `setConfigOption`.
    config_option_updates: AtomicU64,
}

/// `Effect.ensuring(Deferred.succeed(deferred, undefined))`.
struct SettleOnDrop<'a>(&'a AcpDeferred);

impl Drop for SettleOnDrop<'_> {
    fn drop(&mut self) {
        self.0.succeed(());
    }
}

/// The permit of `notificationSemaphore`. Releasing it filters the updates that came meanwhile.
pub struct AcpNotificationPermit<'a> {
    core: &'a AcpRuntimeCore,
    permit: Option<OwnedMutexGuard<()>>,
}

impl Drop for AcpNotificationPermit<'_> {
    fn drop(&mut self) {
        self.core.filter_received();
        self.permit = None;
        self.core.filter_received_if_free();
    }
}

impl AcpRuntimeCore {
    pub fn make(options: AcpSessionRuntimeOptions) -> Arc<Self> {
        let (events, queued_events) = mpsc::unbounded_channel();
        let updates = AcpSessionUpdateState::new(uuid::Uuid::new_v4().to_string());
        Arc::new(Self {
            options,
            events,
            queued_events: Arc::new(tokio::sync::Mutex::new(queued_events)),
            config_options: watch::Sender::new(Arc::clone(&updates.config_options)),
            updates: Mutex::new(updates),
            start_state: Mutex::default(),
            model_config_id: Mutex::default(),
            startup_metadata: Mutex::default(),
            notification_permit: AcpPermit::default(),
            received: Mutex::default(),
            termination_error: Mutex::default(),
            stopping: AtomicBool::new(false),
            termination_recorded: AcpDeferred::new(),
            runtime_closed: AcpDeferred::new(),
            prompt_serialization_permit: AcpPermit::default(),
            session_load_permit: AcpPermit::default(),
            prompt_dispatch_permit: AcpPermit::default(),
            active_prompt: Mutex::default(),
            assistant_updates_open: AtomicBool::new(true),
            session_load_gate: SessionLoadGateRef::default(),
            late_session_load: Mutex::default(),
            session_change_count: AtomicU64::new(0),
            config_option_updates: AtomicU64::new(0),
        })
    }

    /// The hooks of a process that only this runtime uses.
    pub fn connection_hooks(self: &Arc<Self>, scope: AcpScope) -> AcpConnectionHooks {
        let record = {
            let core = Arc::clone(self);
            move |error| -> futures::future::BoxFuture<'static, ()> {
                let core = Arc::clone(&core);
                Box::pin(async move { core.record_termination(error).await })
            }
        };
        AcpConnectionHooks {
            scope,
            on_stderr_failure: Arc::new(record.clone()),
            on_termination: Arc::new(record),
            on_incoming_request: self.options.on_incoming_request.clone(),
            on_outgoing_response_failure: self.options.on_outgoing_response_failure.clone(),
            on_outgoing_response: self.options.on_outgoing_response.clone(),
        }
    }

    /// `getEvents`. Streams share one queue, so each event reaches one of them.
    pub fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        let queue = Arc::clone(&self.queued_events);
        Box::pin(futures::stream::unfold(queue, |queue| async move {
            let event = queue.lock().await.recv().await?;
            Some((event, queue))
        }))
    }

    /// `Queue.offer(eventQueue, event)`.
    pub fn offer_event(&self, event: AcpSessionRuntimeEvent) {
        // The receiver lives as long as `self`.
        let _ = self.events.send(event);
    }

    /// For a runtime whose events nobody reads. The queue has no limit, and each changed option
    /// queues the agent's whole option list twice, which for hundreds of models adds up fast.
    pub fn discard_events(&self) {
        if let Ok(mut queued) = self.queued_events.try_lock() {
            queued.close();
            while queued.try_recv().is_ok() {}
        }
    }

    /// Changes the projected state and queues the events of the change, as one step.
    pub fn project<Events: IntoIterator<Item = AcpParsedSessionEvent>>(
        &self,
        change: impl FnOnce(&mut AcpSessionUpdateState) -> Events,
    ) {
        self.project_locked(&mut lock(&self.updates), change);
    }

    fn project_locked<Events: IntoIterator<Item = AcpParsedSessionEvent>>(
        &self,
        updates: &mut AcpSessionUpdateState,
        change: impl FnOnce(&mut AcpSessionUpdateState) -> Events,
    ) {
        let before = Arc::clone(&updates.config_options);
        let events = change(updates);
        if !Arc::ptr_eq(&before, &updates.config_options) {
            self.config_options
                .send_replace(Arc::clone(&updates.config_options));
        }
        for event in events {
            self.offer_event(AcpSessionRuntimeEvent::Parsed(event));
        }
    }

    /// `getModeState`.
    pub fn mode_state(&self) -> Option<AcpSessionModeState> {
        lock(&self.updates).mode_state.clone()
    }

    /// `getConfigOptions`.
    pub fn config_options(&self) -> Arc<Vec<Value>> {
        Arc::clone(&lock(&self.updates).config_options)
    }

    /// `configOptionChanges`. A subscriber that falls behind sees only the newest options.
    pub fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let mut changes = self.config_options.subscribe();
        changes.mark_changed();
        Box::pin(futures::stream::unfold(changes, |mut changes| async move {
            changes.changed().await.ok()?;
            let options = changes.borrow_and_update().as_ref().clone();
            Some((options, changes))
        }))
    }

    pub fn session_change_count(&self) -> u64 {
        self.session_change_count.load(Ordering::SeqCst)
    }

    pub fn config_option_update_count(&self) -> u64 {
        self.config_option_updates.load(Ordering::SeqCst)
    }

    /// Takes `startupMetadataRef`: the updates that arrived during the start.
    pub fn take_startup_metadata(&self) -> Vec<Value> {
        std::mem::take(&mut *lock(&self.startup_metadata))
    }

    pub fn termination_error(&self) -> Option<AcpError> {
        lock(&self.termination_error).clone()
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// `ensureConnected`.
    pub fn ensure_connected(&self) -> Result<(), AcpError> {
        if let Some(error) = self.termination_error() {
            return Err(error);
        }
        if self.is_stopping() {
            return Err(AcpError::transport(
                "The ACP session runtime is closed.",
                "",
            ));
        }
        Ok(())
    }

    /// `recordTermination`. The connection already put the process's stderr on an exit error.
    pub async fn record_termination(&self, error: AcpError) {
        if self.is_stopping() {
            return;
        }
        let first = {
            let mut updates = lock(&self.updates);
            let mut termination = lock(&self.termination_error);
            let first = termination.is_none();
            if first {
                *termination = Some(error.clone());
                self.project_locked(
                    &mut updates,
                    AcpSessionUpdateState::close_active_assistant_segment,
                );
                self.offer_event(AcpSessionRuntimeEvent::ConnectionTerminated {
                    error: error.clone(),
                });
            }
            first
        };
        if !first {
            self.termination_recorded.wait().await;
            return;
        }
        let _recorded = SettleOnDrop(&self.termination_recorded);
        if let Some(on_termination) = &self.options.on_termination {
            on_termination(error).await;
        }
    }

    /// `getStartedState`.
    pub fn get_started_state(&self) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        self.ensure_connected()?;
        match &*lock(&self.start_state) {
            AcpStartState::Started(result) => Ok(result.clone()),
            AcpStartState::NotStarted | AcpStartState::Starting(_) => {
                const NOT_STARTED: &str = "ACP session runtime has not been started";
                Err(AcpError::transport(NOT_STARTED, NOT_STARTED))
            }
        }
    }

    /// `processSessionUpdate`. An update that comes after the end of the connection is dropped.
    pub fn process_session_update(&self, notification: &Value) {
        let mut updates = lock(&self.updates);
        if lock(&self.termination_error).is_some() {
            return;
        }
        match update_kind(notification) {
            "config_option_update" => {
                self.config_option_updates.fetch_add(1, Ordering::SeqCst);
                self.session_change_count.fetch_add(1, Ordering::SeqCst);
            }
            "current_mode_update" => {
                self.session_change_count.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        self.project_locked(&mut updates, |updates| {
            updates.handle_session_update(notification)
        });
    }

    /// `notificationSemaphore.withPermit`, held until the guard drops. Updates that arrived before
    /// it are filtered first. Do not make a logged request while holding it.
    pub async fn take_notification_permit(&self) -> AcpNotificationPermit<'_> {
        let permit = self.notification_permit.take().await;
        self.filter_received();
        AcpNotificationPermit {
            core: self,
            permit: Some(permit),
        }
    }

    /// Takes one update and returns at once. The connection reads for every session of the agent
    /// process, so it must not wait here for a permit that this session holds.
    fn queue_session_update(&self, notification: Value) {
        lock(&self.received).push_back(notification);
        self.filter_received_if_free();
    }

    /// Only for the permit's holder.
    fn filter_received(&self) {
        loop {
            let next = lock(&self.received).pop_front();
            let Some(notification) = next else {
                return;
            };
            self.receive_session_update(notification);
        }
    }

    /// Whoever holds the permit filters the updates when it is released.
    fn filter_received_if_free(&self) {
        while !lock(&self.received).is_empty() {
            let Some(_permit) = self.notification_permit.take_if_available() else {
                return;
            };
            self.filter_received();
        }
    }

    fn receive_session_update(&self, notification: Value) {
        if lock(&self.termination_error).is_some() {
            return;
        }
        let session_id = notification["sessionId"].as_str();
        let kind = update_kind(&notification);
        // A different session can still have an in-flight prompt while this load replays history,
        // so quarantine only the loading session.
        let loading_this_session = {
            let mut gate = lock(&self.session_load_gate);
            match gate.as_mut() {
                Some(gate) if gate.active && session_id == Some(gate.session_id.as_str()) => {
                    if session_update_counts_as_load_replay_activity(
                        &notification,
                        Some(&gate.session_id),
                    ) {
                        gate.last_activity_at = Some(Instant::now());
                    }
                    true
                }
                _ => false,
            }
        };
        if session_update_is_replay(&notification) {
            return;
        }
        let started_session_id = match &*lock(&self.start_state) {
            AcpStartState::Starting(_) => {
                if is_startup_metadata_update(&notification) {
                    self.keep_startup_metadata(notification);
                }
                return;
            }
            AcpStartState::Started(result) => Some(result.session_id.clone()),
            AcpStartState::NotStarted => None,
        };
        if loading_this_session {
            if kind == "config_option_update"
                && let Some(gate) = lock(&self.session_load_gate).as_mut()
            {
                gate.candidate_config_options =
                    notification["update"]["configOptions"].as_array().cloned();
            }
            return;
        }
        // One runtime projects one root ACP session. Child-session updates need explicit lineage
        // routing and must never be flattened into this stream.
        if started_session_id.is_none() || started_session_id.as_deref() != session_id {
            return;
        }
        if !self.assistant_updates_open.load(Ordering::SeqCst)
            && matches!(kind, "agent_message_chunk" | "agent_thought_chunk")
        {
            return;
        }
        self.process_session_update(&notification);
    }

    fn keep_startup_metadata(&self, notification: Value) {
        let mut kept = lock(&self.startup_metadata);
        kept.retain(|previous| {
            previous["sessionId"] != notification["sessionId"]
                || update_kind(previous) != update_kind(&notification)
        });
        kept.push(notification);
        let extra = kept.len().saturating_sub(MAX_STARTUP_METADATA_UPDATES);
        kept.drain(..extra);
    }

    /// `logRequest`.
    pub(super) async fn log_request(&self, event: AcpSessionRequestLogEvent) {
        if let Some(request_logger) = &self.options.request_logger {
            request_logger(event).await;
        }
    }
}

fn update_kind(notification: &Value) -> &str {
    notification["update"]["sessionUpdate"]
        .as_str()
        .unwrap_or_default()
}

fn log_event(
    method: &str,
    payload: &Value,
    status: AcpSessionRequestStatus,
) -> AcpSessionRequestLogEvent {
    AcpSessionRequestLogEvent {
        method: method.to_owned(),
        payload: payload.clone(),
        status,
        result: None,
        cause: None,
    }
}

/// Logs a request as failed when its caller is interrupted, which drops it.
struct InterruptedRequest<'a> {
    core: &'a Arc<AcpRuntimeCore>,
    method: &'a str,
    payload: &'a Value,
    armed: bool,
}

impl Drop for InterruptedRequest<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Ok(runtime) = Handle::try_current()
        {
            let core = Arc::clone(self.core);
            let event = log_event(self.method, self.payload, AcpSessionRequestStatus::Failed);
            runtime.spawn(async move { core.log_request(event).await });
        }
    }
}

/// The state of one runtime and its connection. Clones share both.
#[derive(Clone)]
pub struct AcpRuntimeState {
    pub core: Arc<AcpRuntimeCore>,
    pub connection: AcpRuntimeConnection,
    /// Shared by the sessions on one pooled connection, which initialize it once.
    pub initialize_state: AcpInitializeStateRef,
    pub runtime_scope: AcpScope,
}

impl AcpRuntimeState {
    /// Starts to read the session updates of `connection`, which `core`'s hooks were given to.
    pub async fn make(
        core: Arc<AcpRuntimeCore>,
        connection: AcpRuntimeConnection,
        runtime_scope: AcpScope,
    ) -> Self {
        let receiver = Arc::clone(&core);
        let on_session_update: Notify = Arc::new(move |notification| {
            receiver.queue_session_update(notification);
            Box::pin(std::future::ready(Ok(())))
        });
        match &connection.route {
            Some(route) => route.handlers.handle_session_update(on_session_update),
            None => connection.acp.handle_session_update(on_session_update),
        }
        let closing = Arc::clone(&core);
        runtime_scope
            .add_finalizer(async move {
                closing.stopping.store(true, Ordering::SeqCst);
                closing.runtime_closed.succeed(());
            })
            .await;
        Self {
            initialize_state: connection.initialize_state.clone().unwrap_or_default(),
            core,
            connection,
            runtime_scope,
        }
    }

    fn claim(&self, value: &Value) {
        if let Some(route) = &self.connection.route {
            route.claim(value);
        }
    }

    /// `withStartupTimeout`.
    pub async fn with_startup_timeout<T>(
        &self,
        method: &str,
        request: impl Future<Output = Result<T, AcpError>>,
    ) -> Result<T, AcpError> {
        with_startup_timeout(method, self.startup_timeout(), request).await
    }

    pub fn startup_timeout(&self) -> Duration {
        self.core
            .options
            .startup_timeout
            .unwrap_or(STARTUP_REQUEST_TIMEOUT)
    }

    /// `runLoggedRequest`. `payload` is what the log gets, so a caller can leave secrets out.
    pub async fn run_logged_request(
        &self,
        method: &str,
        payload: &Value,
        request: impl Future<Output = Result<Value, AcpError>>,
    ) -> Result<Value, AcpError> {
        let core = &self.core;
        self.claim(payload);
        core.log_request(log_event(method, payload, AcpSessionRequestStatus::Started))
            .await;
        let mut interrupted = InterruptedRequest {
            core,
            method,
            payload,
            armed: true,
        };
        let answer = if core.options.on_stderr.is_some() {
            tokio::select! {
                biased;
                answer = request => answer,
                error = self.connection.stderr_failure.wait() => Err(error),
            }
        } else {
            request.await
        };
        // The updates the agent sent before its answer come first, also those that wait.
        drop(core.take_notification_permit().await);
        let answer = match answer {
            Ok(result) => Ok(result),
            Err(error) => Err(self.connection.process.enrich_exit_error(error).await),
        };
        let event = match &answer {
            Ok(result) => {
                self.claim(result);
                AcpSessionRequestLogEvent {
                    result: Some(result.clone()),
                    ..log_event(method, payload, AcpSessionRequestStatus::Succeeded)
                }
            }
            Err(error) => {
                interrupted.armed = false;
                AcpSessionRequestLogEvent {
                    cause: Some(error.clone()),
                    ..log_event(method, payload, AcpSessionRequestStatus::Failed)
                }
            }
        };
        core.log_request(event).await;
        interrupted.armed = false;
        answer
    }

    /// `runLoggedSessionWrite`.
    pub async fn run_logged_session_write(
        &self,
        method: &str,
        payload: &Value,
        request: impl Future<Output = Result<Value, AcpError>>,
    ) -> Result<Value, AcpError> {
        self.core
            .session_change_count
            .fetch_add(1, Ordering::SeqCst);
        self.run_logged_request(method, payload, request).await
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
pub(crate) mod tests;

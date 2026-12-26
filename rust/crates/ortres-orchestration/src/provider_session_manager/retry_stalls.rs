//! `makeRetryStallWatch`: stops a turn whose provider announced a retry and never resumed.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_provider::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderRetry,
    ProviderAdapterV2Event, SettledTurnStatus, TurnTerminal, TurnTerminalFailed,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2InterruptInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::thread_records::records::{
    ProjectionProviderControlTarget, get_provider_control_context,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::fibers::{Fiber, FiberScope};
use super::live_sessions::{LiveSessionEntry, lock};
use super::manager::Manager;
use super::{Cause, PROVIDER_RETRY_STALL_TIMEOUT_MS};

/// `ProviderRetryItem`: what the watch needs of a turn item of type `error` with a provider thread,
/// a provider turn and `retry`.
#[derive(Debug)]
pub(super) struct ProviderRetryItem {
    id: String,
    thread_id: String,
    provider_thread_id: String,
    provider_turn_id: String,
    ordinal: u64,
    started_at: Option<String>,
    failure: OrchestrationV2ProviderFailure,
    retry: OrchestrationV2ProviderRetry,
}

impl ProviderRetryItem {
    fn read(turn_item: &Value) -> Option<Self> {
        if turn_item["type"] != "error" {
            return None;
        }
        let text = |key: &str| turn_item[key].as_str().map(str::to_owned);
        Some(Self {
            id: text("id")?,
            thread_id: text("threadId")?,
            provider_thread_id: text("providerThreadId")?,
            provider_turn_id: text("providerTurnId")?,
            ordinal: turn_item["ordinal"].as_u64()?,
            started_at: text("startedAt"),
            failure: Deserialize::deserialize(&turn_item["failure"]).ok()?,
            retry: Deserialize::deserialize(turn_item.get("retry")?).ok()?,
        })
    }
}

/// What `trackProviderRetry` answers.
pub(super) struct TrackedRetry {
    /// The event to go on with: a terminal that a stall caused is reported as the retry's failure.
    pub(super) event: ProviderAdapterV2Event,
    pub(super) armed: Option<Arc<ProviderRetryItem>>,
    /// A provider turn id.
    pub(super) settled: Option<String>,
}

impl TrackedRetry {
    fn untracked(event: ProviderAdapterV2Event) -> Self {
        Self {
            event,
            armed: None,
            settled: None,
        }
    }

    fn settled(event: ProviderAdapterV2Event, provider_turn_id: String) -> Self {
        Self {
            settled: Some(provider_turn_id),
            ..Self::untracked(event)
        }
    }
}

/// All by provider turn id. A retry is its `Arc`: the same turn can announce an equal one again.
#[derive(Default)]
pub(super) struct RetryStalls {
    running_retries: HashMap<String, Arc<ProviderRetryItem>>,
    stalled_retries: HashMap<String, Arc<ProviderRetryItem>>,
    /// Timers that still wait. One that stops its turn has left, so nothing here is worth waiting
    /// for.
    stall_timers: HashMap<String, Fiber>,
    /// Claude and Pi keep the retry row running while a recovered reply streams, so any event on
    /// the retry's thread counts as the provider being alive.
    active_since_check: HashSet<String>,
}

/// What a stall timer finds once its window is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AfterWindow {
    Settled,
    Active,
    Stalled,
}

impl RetryStalls {
    /// `runningRetries.get(item.providerTurnId) === item`
    fn is_running(&self, item: &Arc<ProviderRetryItem>) -> bool {
        let running = self.running_retries.get(&item.provider_turn_id);
        running.is_some_and(|running| Arc::ptr_eq(running, item))
    }

    /// `noteThreadActivity`
    fn note_thread_activity(&mut self, event: &ProviderAdapterV2Event) {
        let record = match event {
            ProviderAdapterV2Event::TurnItemUpdated(event) => &event.turn_item,
            ProviderAdapterV2Event::MessageUpdated(event) => &event.message,
            ProviderAdapterV2Event::NodeUpdated(event) => &event.node,
            ProviderAdapterV2Event::PlanUpdated(event) => &event.plan,
            _ => return,
        };
        for item in self.running_retries.values() {
            if record["threadId"] == item.thread_id.as_str() {
                (self.active_since_check).insert(item.provider_turn_id.clone());
            }
        }
    }

    /// `trackProviderRetry`
    pub(super) fn track_provider_retry(&mut self, event: ProviderAdapterV2Event) -> TrackedRetry {
        self.note_thread_activity(&event);
        match event {
            ProviderAdapterV2Event::TurnItemUpdated(updated) => {
                let item = ProviderRetryItem::read(&updated.turn_item);
                let running = updated.turn_item["status"] == "running";
                let event = ProviderAdapterV2Event::TurnItemUpdated(updated);
                let Some(item) = item else {
                    return TrackedRetry::untracked(event);
                };
                let provider_turn_id = item.provider_turn_id.clone();
                if running {
                    let item = Arc::new(item);
                    (self.running_retries).insert(provider_turn_id, Arc::clone(&item));
                    return TrackedRetry {
                        armed: Some(item),
                        ..TrackedRetry::untracked(event)
                    };
                }
                // A stall marker is set only once the stop is sent, so only the terminal clears it.
                self.running_retries.remove(&provider_turn_id);
                TrackedRetry::settled(event, provider_turn_id)
            }
            ProviderAdapterV2Event::ProviderTurnUpdated(mut updated) => {
                let status = updated.provider_turn["status"].as_str().unwrap_or_default();
                let settled = updated.provider_turn["id"].as_str().map(str::to_owned);
                let stopped = matches!(status, "interrupted" | "cancelled");
                let settled = settled.filter(|_| status != "running");
                if let Some(provider_turn_id) = &settled {
                    self.running_retries.remove(provider_turn_id);
                    if stopped && self.stalled_retries.contains_key(provider_turn_id) {
                        updated.provider_turn["status"] = json!("failed");
                    }
                }
                TrackedRetry {
                    settled,
                    ..TrackedRetry::untracked(ProviderAdapterV2Event::ProviderTurnUpdated(updated))
                }
            }
            ProviderAdapterV2Event::TurnTerminal(terminal) => {
                let provider_turn_id = match &terminal {
                    TurnTerminal::Failed(ended) => ended.provider_turn_id.clone(),
                    TurnTerminal::Settled(ended) => ended.provider_turn_id.clone(),
                };
                self.running_retries.remove(&provider_turn_id);
                let stalled = self.stalled_retries.remove(&provider_turn_id);
                let terminal = match stalled {
                    Some(stalled) => fail_stalled_turn(terminal, &stalled),
                    None => terminal,
                };
                let event = ProviderAdapterV2Event::TurnTerminal(terminal);
                TrackedRetry::settled(event, provider_turn_id)
            }
            event => TrackedRetry::untracked(event),
        }
    }

    /// Decides in one step, so that whatever the event pump tracked before it counts.
    pub(super) fn after_window(&mut self, item: &Arc<ProviderRetryItem>) -> AfterWindow {
        if !self.is_running(item) {
            return AfterWindow::Settled;
        }
        // Only a thread that stayed silent for a whole window has stalled.
        if self.active_since_check.remove(&item.provider_turn_id) {
            return AfterWindow::Active;
        }
        // The terminal this stop causes must not interrupt the stop itself.
        self.stall_timers.remove(&item.provider_turn_id);
        AfterWindow::Stalled
    }
}

/// `makeRetryStallWatch(entry)`. The event pump owns it: dropping it ends its timers, and the stops
/// they started.
pub(super) struct RetryStallWatch {
    watched: Arc<WatchedSession>,
    timers: FiberScope,
}

struct WatchedSession {
    manager: Arc<Manager>,
    entry: LiveSessionEntry,
    stalls: Mutex<RetryStalls>,
}

impl RetryStallWatch {
    pub(super) fn new(manager: &Arc<Manager>, entry: &LiveSessionEntry) -> Self {
        Self {
            watched: Arc::new(WatchedSession {
                manager: Arc::clone(manager),
                entry: entry.clone(),
                stalls: Mutex::default(),
            }),
            timers: FiberScope::new(),
        }
    }

    /// `track`
    pub(super) fn track(&mut self, event: ProviderAdapterV2Event) -> TrackedRetry {
        lock(&self.watched.stalls).track_provider_retry(event)
    }

    /// `update`. It never waits for a stop it started: the terminal of that stop comes through the
    /// pump that calls this.
    pub(super) async fn update(&mut self, tracked: &TrackedRetry) {
        if let Some(item) = &tracked.armed {
            self.stop_stall_timer(&item.provider_turn_id).await;
            self.start_stall_timer(item);
        } else if let Some(provider_turn_id) = &tracked.settled {
            self.stop_stall_timer(provider_turn_id).await;
        }
    }

    /// `stopStallTimer`
    async fn stop_stall_timer(&self, provider_turn_id: &str) {
        let timer = {
            let mut stalls = lock(&self.watched.stalls);
            stalls.active_since_check.remove(provider_turn_id);
            stalls.stall_timers.remove(provider_turn_id)
        };
        if let Some(timer) = timer {
            timer.interrupt().await;
        }
    }

    fn start_stall_timer(&self, item: &Arc<ProviderRetryItem>) {
        let retry_delay_ms = item.retry.retry_delay_ms.unwrap_or(0);
        let window_ms = i64::try_from(retry_delay_ms)
            .unwrap_or(i64::MAX)
            .saturating_add(PROVIDER_RETRY_STALL_TIMEOUT_MS);
        // The window starts now, not when the timer first runs.
        let window = self.watched.manager.sleep(window_ms);
        let timer = Arc::clone(&self.watched).run_stall_timer(Arc::clone(item), window_ms, window);
        let mut stalls = lock(&self.watched.stalls);
        let timer = self.timers.fork(timer);
        (stalls.stall_timers).insert(item.provider_turn_id.clone(), timer);
    }
}

impl WatchedSession {
    async fn run_stall_timer(
        self: Arc<Self>,
        item: Arc<ProviderRetryItem>,
        window_ms: i64,
        mut window: BoxFuture<'static, ()>,
    ) {
        loop {
            window.await;
            let after_window = lock(&self.stalls).after_window(&item);
            match after_window {
                AfterWindow::Settled => return,
                AfterWindow::Active => window = self.manager.sleep(window_ms),
                AfterWindow::Stalled => break,
            }
        }
        if let Err(cause) = self.stop_stalled_retry(&item).await {
            lock(&self.stalls)
                .stalled_retries
                .remove(&item.provider_turn_id);
            tracing::warn!(
                provider_session_id = self.entry.runtime.provider_session_id,
                ?cause,
                "orchestration-v2.provider-retry-stall-stop-failed"
            );
        }
    }

    /// `stopStalledRetry`: stops the stalled turn; its interrupted terminal is then reported as the
    /// retry's failure.
    async fn stop_stalled_retry(&self, item: &Arc<ProviderRetryItem>) -> Result<(), Cause> {
        let runtime = &self.entry.runtime;
        let provider_session_id = &runtime.provider_session_id;
        let current = self.manager.sessions.get(provider_session_id);
        if !current.is_some_and(|current| current.is_same_session(runtime)) {
            return Ok(());
        }
        let target = ProjectionProviderControlTarget {
            provider_thread_id: item.provider_thread_id.clone(),
            provider_turn_id: item.provider_turn_id.clone(),
            ..ProjectionProviderControlTarget::default()
        };
        let read =
            |connection: &_| get_provider_control_context(connection, &item.thread_id, &target);
        let context = self.manager.services.projection_store.read(read).await;
        let context = context.map_err(ProjectionStoreV2Error::from)?;
        let Some(provider_thread) = context.provider_thread else {
            return Ok(());
        };
        {
            let mut stalls = lock(&self.stalls);
            if !stalls.is_running(item) {
                return Ok(());
            }
            (stalls.stalled_retries).insert(item.provider_turn_id.clone(), Arc::clone(item));
        }
        let interrupted =
            (self.entry.exposed_runtime).interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread,
                provider_turn_id: item.provider_turn_id.clone(),
                request_runtime_restart: None,
            });
        match interrupted.await {
            // A slow stop can still end the turn later, so that terminal keeps the retry failure.
            Err(error @ ProviderAdapterV2Error::InterruptTimeout { .. }) => {
                let cause = Cause::from(error);
                tracing::warn!(
                    provider_session_id,
                    ?cause,
                    "orchestration-v2.provider-retry-stall-stop-timed-out"
                );
                Ok(())
            }
            interrupted => interrupted.map_err(Cause::from),
        }
    }
}

/// The terminal of a turn that was stopped because its retry stalled.
fn fail_stalled_turn(terminal: TurnTerminal, stalled: &ProviderRetryItem) -> TurnTerminal {
    match terminal {
        TurnTerminal::Settled(ended) if ended.status != SettledTurnStatus::Completed => {
            TurnTerminal::Failed(TurnTerminalFailed {
                driver: ended.driver,
                provider_thread_id: ended.provider_thread_id,
                provider_turn_id: ended.provider_turn_id,
                run_ordinal: ended.run_ordinal,
                failure_item_ordinal: stalled.ordinal,
                failure_item_id: Some(stalled.id.clone()),
                status: FailedTurnStatus::Failed,
                failure: OrchestrationV2ProviderFailure {
                    retryable: Some(false),
                    ..stalled.failure.clone()
                },
                retry: Some(stalled.retry),
                retry_started_at: stalled.started_at.clone(),
                thread_disposition: ended.thread_disposition,
                prompt_dropped: None,
                child_turns_continue: None,
                retained_runtime_request_ids: ended.retained_runtime_request_ids,
            })
        }
        terminal => terminal,
    }
}

#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/inference/InferenceAdmission.ts`: who gets a generation slot on an
//! inference server, and in which order the others wait.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, FutureExt as _};
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::inference_server_registry::InferenceServerRegistry;
use super::inference_server_registry::served_context_window_for_model::find_snapshot;
use crate::usage::usage_limit_sources::GetSettings;

/// Scheduled and background requests waiting this long rank with interactive ones, so none
/// starve.
pub const AGING_MS: i64 = 30_000;
/// Per server; past this the gateway refuses instead of queueing.
pub const MAX_WAITING: usize = 64;
/// Local generations can run for minutes, so the wait bound is generous.
pub const MAX_WAIT_MS: u64 = 10 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceAdmissionErrorReason {
    QueueFull,
    TimedOut,
}

/// `InferenceAdmissionError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag")]
pub struct InferenceAdmissionError {
    pub reason: InferenceAdmissionErrorReason,
    pub message: String,
}

/// `InferenceRequestPurpose` (`packages/contracts`), by rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InferenceRequestPurpose {
    Interactive,
    Scheduled,
    Background,
}

/// `AdmissionTicket`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdmissionTicket {
    pub server_id: String,
    pub purpose: InferenceRequestPurpose,
    pub thread_id: Option<String>,
}

/// The scope that holds a slot; dropping it frees the slot.
pub type AdmissionScope = Box<dyn Send>;

/// `InferenceAdmission`.
pub trait InferenceAdmission: Send + Sync {
    /// Waits for a generation slot on the ticket's server. Dropping the wait leaves the queue.
    fn admit(
        &self,
        ticket: AdmissionTicket,
    ) -> BoxFuture<'static, Result<AdmissionScope, InferenceAdmissionError>>;
}

struct Entry {
    seq: u64,
    ticket: AdmissionTicket,
    enqueued_at: i64,
    granted: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct ServerQueue {
    active: Vec<Entry>,
    waiting: Vec<Entry>,
}

impl ServerQueue {
    fn order_waiting(&mut self, now: i64) {
        self.waiting.sort_by_key(|entry| {
            let rank = if now - entry.enqueued_at >= AGING_MS {
                InferenceRequestPurpose::Interactive
            } else {
                entry.ticket.purpose
            };
            (rank, entry.seq)
        });
    }

    /// `dispatch`: moves waiters into free slots, best first, and wakes them.
    fn dispatch(&mut self, capacity: usize, now: i64) {
        self.order_waiting(now);
        let free = capacity.saturating_sub(self.active.len());
        for mut entry in self.waiting.drain(..free.min(self.waiting.len())) {
            if let Some(granted) = entry.granted.take() {
                // An abandoned waiter leaves by its own guard.
                let _ = granted.send(());
            }
            self.active.push(entry);
        }
    }

    /// `toSnapshot`: an `InferenceGatewayQueue`. The waiting entries are already in order.
    fn to_snapshot(&self, capacity: usize) -> Value {
        let request = |entry: &Entry| {
            let mut request = json!({});
            if let Some(thread_id) = &entry.ticket.thread_id {
                request["threadId"] = json!(thread_id);
            }
            request["purpose"] = json!(entry.ticket.purpose);
            request
        };
        let waiting = self.waiting.iter().enumerate().map(|(index, entry)| {
            let mut request = request(entry);
            request["position"] = json!(index + 1);
            request
        });
        json!({
            "capacity": capacity,
            "active": self.active.iter().map(request).collect::<Vec<_>>(),
            "waiting": waiting.collect::<Vec<_>>(),
        })
    }
}

/// `InferenceAdmissionOptions`, with the clock.
pub struct InferenceAdmissionOptions {
    pub capacity: Arc<dyn Fn(&str) -> BoxFuture<'static, usize> + Send + Sync>,
    pub publish: Arc<dyn Fn(&str, Value) -> BoxFuture<'static, ()> + Send + Sync>,
    /// `Clock.currentTimeMillis`.
    pub now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Sleep,
}

#[derive(Default)]
struct Queues {
    by_server: HashMap<String, ServerQueue>,
    next_seq: u64,
}

struct Admission {
    options: InferenceAdmissionOptions,
    queues: Mutex<Queues>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Admission {
    /// Applies `change`, fills free slots, wakes whoever got one, and publishes the result.
    async fn update(&self, server_id: &str, change: impl FnOnce(&mut ServerQueue)) {
        let capacity = (self.options.capacity)(server_id).await;
        let now = (self.options.now_millis)();
        let snapshot = {
            let mut queues = lock(&self.queues);
            let queue = queues.by_server.entry(server_id.to_owned()).or_default();
            change(queue);
            queue.dispatch(capacity, now);
            queue.to_snapshot(capacity)
        };
        (self.options.publish)(server_id, snapshot).await;
    }

    async fn remove(&self, server_id: &str, seq: u64) {
        self.update(server_id, |queue| {
            queue.active.retain(|entry| entry.seq != seq);
            queue.waiting.retain(|entry| entry.seq != seq);
        })
        .await;
    }
}

/// Takes its entry out of the queue when dropped.
struct Admitted {
    admission: Arc<Admission>,
    server_id: String,
    seq: u64,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        // Without a runtime the server is shutting down, and no one is left to wake.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let admission = self.admission.clone();
            let server_id = std::mem::take(&mut self.server_id);
            let seq = self.seq;
            runtime.spawn(async move { admission.remove(&server_id, seq).await });
        }
    }
}

impl InferenceAdmission for Arc<Admission> {
    fn admit(
        &self,
        ticket: AdmissionTicket,
    ) -> BoxFuture<'static, Result<AdmissionScope, InferenceAdmissionError>> {
        let admission = self.clone();
        async move {
            let server_id = ticket.server_id.clone();
            let seq = {
                let mut queues = lock(&admission.queues);
                let seq = queues.next_seq;
                queues.next_seq += 1;
                let queue = queues.by_server.get(&server_id);
                if queue.is_some_and(|queue| queue.waiting.len() >= MAX_WAITING) {
                    return Err(InferenceAdmissionError {
                        reason: InferenceAdmissionErrorReason::QueueFull,
                        message: format!(
                            "{MAX_WAITING} requests are already waiting for this inference server."
                        ),
                    });
                }
                seq
            };
            let (granted, admitted) = oneshot::channel();
            let entry = Entry {
                seq,
                ticket,
                enqueued_at: (admission.options.now_millis)(),
                granted: Some(granted),
            };
            let scope = Admitted {
                admission: admission.clone(),
                server_id: server_id.clone(),
                seq,
            };
            admission
                .update(&server_id, |queue| queue.waiting.push(entry))
                .await;
            let waited = timeout_option(&admission.options.sleep, MAX_WAIT_MS, admitted);
            if waited.await.is_none() {
                admission.remove(&server_id, seq).await;
                return Err(InferenceAdmissionError {
                    reason: InferenceAdmissionErrorReason::TimedOut,
                    message: "No inference slot freed up within 10 minutes.".to_owned(),
                });
            }
            Ok(Box::new(scope) as AdmissionScope)
        }
        .boxed()
    }
}

/// `makeWithOptions`.
pub fn make_with_options(options: InferenceAdmissionOptions) -> Arc<dyn InferenceAdmission> {
    Arc::new(Arc::new(Admission {
        options,
        queues: Mutex::default(),
    }))
}

fn as_capacity(value: Option<&Value>) -> Option<usize> {
    usize::try_from(value?.as_u64()?).ok()
}

/// `layer`. Capacity is the configured maxConcurrency, else what the probe verified for the
/// engine, else 1. Queue state rides on the server's snapshot.
pub fn layer(
    get_settings: GetSettings,
    registry: Arc<dyn InferenceServerRegistry>,
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    sleep: Sleep,
) -> Arc<dyn InferenceAdmission> {
    let snapshots = registry.clone();
    make_with_options(InferenceAdmissionOptions {
        capacity: Arc::new(move |server_id| {
            let (get_settings, snapshots) = (get_settings.clone(), snapshots.clone());
            let server_id = server_id.to_owned();
            async move {
                let settings = get_settings().await;
                let servers = settings
                    .as_ref()
                    .and_then(|settings| settings.get("inferenceServers"));
                let config = servers.and_then(|servers| servers.get(&server_id));
                let configured = config.and_then(|config| config.get("maxConcurrency"));
                as_capacity(configured)
                    .or_else(|| {
                        let current = snapshots.current();
                        let snapshot = find_snapshot(&current, &server_id)?;
                        as_capacity(snapshot.get("maxConcurrentRequests"))
                    })
                    .unwrap_or(1)
            }
            .boxed()
        }),
        publish: Arc::new(move |server_id, queue| {
            let registry = registry.clone();
            let server_id = server_id.to_owned();
            async move { registry.publish_gateway_queue(&server_id, queue).await }.boxed()
        }),
        now_millis,
        sleep,
    })
}

#[cfg(test)]
#[path = "inference_admission_tests.rs"]
mod inference_admission_tests;

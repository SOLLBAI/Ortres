#![allow(dead_code, clippy::module_inception)]
//! Port of `apps/server/src/resourceMonitor/ResourceMonitor.ts`.
//!
//! `NativeMonitorClient` comes in from outside: its service is not ported.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Semaphore, broadcast};
use tokio::task::JoinSet;

use crate::resource_attribution::{ResourceAttribution, ResourceAttributionSnapshot};
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    BackgroundBooleanState, DesktopHostChannel, DesktopHostPowerSnapshot, DesktopHostSnapshot,
    HostPowerSource, HostPowerThermalState,
};
use crate::resource_monitor::desktop_host_channel::{
    DesktopHostChannelHealth, DesktopHostControlError,
};
use crate::resource_monitor::model;
use crate::resource_monitor::model::aggregate::merge_processes;
use crate::resource_monitor::model::{
    MergeProcessesInput, MonitorCounters, ProcessState, ResourceMonitorGroups,
    ResourceMonitorProcess, ResourceMonitorSnapshotEvent, empty_monitor_counters,
};
use crate::resource_monitor::native_monitor_client::{
    NativeMonitorClientError, NativeMonitorClientHealth, NativeMonitorSnapshot,
};
use crate::resource_monitor::resource_monitor_history::{
    BuildResourceMonitorHistoryInput, ResourceMonitorHistoryWithLegacyBuckets,
    build_resource_monitor_history, normalize_resource_monitor_history_input,
};
use crate::subscribe_before_snapshot::{SnapshotSubscription, subscribe_before_snapshot};

pub mod bridge;
pub mod methods;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `ResourceMonitorRefreshFailed`.
#[derive(Debug)]
pub struct ResourceMonitorRefreshFailed {
    pub operation: String,
    pub cause: NativeMonitorClientError,
}

impl ResourceMonitorRefreshFailed {
    pub fn message(&self) -> String {
        format!("Resource monitoring operation '{}' failed.", self.operation)
    }
}

/// One entry of `setExternalProcesses`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalProcess {
    pub pid: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time_ms: Option<i64>,
}

/// The `NativeMonitorClient` methods this service calls.
pub trait NativeMonitorClient: Send + Sync + 'static {
    fn subscribe_health(
        &self,
    ) -> (
        NativeMonitorClientHealth,
        BoxStream<'static, NativeMonitorClientHealth>,
    );
    fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth>;
    fn set_external_processes(
        &self,
        processes: Vec<ExternalProcess>,
    ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>>;
    fn set_host_power_state(
        &self,
        power: DesktopHostPowerSnapshot,
    ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>>;
    fn snapshots(
        &self,
    ) -> BoxStream<'static, Result<NativeMonitorSnapshot, NativeMonitorClientError>>;
    fn sample_now(&self) -> BoxFuture<'_, Result<NativeMonitorSnapshot, NativeMonitorClientError>>;
    fn read_history(
        &self,
        window_ms: i64,
    ) -> BoxFuture<'_, Result<Vec<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>>;
    fn retry(&self) -> BoxFuture<'_, bool>;
}

/// The `DesktopHostChannel` methods this service calls.
pub trait DesktopReceiver: Send + Sync + 'static {
    fn subscribe_health(
        &self,
    ) -> (
        DesktopHostChannelHealth,
        BoxStream<'static, DesktopHostChannelHealth>,
    );
    fn subscribe(
        &self,
    ) -> (
        Option<DesktopHostSnapshot>,
        BoxStream<'static, DesktopHostSnapshot>,
    );
    fn health(&self) -> DesktopHostChannelHealth;
    fn set_diagnostics_demand(
        &self,
        enabled: bool,
    ) -> BoxFuture<'_, Result<(), DesktopHostControlError>>;
}

/// `ResourceAttribution.snapshot`.
pub trait AttributionSnapshots: Send + Sync + 'static {
    fn snapshot(&self) -> BoxFuture<'_, ResourceAttributionSnapshot>;
}

impl AttributionSnapshots for ResourceAttribution {
    fn snapshot(&self) -> BoxFuture<'_, ResourceAttributionSnapshot> {
        ResourceAttribution::snapshot(self).boxed()
    }
}

/// A sliding `PubSub` read as a stream: a slow reader skips to what is still buffered.
fn sliding_stream<T: Clone + Send + 'static>(
    changes: broadcast::Receiver<T>,
) -> BoxStream<'static, T> {
    stream::unfold(changes, |mut changes| async move {
        loop {
            match changes.recv().await {
                Ok(change) => return Some((change, changes)),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .boxed()
}

impl DesktopReceiver for DesktopHostChannel {
    fn subscribe_health(
        &self,
    ) -> (
        DesktopHostChannelHealth,
        BoxStream<'static, DesktopHostChannelHealth>,
    ) {
        let subscription = DesktopHostChannel::subscribe_health(self);
        (subscription.latest, sliding_stream(subscription.changes))
    }

    fn subscribe(
        &self,
    ) -> (
        Option<DesktopHostSnapshot>,
        BoxStream<'static, DesktopHostSnapshot>,
    ) {
        let subscription = DesktopHostChannel::subscribe(self);
        (subscription.latest, sliding_stream(subscription.changes))
    }

    fn health(&self) -> DesktopHostChannelHealth {
        DesktopHostChannel::health(self)
    }

    fn set_diagnostics_demand(
        &self,
        enabled: bool,
    ) -> BoxFuture<'_, Result<(), DesktopHostControlError>> {
        DesktopHostChannel::set_diagnostics_demand(self, enabled).boxed()
    }
}

/// The contract's `ResourceMonitorSourceHealth`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceMonitorSourceHealth {
    pub status: String,
    pub last_sample_at: Option<String>,
    pub last_error: Option<String>,
}

/// The contract's `ResourceMonitorHealth`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceMonitorHealth {
    pub native: ResourceMonitorSourceHealth,
    pub desktop: ResourceMonitorSourceHealth,
    pub sidecar_version: Option<String>,
    pub sidecar_pid: Option<i64>,
    pub restart_count: i64,
    pub collection_duration_micros: i64,
    pub scanned_process_count: i64,
    pub retained_process_count: i64,
    pub inaccessible_process_count: i64,
}

/// The contract's `ResourceMonitorSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMonitorSnapshot {
    pub read_at_ms: i64,
    pub sample_interval_ms: i64,
    pub processes: Vec<ResourceMonitorProcess>,
    pub groups: ResourceMonitorGroups,
    pub power: DesktopHostPowerSnapshot,
    pub speed_limit_percent: Option<f64>,
    pub attribution: ResourceAttributionSnapshot,
    pub health: ResourceMonitorHealth,
}

struct MonitorState {
    native_snapshot: Option<ResourceMonitorSnapshotEvent>,
    desktop_snapshot: Option<DesktopHostSnapshot>,
    previous: HashMap<String, ProcessState>,
    counters: MonitorCounters,
    latest: ResourceMonitorSnapshot,
    last_native_sequence: i64,
    last_native_generation: i64,
}

#[derive(Default)]
struct LiveMonitorState {
    retain_count: usize,
    /// Dropping the set closes the scope.
    scope: Option<JoinSet<()>>,
}

fn unknown_power(updated_at_ms: i64) -> DesktopHostPowerSnapshot {
    DesktopHostPowerSnapshot {
        source: HostPowerSource::Unknown,
        idle: BackgroundBooleanState::Unknown,
        idle_seconds: None,
        locked: BackgroundBooleanState::Unknown,
        suspended: false,
        on_battery: BackgroundBooleanState::Unknown,
        low_power_mode: BackgroundBooleanState::Unknown,
        thermal_state: HostPowerThermalState::Unknown,
        stale: true,
        updated_at: crate::iso::format(updated_at_ms as f64).unwrap_or_default(),
    }
}

fn hello_pid(health: &NativeMonitorClientHealth) -> Option<i64> {
    health.hello.as_ref()?.get("sidecarPid")?.as_i64()
}

fn build_health(
    native: &NativeMonitorClientHealth,
    desktop: DesktopHostChannelHealth,
    native_snapshot: Option<&ResourceMonitorSnapshotEvent>,
) -> ResourceMonitorHealth {
    ResourceMonitorHealth {
        native: ResourceMonitorSourceHealth {
            status: native.status.clone(),
            last_sample_at: native.last_sample_at.clone(),
            last_error: native.last_error.clone(),
        },
        desktop: ResourceMonitorSourceHealth {
            status: desktop.status,
            last_sample_at: desktop.last_sample_at.flatten(),
            last_error: desktop.last_error.flatten(),
        },
        sidecar_version: native
            .hello
            .as_ref()
            .and_then(|hello| hello.get("sidecarVersion"))
            .and_then(Value::as_str)
            .map(str::to_string),
        sidecar_pid: hello_pid(native),
        restart_count: native.restart_count,
        collection_duration_micros: native_snapshot
            .map_or(0, |snapshot| snapshot.collection_duration_micros),
        scanned_process_count: native_snapshot.map_or(0, |snapshot| snapshot.scanned_process_count),
        retained_process_count: native_snapshot
            .map_or(0, |snapshot| snapshot.retained_process_count),
        inaccessible_process_count: native_snapshot
            .map_or(0, |snapshot| snapshot.inaccessible_process_count),
    }
}

/// Reads one wire shape as another with the same JSON.
fn recode<T: DeserializeOwned>(value: &impl Serialize) -> Option<T> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|error| tracing::warn!(%error, "Unreadable resource monitor sample"))
        .ok()
}

fn external_process_of(desktop: &DesktopHostSnapshot) -> ExternalProcess {
    let pid = desktop.electron_pid;
    ExternalProcess {
        pid: i64::try_from(pid.get()).unwrap_or(i64::MAX),
        start_time_ms: desktop
            .electron_processes
            .iter()
            .find(|process| process.pid == pid)
            .map(|process| i64::try_from(process.creation_time_ms).unwrap_or(i64::MAX)),
    }
}

fn server_pid() -> i64 {
    i64::from(std::process::id())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Inner {
    native_client: Arc<dyn NativeMonitorClient>,
    desktop_receiver: Arc<dyn DesktopReceiver>,
    attribution: Arc<dyn AttributionSnapshots>,
    /// The clock, in Unix milliseconds.
    now_ms: Clock,
    /// The process whose tree is the server: Node's `process.pid`.
    server_pid: i64,
    mutex: Semaphore,
    changes: broadcast::Sender<ResourceMonitorSnapshot>,
    state: Mutex<MonitorState>,
    live_state: Mutex<LiveMonitorState>,
    live_mutex: Semaphore,
}

/// `ResourceMonitor`.
pub struct ResourceMonitor {
    inner: Arc<Inner>,
    _tasks: JoinSet<()>,
}

/// One retained live subscriber; dropping it releases it.
pub struct LiveRetention {
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for LiveRetention {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// `subscribe`'s result.
pub struct ResourceMonitorSubscription {
    pub latest: ResourceMonitorSnapshot,
    pub changes: broadcast::Receiver<ResourceMonitorSnapshot>,
    pub retention: LiveRetention,
}

/// The contract's `ResourceMonitorRetryResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMonitorRetryResult {
    pub accepted: bool,
    pub snapshot: ResourceMonitorSnapshot,
}

/// What a `rebuild` is fed.
#[derive(Default)]
struct RebuildInput {
    native_snapshot: Option<NativeMonitorSnapshot>,
    desktop_snapshot: Option<DesktopHostSnapshot>,
    update_previous: bool,
    publish_when_live: bool,
}

/// `make`.
pub async fn make(
    native_client: Arc<dyn NativeMonitorClient>,
    desktop_receiver: Arc<dyn DesktopReceiver>,
    attribution: Arc<dyn AttributionSnapshots>,
    now_ms: Clock,
) -> ResourceMonitor {
    make_for_server(
        native_client,
        desktop_receiver,
        attribution,
        now_ms,
        server_pid(),
    )
    .await
}

/// `make` for a server that is another process.
pub async fn make_for_server(
    native_client: Arc<dyn NativeMonitorClient>,
    desktop_receiver: Arc<dyn DesktopReceiver>,
    attribution: Arc<dyn AttributionSnapshots>,
    now_ms: Clock,
    server_pid: i64,
) -> ResourceMonitor {
    let initial_read_at = now_ms();
    let (initial_native_health, mut native_health_changes) = native_client.subscribe_health();
    let (initial_desktop_health, mut desktop_health_changes) = desktop_receiver.subscribe_health();
    let (initial_desktop, mut desktop_changes) = desktop_receiver.subscribe();
    if let Some(desktop) = &initial_desktop {
        // A failure shows in the client's health.
        let _ = native_client
            .set_external_processes(vec![external_process_of(desktop)])
            .await;
        let _ = native_client
            .set_host_power_state(desktop.power.clone())
            .await;
    }
    let initial_attribution = attribution.snapshot().await;
    let initial_merge = merge_processes(MergeProcessesInput {
        server_pid,
        sidecar_pid: hello_pid(&initial_native_health),
        fallback_sampled_at_ms: initial_read_at,
        native_snapshot: None,
        desktop_snapshot: initial_desktop.as_ref().and_then(recode),
        electron_root_pids: None,
        electron_root_start_times: None,
        previous: HashMap::new(),
        counters: empty_monitor_counters(),
        update_previous: false,
        accumulate_counters: None,
    });
    let initial_snapshot = ResourceMonitorSnapshot {
        read_at_ms: initial_read_at,
        sample_interval_ms: initial_native_health.sample_interval_ms,
        processes: initial_merge.processes,
        groups: initial_merge.groups,
        power: initial_desktop
            .as_ref()
            .map_or_else(|| unknown_power(initial_read_at), |d| d.power.clone()),
        speed_limit_percent: initial_desktop
            .as_ref()
            .and_then(|desktop| desktop.speed_limit_percent),
        attribution: initial_attribution,
        health: build_health(&initial_native_health, initial_desktop_health, None),
    };
    let inner = Arc::new(Inner {
        native_client,
        desktop_receiver,
        attribution,
        now_ms,
        server_pid,
        mutex: Semaphore::new(1),
        changes: broadcast::Sender::new(8),
        state: Mutex::new(MonitorState {
            native_snapshot: None,
            desktop_snapshot: initial_desktop,
            previous: HashMap::new(),
            counters: empty_monitor_counters(),
            latest: initial_snapshot,
            last_native_sequence: 0,
            last_native_generation: initial_native_health.restart_count,
        }),
        live_state: Mutex::default(),
        live_mutex: Semaphore::new(1),
    });

    let mut tasks = JoinSet::new();
    let ingest = Arc::clone(&inner);
    tasks.spawn(async move {
        while let Some(snapshot) = desktop_changes.next().await {
            ingest.ingest_desktop(snapshot).await;
        }
    });
    let health = Arc::clone(&inner);
    tasks.spawn(async move {
        while native_health_changes.next().await.is_some() {
            health.refresh_health().await;
        }
    });
    let health = Arc::clone(&inner);
    tasks.spawn(async move {
        while desktop_health_changes.next().await.is_some() {
            health.refresh_health().await;
        }
    });
    ResourceMonitor {
        inner,
        _tasks: tasks,
    }
}

impl Inner {
    fn latest(&self) -> ResourceMonitorSnapshot {
        lock(&self.state).latest.clone()
    }

    async fn refresh_health(&self) {
        let _permit = self.mutex.acquire().await.ok();
        let native_health = self.native_client.health().await;
        let desktop_health = self.desktop_receiver.health();
        let mut state = lock(&self.state);
        state.latest.health = build_health(
            &native_health,
            desktop_health,
            state.native_snapshot.as_ref(),
        );
        if lock(&self.live_state).retain_count > 0 {
            // Nobody may be listening.
            let _ = self.changes.send(state.latest.clone());
        }
    }

    async fn rebuild(&self, input: RebuildInput) -> ResourceMonitorSnapshot {
        let _permit = self.mutex.acquire().await.ok();
        let native_health = self.native_client.health().await;
        let incoming = input.native_snapshot.and_then(|incoming| {
            Some((
                incoming.generation,
                recode::<ResourceMonitorSnapshotEvent>(&incoming.snapshot)?,
            ))
        });
        {
            let state = lock(&self.state);
            if let Some((generation, snapshot)) = &incoming
                && (*generation < native_health.restart_count
                    || *generation < state.last_native_generation
                    || (*generation == state.last_native_generation
                        && snapshot.sequence <= state.last_native_sequence))
            {
                return state.latest.clone();
            }
        }
        let desktop_health = self.desktop_receiver.health();
        let attribution_snapshot = self.attribution.snapshot().await;
        // The permit keeps other writers out, so the state is as it was checked above.
        let mut state = lock(&self.state);
        let native_order = incoming
            .as_ref()
            .map(|(generation, snapshot)| (*generation, snapshot.sequence));
        let native_snapshot = incoming
            .map(|(_, snapshot)| snapshot)
            .or_else(|| state.native_snapshot.clone());
        let desktop_snapshot = input
            .desktop_snapshot
            .or_else(|| state.desktop_snapshot.clone());
        let recorded_electron_roots: Vec<(i64, Option<i64>)> = native_snapshot
            .iter()
            .flat_map(|snapshot| snapshot.external_processes.iter().flatten())
            .filter_map(|process| {
                Some((
                    process.get("pid")?.as_i64()?,
                    process.get("startTimeMs").and_then(Value::as_i64),
                ))
            })
            .collect();
        let mut electron_root_pids: HashSet<i64> = recorded_electron_roots
            .iter()
            .map(|(pid, _)| *pid)
            .collect();
        if let Some(desktop) = &desktop_snapshot {
            electron_root_pids.insert(external_process_of(desktop).pid);
        }
        let electron_root_start_times = recorded_electron_roots
            .iter()
            .filter_map(|(pid, start)| Some((*pid, (*start)?)))
            .collect();
        let merged = merge_processes(MergeProcessesInput {
            server_pid: self.server_pid,
            sidecar_pid: hello_pid(&native_health),
            fallback_sampled_at_ms: state.latest.read_at_ms,
            native_snapshot: native_snapshot.clone(),
            desktop_snapshot: desktop_snapshot
                .as_ref()
                .and_then(recode::<model::DesktopHostSnapshot>),
            electron_root_pids: Some(electron_root_pids),
            electron_root_start_times: Some(electron_root_start_times),
            previous: std::mem::take(&mut state.previous),
            counters: state.counters.clone(),
            update_previous: input.update_previous,
            accumulate_counters: None,
        });
        let snapshot = ResourceMonitorSnapshot {
            read_at_ms: merged.sampled_at_ms,
            sample_interval_ms: native_health.sample_interval_ms,
            processes: merged.processes,
            groups: merged.groups,
            power: desktop_snapshot.as_ref().map_or_else(
                || unknown_power(merged.sampled_at_ms),
                |desktop| desktop.power.clone(),
            ),
            speed_limit_percent: desktop_snapshot
                .as_ref()
                .and_then(|desktop| desktop.speed_limit_percent),
            attribution: attribution_snapshot,
            health: build_health(&native_health, desktop_health, native_snapshot.as_ref()),
        };
        state.native_snapshot = native_snapshot;
        state.desktop_snapshot = desktop_snapshot;
        state.previous = merged.previous;
        state.counters = merged.counters;
        state.latest = snapshot.clone();
        if let Some((generation, sequence)) = native_order {
            state.last_native_generation = generation;
            state.last_native_sequence = sequence;
        }
        if !input.publish_when_live || lock(&self.live_state).retain_count > 0 {
            let _ = self.changes.send(snapshot.clone());
        }
        snapshot
    }

    async fn ingest_native(&self, snapshot: NativeMonitorSnapshot) -> ResourceMonitorSnapshot {
        self.rebuild(RebuildInput {
            native_snapshot: Some(snapshot),
            update_previous: true,
            ..RebuildInput::default()
        })
        .await
    }

    async fn ingest_desktop(&self, snapshot: DesktopHostSnapshot) -> ResourceMonitorSnapshot {
        let _ = self
            .native_client
            .set_external_processes(vec![external_process_of(&snapshot)])
            .await;
        let _ = self
            .native_client
            .set_host_power_state(snapshot.power.clone())
            .await;
        self.rebuild(RebuildInput {
            desktop_snapshot: Some(snapshot),
            publish_when_live: true,
            ..RebuildInput::default()
        })
        .await
    }

    async fn acquire_live(self: Arc<Self>) -> LiveRetention {
        let _permit = self.live_mutex.acquire().await.ok();
        let first = {
            let mut live = lock(&self.live_state);
            let first = live.retain_count == 0;
            if !first {
                live.retain_count += 1;
            }
            first
        };
        if first {
            let mut scope = JoinSet::new();
            let _ = self.desktop_receiver.set_diagnostics_demand(true).await;
            let inner = Arc::clone(&self);
            let mut snapshots = self.native_client.snapshots();
            scope.spawn(async move {
                while let Some(next) = snapshots.next().await {
                    match next {
                        Ok(snapshot) => {
                            inner.ingest_native(snapshot).await;
                        }
                        Err(error) => {
                            tracing::warn!(
                                cause = %error.message(),
                                "Native resource monitoring stream stopped"
                            );
                            return;
                        }
                    }
                }
            });
            let inner = Arc::clone(&self);
            scope.spawn(async move {
                if let Ok(snapshot) = inner.native_client.sample_now().await {
                    inner.ingest_native(snapshot).await;
                }
            });
            let mut live = lock(&self.live_state);
            live.retain_count = 1;
            live.scope = Some(scope);
        }
        let inner = Arc::clone(&self);
        LiveRetention {
            release: Some(Box::new(move || {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(async move { inner.release_live().await });
                }
            })),
        }
    }

    async fn release_live(&self) {
        let _permit = self.live_mutex.acquire().await.ok();
        let scope = {
            let mut live = lock(&self.live_state);
            if live.retain_count > 1 {
                live.retain_count -= 1;
                return;
            }
            live.retain_count = 0;
            live.scope.take()
        };
        if let Some(mut scope) = scope {
            scope.shutdown().await;
        }
        let _ = self.desktop_receiver.set_diagnostics_demand(false).await;
    }
}

impl ResourceMonitor {
    pub fn latest(&self) -> ResourceMonitorSnapshot {
        self.inner.latest()
    }

    pub async fn subscribe(&self) -> ResourceMonitorSubscription {
        let inner = Arc::clone(&self.inner);
        let mut retention = None;
        let snapshot = async {
            // Spawned so that a caller giving up cannot leave the retain count half raised.
            retention = tokio::spawn(Arc::clone(&inner).acquire_live()).await.ok();
            Ok::<_, std::convert::Infallible>(inner.latest())
        };
        let subscription =
            subscribe_before_snapshot(&self.inner.changes, snapshot, &self.inner.mutex).await;
        let Ok(SnapshotSubscription { latest, changes }) = subscription;
        ResourceMonitorSubscription {
            latest,
            changes,
            retention: retention.unwrap_or(LiveRetention { release: None }),
        }
    }

    /// The live `changes` stream: it retains the monitor for as long as it is read.
    pub async fn changes(&self) -> BoxStream<'static, ResourceMonitorSnapshot> {
        let ResourceMonitorSubscription {
            changes, retention, ..
        } = self.subscribe().await;
        sliding_stream(changes)
            .map(move |snapshot| {
                let _held = &retention;
                snapshot
            })
            .boxed()
    }

    pub async fn read_history(
        &self,
        window_ms: i64,
        bucket_ms: i64,
    ) -> ResourceMonitorHistoryWithLegacyBuckets {
        let inner = &self.inner;
        let read_at_ms = (inner.now_ms)();
        let (window_ms, bucket_ms) = normalize_resource_monitor_history_input(window_ms, bucket_ms);
        let history = inner.native_client.read_history(window_ms).await;
        if let Err(error) = &history {
            tracing::warn!(
                cause = %error.message(),
                "Failed to read native resource monitoring history"
            );
        }
        let native_health = inner.native_client.health().await;
        let desktop_health = inner.desktop_receiver.health();
        let input = {
            let state = lock(&inner.state);
            BuildResourceMonitorHistoryInput {
                read_at_ms,
                window_ms,
                bucket_ms,
                sample_interval_ms: native_health.sample_interval_ms,
                server_pid: inner.server_pid,
                sidecar_pid: hello_pid(&native_health),
                desktop_snapshot: state.desktop_snapshot.clone(),
                snapshots: history.unwrap_or_default(),
                health: build_health(
                    &native_health,
                    desktop_health,
                    state.native_snapshot.as_ref(),
                ),
            }
        };
        build_resource_monitor_history(input)
    }

    // The contract error carries the client error that caused it.
    #[allow(clippy::result_large_err)]
    pub async fn refresh(&self) -> Result<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed> {
        match self.inner.native_client.sample_now().await {
            Ok(snapshot) => Ok(self.inner.ingest_native(snapshot).await),
            Err(cause) => Err(ResourceMonitorRefreshFailed {
                operation: "refresh".to_string(),
                cause,
            }),
        }
    }

    pub async fn retry(&self) -> ResourceMonitorRetryResult {
        let accepted = self.inner.native_client.retry().await;
        ResourceMonitorRetryResult {
            accepted,
            snapshot: self.inner.latest(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use tokio::sync::Notify;

    use super::*;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
        DesktopElectronProcessMetric, DesktopElectronProcessType,
    };

    fn pid(offset: i64) -> i64 {
        server_pid() + offset
    }

    fn process_sample(
        pid: i64,
        ppid: i64,
        start_time_ms: i64,
        name: &str,
        command: &str,
        cpu_time_ms: i64,
        io_write_bytes: i64,
    ) -> Value {
        json!({
            "pid": pid, "ppid": ppid, "startTimeMs": start_time_ms, "runTimeMs": 1000,
            "name": name, "command": command, "status": "Running", "cpuPercent": 0,
            "cpuTimeMs": cpu_time_ms, "residentBytes": 1024, "virtualBytes": 2048,
            "ioReadBytes": 0, "ioWriteBytes": io_write_bytes, "ioSemantics": "storage",
        })
    }

    fn native_snapshot(
        sequence: i64,
        sampled_at: i64,
        child_cpu: i64,
        child_write: i64,
        external: Option<Value>,
    ) -> Value {
        let server = format!("process-{}", pid(0));
        let mut snapshot = json!({
            "version": 3, "type": "snapshot", "sequence": sequence,
            "sampledAtUnixMs": sampled_at, "collectionDurationMicros": 300,
            "scannedProcessCount": 80, "retainedProcessCount": 4,
            "inaccessibleProcessCount": 1,
            "processes": [
                process_sample(pid(0), 1, 100, &server, &server, sequence * 10, 0),
                process_sample(pid(1), pid(0), 200, "codex", "codex app-server", child_cpu, child_write),
                process_sample(pid(3), 1, 300, "electron", "electron", sequence * 20, 0),
                process_sample(pid(4), pid(0), 400, "t3-resource-monitor", "t3-resource-monitor", sequence * 5, 0),
            ],
        });
        if let Some(external) = external {
            snapshot["externalProcesses"] = external;
        }
        snapshot
    }

    fn desktop_snapshot(sampled_at: i64) -> DesktopHostSnapshot {
        let electron = NonZeroU64::new(u64::try_from(pid(3)).unwrap()).unwrap();
        DesktopHostSnapshot {
            version: 1,
            sequence: 1,
            sampled_at_unix_ms: sampled_at,
            electron_pid: electron,
            power: DesktopHostPowerSnapshot {
                source: HostPowerSource::ElectronMain,
                idle: BackgroundBooleanState::False,
                idle_seconds: Some(2.0),
                locked: BackgroundBooleanState::False,
                suspended: false,
                on_battery: BackgroundBooleanState::True,
                low_power_mode: BackgroundBooleanState::Unknown,
                thermal_state: HostPowerThermalState::Fair,
                stale: false,
                updated_at: crate::iso::format(sampled_at as f64).unwrap(),
            },
            speed_limit_percent: Some(90.0),
            electron_processes: vec![DesktopElectronProcessMetric {
                pid: electron,
                creation_time_ms: 300,
                kind: DesktopElectronProcessType::Browser,
                name: Some("electron".to_string()),
                service_name: None,
                cpu_percent: 2.0,
                cumulative_cpu_seconds: Some(0.02),
                idle_wakeups_per_second: 3.0,
                working_set_bytes: 4096,
                peak_working_set_bytes: 8192,
            }],
            memory_pressure: None,
        }
    }

    struct FakeNative {
        sample: Option<NativeMonitorSnapshot>,
        history: Vec<ResourceMonitorSnapshotEvent>,
        restart_count: i64,
        snapshots: broadcast::Sender<NativeMonitorSnapshot>,
    }

    impl FakeNative {
        fn new(sample: Option<NativeMonitorSnapshot>, restart_count: i64) -> Arc<Self> {
            Arc::new(Self {
                sample,
                history: Vec::new(),
                restart_count,
                snapshots: broadcast::Sender::new(16),
            })
        }

        fn status(&self) -> NativeMonitorClientHealth {
            NativeMonitorClientHealth {
                status: "healthy".to_string(),
                hello: None,
                last_sample_at: None,
                last_error: None,
                restart_count: self.restart_count,
                sample_interval_ms: 1000,
            }
        }
    }

    impl NativeMonitorClient for FakeNative {
        fn subscribe_health(
            &self,
        ) -> (
            NativeMonitorClientHealth,
            BoxStream<'static, NativeMonitorClientHealth>,
        ) {
            (self.status(), stream::empty().boxed())
        }

        fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth> {
            async { self.status() }.boxed()
        }

        fn set_external_processes(
            &self,
            _processes: Vec<ExternalProcess>,
        ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>> {
            async { Ok(()) }.boxed()
        }

        fn set_host_power_state(
            &self,
            _power: DesktopHostPowerSnapshot,
        ) -> BoxFuture<'_, Result<(), NativeMonitorClientError>> {
            async { Ok(()) }.boxed()
        }

        fn snapshots(
            &self,
        ) -> BoxStream<'static, Result<NativeMonitorSnapshot, NativeMonitorClientError>> {
            sliding_stream(self.snapshots.subscribe()).map(Ok).boxed()
        }

        fn sample_now(
            &self,
        ) -> BoxFuture<'_, Result<NativeMonitorSnapshot, NativeMonitorClientError>> {
            match &self.sample {
                Some(sample) => {
                    let sample = sample.clone();
                    async { Ok(sample) }.boxed()
                }
                None => futures::future::pending().boxed(),
            }
        }

        fn read_history(
            &self,
            _window_ms: i64,
        ) -> BoxFuture<'_, Result<Vec<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>>
        {
            let history = self.history.clone();
            async { Ok(history) }.boxed()
        }

        fn retry(&self) -> BoxFuture<'_, bool> {
            async { true }.boxed()
        }
    }

    struct FakeDesktop {
        latest: Option<DesktopHostSnapshot>,
        changes: broadcast::Sender<DesktopHostSnapshot>,
    }

    impl FakeDesktop {
        fn new(latest: Option<DesktopHostSnapshot>) -> Arc<Self> {
            Arc::new(Self {
                latest,
                changes: broadcast::Sender::new(16),
            })
        }

        fn status() -> DesktopHostChannelHealth {
            DesktopHostChannelHealth {
                status: "unavailable".to_string(),
                last_sample_at: None,
                last_error: None,
            }
        }
    }

    impl DesktopReceiver for FakeDesktop {
        fn subscribe_health(
            &self,
        ) -> (
            DesktopHostChannelHealth,
            BoxStream<'static, DesktopHostChannelHealth>,
        ) {
            (Self::status(), stream::empty().boxed())
        }

        fn subscribe(
            &self,
        ) -> (
            Option<DesktopHostSnapshot>,
            BoxStream<'static, DesktopHostSnapshot>,
        ) {
            (
                self.latest.clone(),
                sliding_stream(self.changes.subscribe()),
            )
        }

        fn health(&self) -> DesktopHostChannelHealth {
            Self::status()
        }

        fn set_diagnostics_demand(
            &self,
            _enabled: bool,
        ) -> BoxFuture<'_, Result<(), DesktopHostControlError>> {
            async { Ok(()) }.boxed()
        }
    }

    async fn monitor(
        native: Arc<FakeNative>,
        desktop: Arc<FakeDesktop>,
        attribution: Arc<dyn AttributionSnapshots>,
    ) -> ResourceMonitor {
        make(native, desktop, attribution, Arc::new(now)).await
    }

    fn attribution() -> Arc<dyn AttributionSnapshots> {
        Arc::new(crate::resource_attribution::make())
    }

    fn generation(snapshot: Value, generation: i64) -> NativeMonitorSnapshot {
        NativeMonitorSnapshot {
            generation,
            snapshot,
        }
    }

    fn now() -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }

    // TS: "replays churning history and retains baselines for returning processes"
    #[tokio::test]
    async fn replays_churning_history_and_retains_baselines_for_returning_processes() {
        let read_at = now();
        let sample_count = 100_i64;
        let samples = (0..sample_count)
            .map(|index| {
                let mut sample: ResourceMonitorSnapshotEvent = recode(&native_snapshot(
                    index + 1,
                    read_at - (sample_count - index) * 1000,
                    index * 10,
                    index * 100,
                    None,
                ))
                .unwrap();
                sample
                    .processes
                    .retain(|entry| entry.pid == pid(0) || entry.pid == pid(1));
                for entry in &mut sample.processes {
                    if entry.pid == pid(1) {
                        entry.start_time_ms = index;
                    } else {
                        entry.io_write_bytes = index * 100;
                    }
                }
                if index == 0 || index == 2 {
                    let (cpu, written) = if index == 0 { (100, 1000) } else { (350, 5000) };
                    let name = format!("process-{}", pid(2));
                    sample.processes.push(
                        recode(&process_sample(
                            pid(2),
                            pid(0),
                            500,
                            &name,
                            &name,
                            cpu,
                            written,
                        ))
                        .unwrap(),
                    );
                }
                sample
            })
            .collect();
        let mut native = FakeNative::new(None, 0);
        Arc::get_mut(&mut native).unwrap().history = samples;
        let service = make(
            native,
            FakeDesktop::new(None),
            attribution(),
            Arc::new(move || read_at),
        )
        .await;

        let history = service.read_history(sample_count * 1000, 10_000).await;

        let top = &history.top_processes;
        assert_eq!(top.len(), 102);
        let server = top.iter().find(|e| e.identity.pid == pid(0)).unwrap();
        assert_eq!(server.sample_count, sample_count);
        assert_eq!(server.cpu_time_ms, (sample_count - 1) * 10);
        assert_eq!(server.io_write_bytes, (sample_count - 1) * 100);
        let children: Vec<_> = top.iter().filter(|e| e.identity.pid == pid(1)).collect();
        assert_eq!(children.len(), 100);
        for child in children {
            assert_eq!(
                (child.sample_count, child.cpu_time_ms, child.io_write_bytes),
                (1, 0, 0)
            );
        }
        let short_lived = top.iter().find(|e| e.identity.pid == pid(2)).unwrap();
        assert_eq!(short_lived.sample_count, 2);
        assert_eq!(short_lived.cpu_time_ms, 250);
        assert_eq!(short_lived.io_write_bytes, 4000);
        let buckets = &history.buckets;
        assert_eq!(buckets.iter().map(|b| b.max_process_count).max(), Some(3));
        assert_eq!(
            buckets.iter().map(|b| b.io_write_bytes).sum::<i64>(),
            (sample_count - 1) * 100 + 4000
        );
    }

    // TS: "attributes an initial Electron root from the identity recorded by the native snapshot"
    #[tokio::test]
    async fn attributes_an_initial_electron_root_from_the_recorded_identity() {
        let sampled_at = now();
        let sample = native_snapshot(
            1,
            sampled_at,
            100,
            1000,
            Some(json!([{ "pid": pid(3), "startTimeMs": 300 }])),
        );
        let mut desktop = desktop_snapshot(sampled_at);
        desktop.electron_processes = Vec::new();
        let service = monitor(
            FakeNative::new(Some(generation(sample, 0)), 0),
            FakeDesktop::new(Some(desktop)),
            attribution(),
        )
        .await;

        let snapshot = service.refresh().await.unwrap();

        let electron = snapshot
            .processes
            .iter()
            .find(|process| process.identity.pid == pid(3))
            .unwrap();
        assert_eq!(electron.category, "electron-main");
        assert_eq!(snapshot.groups.electron.process_starts, 1);
        assert_eq!(snapshot.groups.backend.process_starts, 3);
    }

    // TS: "rejects buffered snapshots from an earlier sidecar generation"
    #[tokio::test]
    async fn rejects_buffered_snapshots_from_an_earlier_sidecar_generation() {
        let started_at = now();
        let stale = native_snapshot(100, started_at + 1000, 100, 1000, None);
        let current = native_snapshot(1, started_at + 2000, 200, 2000, None);
        let native = FakeNative::new(None, 1);
        let service = monitor(native.clone(), FakeDesktop::new(None), attribution()).await;
        let mut subscription = service.subscribe().await;

        native.snapshots.send(generation(stale, 0)).unwrap();
        tokio::task::yield_now().await;
        assert_eq!(service.latest().health.scanned_process_count, 0);

        native.snapshots.send(generation(current, 1)).unwrap();
        let received = subscription.changes.recv().await.unwrap();

        assert_eq!(received.read_at_ms, started_at + 2000);
    }

    struct BlockingAttribution {
        reads: AtomicUsize,
        started: Notify,
        finish: Semaphore,
    }

    impl AttributionSnapshots for BlockingAttribution {
        fn snapshot(&self) -> BoxFuture<'_, ResourceAttributionSnapshot> {
            async move {
                if self.reads.fetch_add(1, Ordering::SeqCst) > 0 {
                    self.started.notify_one();
                    self.finish.acquire().await.unwrap().forget();
                }
                ResourceAttributionSnapshot {
                    read_at: String::new(),
                    entries: Vec::new(),
                }
            }
            .boxed()
        }
    }

    // TS: "atomically subscribes while a desktop update is being rebuilt"
    #[tokio::test]
    async fn atomically_subscribes_while_a_desktop_update_is_being_rebuilt() {
        let next = desktop_snapshot(now() + 1000);
        let desktop = FakeDesktop::new(None);
        let reads = Arc::new(BlockingAttribution {
            reads: AtomicUsize::new(0),
            started: Notify::new(),
            finish: Semaphore::new(0),
        });
        let service = monitor(FakeNative::new(None, 0), desktop.clone(), reads.clone()).await;
        desktop.changes.send(next.clone()).unwrap();
        reads.started.notified().await;

        let mut subscribing = Box::pin(service.subscribe());
        assert!(futures::poll!(subscribing.as_mut()).is_pending());
        reads.finish.add_permits(1);
        let subscription = subscribing.await;

        assert_eq!(subscription.latest.read_at_ms, next.sampled_at_unix_ms);
        assert_eq!(subscription.latest.power, next.power);
    }
}

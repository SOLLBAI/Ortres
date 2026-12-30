//! The one resource sampler behind ortresd, and the `internal.resources.*` methods through
//! which the Node server starts it, feeds it and reads it
//! (apps/server/src/ortresd/OrtresdResourceMonitor.ts).
//!
//! The monitor lives as long as Node holds `internal.resources.run` open, and there is at most
//! one, so the tree whose processes may be signalled is the one Node named: its own. Without Node
//! it is the tree of ortresd, which [`Resources::run_alone`] samples.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_protocol::{Failure, Router};
use ortres_shared::host_process;
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, watch};

use super::{
    DesktopReceiver, NativeMonitorClient, ResourceMonitor, ResourceMonitorHealth,
    ResourceMonitorSnapshot, ResourceMonitorSourceHealth, make_for_server, sliding_stream,
};
use crate::device::local_device_host::scope::SystemClock;
use crate::diagnostics::process_diagnostics::{self, ProcessDiagnostics};
use crate::diagnostics::process_resource_monitor::{self, ProcessResourceMonitor};
use crate::resource_attribution::{ResourceAttribution, ResourceAttributionRecord};
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::DesktopHostSnapshot;
use crate::resource_monitor::desktop_host_channel::{
    DesktopHostChannelHealth, DesktopHostControlError,
};
use crate::resource_monitor::native_monitor_client::NativeMonitorClientError;
use crate::resource_monitor::native_monitor_client::apply_collection_control as native;
use crate::resource_monitor::native_monitor_client::decode_monitor_event::ResourceMonitorProcessTableEntry;
use crate::resource_monitor::resource_monitor_binary::{self, ResourceMonitorBinary};
use crate::resource_monitor::resource_monitor_history::{
    ResourceMonitorHistoryBucket, ResourceMonitorHistoryWithLegacyBuckets,
    ResourceMonitorProcessSummary,
};
use crate::vcs_branch::ChunkStream;

const RUN: &str = "internal.resources.run";
const SUBSCRIBE: &str = "internal.resources.subscribe";
const LATEST: &str = "internal.resources.latest";
const REFRESH: &str = "internal.resources.refresh";
const HISTORY: &str = "internal.resources.history";
const RETRY: &str = "internal.resources.retry";
const PROCESS_TABLE: &str = "internal.resources.processTable";
const ATTRIBUTE: &str = "internal.resources.attribute";
const DESKTOP: &str = "internal.resources.desktop";

/// The sampler: the monitor's client plus what only Node's terminals and teardown call.
pub trait Sampler: NativeMonitorClient {
    fn process_table(
        &self,
    ) -> BoxFuture<'_, Result<Vec<ResourceMonitorProcessTableEntry>, NativeMonitorClientError>>;
    fn close(&self) -> BoxFuture<'_, ()>;
}

impl Sampler for native::NativeMonitorClient {
    fn process_table(
        &self,
    ) -> BoxFuture<'_, Result<Vec<ResourceMonitorProcessTableEntry>, NativeMonitorClientError>>
    {
        native::NativeMonitorClient::process_table(self).boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        native::NativeMonitorClient::close(self).boxed()
    }
}

/// Starts a sampler of the tree of `root_pid` with the binary Node resolved.
pub type StartSampler = Arc<dyn Fn(u32, &str) -> Arc<dyn Sampler> + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The desktop host as Node, which holds its descriptor, reports it.
pub struct FedDesktop {
    state: Mutex<(Option<DesktopHostSnapshot>, DesktopHostChannelHealth)>,
    changes: broadcast::Sender<DesktopHostSnapshot>,
    health_changes: broadcast::Sender<DesktopHostChannelHealth>,
    /// Whether somebody streams the monitor, which `run` tells Node: it alone can ask the desktop.
    demand: watch::Sender<bool>,
}

impl FedDesktop {
    pub(super) fn new(health: DesktopHostChannelHealth) -> Self {
        Self {
            state: Mutex::new((None, health)),
            changes: broadcast::Sender::new(8),
            health_changes: broadcast::Sender::new(4),
            demand: watch::Sender::new(false),
        }
    }

    fn update(&self, snapshot: Option<DesktopHostSnapshot>, health: DesktopHostChannelHealth) {
        let mut state = lock(&self.state);
        if state.1 != health {
            state.1 = health.clone();
            // Nobody may be listening.
            let _ = self.health_changes.send(health);
        }
        if let Some(snapshot) = snapshot {
            state.0 = Some(snapshot.clone());
            let _ = self.changes.send(snapshot);
        }
    }
}

impl DesktopReceiver for FedDesktop {
    fn subscribe_health(
        &self,
    ) -> (
        DesktopHostChannelHealth,
        BoxStream<'static, DesktopHostChannelHealth>,
    ) {
        let state = lock(&self.state);
        (
            state.1.clone(),
            sliding_stream(self.health_changes.subscribe()),
        )
    }

    fn subscribe(
        &self,
    ) -> (
        Option<DesktopHostSnapshot>,
        BoxStream<'static, DesktopHostSnapshot>,
    ) {
        let state = lock(&self.state);
        (state.0.clone(), sliding_stream(self.changes.subscribe()))
    }

    fn health(&self) -> DesktopHostChannelHealth {
        lock(&self.state).1.clone()
    }

    fn set_diagnostics_demand(
        &self,
        enabled: bool,
    ) -> BoxFuture<'_, Result<(), DesktopHostControlError>> {
        self.demand.send_replace(enabled);
        async { Ok(()) }.boxed()
    }
}

/// The services of one Node server.
pub struct Running {
    pub monitor: Arc<ResourceMonitor>,
    pub diagnostics: ProcessDiagnostics,
    pub history: ProcessResourceMonitor,
    sampler: Arc<dyn Sampler>,
    attribution: Arc<ResourceAttribution>,
    /// `None` without Node, where ortresd holds the descriptor itself.
    desktop: Option<Arc<FedDesktop>>,
    stopped: watch::Sender<bool>,
}

#[derive(Default)]
struct Slot {
    claimed: bool,
    running: Option<Arc<Running>>,
}

#[derive(Clone)]
pub struct Resources {
    /// The time the history windows end at.
    pub(super) now: fn() -> i64,
    slot: Arc<Mutex<Slot>>,
    /// Told of every monitor that starts.
    started: Arc<watch::Sender<()>>,
    start: StartSampler,
}

/// The one of this process.
pub static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::new(Arc::new(sidecar)));

fn sidecar(root_pid: u32, binary_path: &str) -> Arc<dyn Sampler> {
    // Only the path Node resolved: ortresd's environment does not choose the binary.
    let binary = resource_monitor_binary::make(
        Some(binary_path),
        host_process::platform(),
        host_process::architecture(),
        None,
        &HashMap::new(),
        ".",
    );
    sampler(root_pid, binary)
}

/// Without Node. `configured` is the path the desktop app names, and the others are looked for as
/// Node does, from the folder of ortresd.
pub fn own_binary(configured: Option<&str>) -> ResourceMonitorBinary {
    let named = "ORTRES_RESOURCE_MONITOR_PATH";
    let environment = std::env::var(named).map(|path| (named.to_owned(), path));
    let libc = match host_process::linux_libc() {
        host_process::LinuxLibc::Gnu => "gnu",
        host_process::LinuxLibc::Musl => "musl",
    };
    let executable = host_process::executable_path();
    let folder = Path::new(&executable).parent().unwrap_or(Path::new("."));
    resource_monitor_binary::make(
        configured,
        host_process::platform(),
        host_process::architecture(),
        Some(libc),
        &environment.into_iter().collect(),
        &folder.to_string_lossy(),
    )
}

/// Samples the tree of ortresd.
pub fn own_sampler(binary: ResourceMonitorBinary) -> Arc<dyn Sampler> {
    sampler(std::process::id(), binary)
}

fn sampler(root_pid: u32, binary: ResourceMonitorBinary) -> Arc<dyn Sampler> {
    let cwd = std::env::current_dir()
        .map(|cwd| cwd.to_string_lossy().into_owned())
        .unwrap_or_default();
    Arc::new(native::make_for_root(
        binary,
        Arc::new(native::NodeChildProcessSpawner),
        Arc::new(SystemClock),
        cwd,
        root_pid,
    ))
}

/// Ends the monitor when Node lets go of `run`, or whoever called [`Resources::run_alone`].
pub struct Claim {
    slot: Arc<Mutex<Slot>>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let running = {
            let mut slot = lock(&self.slot);
            slot.claimed = false;
            slot.running.take()
        };
        let Some(running) = running else {
            return;
        };
        running.stopped.send_replace(true);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { running.sampler.close().await });
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn unavailable(reason: &str) -> Failure {
    Failure::Die(json!(reason))
}

pub(super) fn desktop_health(value: &Value) -> DesktopHostChannelHealth {
    let text = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_string);
    DesktopHostChannelHealth {
        status: text("status").unwrap_or_else(|| "unavailable".to_string()),
        last_sample_at: Some(text("lastSampleAt")),
        last_error: Some(text("lastError")),
    }
}

/// The latest snapshot and every change until the monitor stops.
fn snapshots_of(running: Arc<Running>) -> ChunkStream {
    stream::once(async move {
        let mut stopped = running.stopped.subscribe();
        let subscription = running.monitor.subscribe().await;
        let retention = subscription.retention;
        let changes = sliding_stream(subscription.changes).map(move |snapshot| {
            let _held = &retention;
            snapshot
        });
        stream::iter([subscription.latest])
            .chain(changes)
            .map(|snapshot| Ok(vec![snapshot_json(&snapshot)]))
            .take_until(async move {
                // An error means the monitor is gone, which ends the stream too.
                let _ = stopped.wait_for(|stopped| *stopped).await;
            })
            .boxed()
    })
    .flatten()
    .boxed()
}

impl Resources {
    pub fn new(start: StartSampler) -> Self {
        Self {
            now: now_ms,
            slot: Arc::default(),
            started: Arc::new(watch::Sender::new(())),
            start,
        }
    }

    pub fn running(&self) -> Option<Arc<Running>> {
        lock(&self.slot).running.clone()
    }

    fn require(&self) -> Result<Arc<Running>, Failure> {
        self.running()
            .ok_or_else(|| unavailable("The resource monitor is not running"))
    }

    async fn start(&self, payload: &Value) -> Result<(Claim, watch::Receiver<bool>), Failure> {
        let root_pid = payload["rootPid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0 && *pid != std::process::id())
            .ok_or_else(|| unavailable("Expected the Node server's process id"))?;
        let binary_path = payload["binaryPath"]
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or_else(|| unavailable("Expected the resource monitor's path"))?;
        let claim = self.claim()?;
        let sampler = (self.start)(root_pid, binary_path);
        let desktop = Arc::new(FedDesktop::new(desktop_health(&payload["desktopHealth"])));
        let demand = desktop.demand.subscribe();
        let fed = Some(Arc::clone(&desktop));
        self.open(root_pid, sampler, desktop, fed).await;
        Ok((claim, demand))
    }

    /// Without Node: samples the tree of this process, for as long as the claim is held.
    pub async fn run_alone(
        &self,
        sampler: Arc<dyn Sampler>,
        desktop: Arc<dyn DesktopReceiver>,
    ) -> Result<Claim, Failure> {
        let claim = self.claim()?;
        self.open(std::process::id(), sampler, desktop, None).await;
        Ok(claim)
    }

    fn claim(&self) -> Result<Claim, Failure> {
        let mut slot = lock(&self.slot);
        if slot.claimed {
            return Err(unavailable("A resource monitor is already running"));
        }
        slot.claimed = true;
        Ok(Claim {
            slot: Arc::clone(&self.slot),
        })
    }

    async fn open(
        &self,
        root_pid: u32,
        sampler: Arc<dyn Sampler>,
        receiver: Arc<dyn DesktopReceiver>,
        desktop: Option<Arc<FedDesktop>>,
    ) {
        let attribution = Arc::new(crate::resource_attribution::make());
        let monitor = Arc::new(
            make_for_server(
                sampler.clone(),
                receiver,
                attribution.clone(),
                Arc::new(self.now),
                i64::from(root_pid),
            )
            .await,
        );
        lock(&self.slot).running = Some(Arc::new(Running {
            diagnostics: process_diagnostics::make_for_server(monitor.clone(), root_pid),
            history: process_resource_monitor::make(monitor.clone()),
            monitor,
            sampler,
            attribution,
            desktop,
            stopped: watch::Sender::new(false),
        }));
        self.started.send_replace(());
    }

    pub(super) fn run(&self, payload: Value) -> ChunkStream {
        enum State {
            Start(Resources, Value),
            Hold(Claim, watch::Receiver<bool>),
        }
        stream::unfold(State::Start(self.clone(), payload), |state| async move {
            match state {
                State::Start(resources, payload) => Some(match resources.start(&payload).await {
                    Ok((claim, demand)) => (
                        Ok(vec![json!({ "ready": true })]),
                        State::Hold(claim, demand),
                    ),
                    // A refused `run` holds nothing, so dropping it ends no monitor.
                    Err(failure) => (Err(failure), State::Start(resources, Value::Null)),
                }),
                State::Hold(claim, mut demand) => {
                    if demand.changed().await.is_err() {
                        // The monitor holds the sender, and the claim holds the monitor.
                        std::future::pending::<()>().await;
                    }
                    let demanded = *demand.borrow_and_update();
                    Some((
                        Ok(vec![json!({ "diagnosticsDemand": demanded })]),
                        State::Hold(claim, demand),
                    ))
                }
            }
        })
        .boxed()
    }

    pub(super) fn subscribe(&self) -> ChunkStream {
        match self.require() {
            Ok(running) => snapshots_of(running),
            Err(failure) => stream::iter([Err(failure)]).boxed(),
        }
    }

    /// `subscribeResourceMonitor`. It outlives a monitor that stops, as when Node's socket drops,
    /// and goes on with the next one. Without any to begin with, Node answers.
    pub(super) fn client_stream(&self) -> ChunkStream {
        let Some(running) = self.running() else {
            return stream::iter([Err(crate::methods::hand_back())]).boxed();
        };
        let state = (self.clone(), self.started.subscribe(), Some(running));
        stream::unfold(state, |(resources, mut started, running)| async move {
            let running = match running {
                Some(running) => running,
                None => loop {
                    started.borrow_and_update();
                    if let Some(running) = resources.running() {
                        break running;
                    }
                    started.changed().await.ok()?;
                },
            };
            Some((snapshots_of(running), (resources, started, None)))
        })
        .flatten()
        .boxed()
    }

    pub(super) async fn answer(&self, tag: &str, payload: Value) -> Result<Value, Failure> {
        let running = self.require()?;
        Ok(match tag {
            LATEST => snapshot_json(&running.monitor.latest()),
            REFRESH => match running.monitor.refresh().await {
                Ok(snapshot) => json!({ "snapshot": snapshot_json(&snapshot) }),
                Err(error) => json!({ "error": error.cause.message() }),
            },
            HISTORY => {
                let (Some(window_ms), Some(bucket_ms)) =
                    (payload["windowMs"].as_i64(), payload["bucketMs"].as_i64())
                else {
                    return Err(unavailable("Expected windowMs and bucketMs"));
                };
                let history = running.monitor.read_history(window_ms, bucket_ms).await;
                json!({
                    "history": history_json(&history),
                    "legacyBackendBuckets": buckets_json(&history.legacy_backend_buckets),
                })
            }
            RETRY => retry_json(&running).await,
            PROCESS_TABLE => match running.sampler.process_table().await {
                Ok(processes) => json!({ "processes": processes }),
                Err(error) => json!({ "error": error.message() }),
            },
            ATTRIBUTE => {
                for entry in payload["entries"].as_array().into_iter().flatten() {
                    let text = |name: &str| entry[name].as_str().map(str::to_string);
                    let (Some(component), Some(operation)) = (text("component"), text("operation"))
                    else {
                        continue;
                    };
                    running
                        .attribution
                        .record(ResourceAttributionRecord {
                            component,
                            operation,
                            logical_read_bytes: entry["logicalReadBytes"].as_f64(),
                            logical_write_bytes: entry["logicalWriteBytes"].as_f64(),
                            count: entry["count"].as_f64(),
                            duration_ms: entry["durationMs"].as_f64(),
                        })
                        .await;
                }
                Value::Null
            }
            DESKTOP => {
                let snapshot = match payload.get("snapshot") {
                    Some(snapshot) => Some(
                        serde_json::from_value(snapshot.clone())
                            .map_err(|error| unavailable(&error.to_string()))?,
                    ),
                    None => None,
                };
                if let Some(desktop) = &running.desktop {
                    desktop.update(snapshot, desktop_health(&payload["health"]));
                }
                Value::Null
            }
            _ => return Err(unavailable("Unknown resource monitor method")),
        })
    }

    /// Adds the `internal.resources.*` methods.
    pub fn routes(&self, router: Router) -> Router {
        let (run, subscribe) = (self.clone(), self.clone());
        let router = router
            .stream(RUN, move |payload, _| run.run(payload))
            .stream(SUBSCRIBE, move |_, _| subscribe.subscribe());
        [
            LATEST,
            REFRESH,
            HISTORY,
            RETRY,
            PROCESS_TABLE,
            ATTRIBUTE,
            DESKTOP,
        ]
        .into_iter()
        .fold(router, |router, tag| {
            let resources = self.clone();
            router.unary(tag, move |payload, _| {
                let resources = resources.clone();
                async move { resources.answer(tag, payload).await }.boxed()
            })
        })
    }
}

/// `server.retryResourceMonitor`'s result, for Node and for clients alike.
pub async fn retry_json(running: &Running) -> Value {
    let result = running.monitor.retry().await;
    json!({ "accepted": result.accepted, "snapshot": snapshot_json(&result.snapshot) })
}

/// A number as `JSON.stringify` writes it: no fraction on a whole one.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn option(value: Option<Value>) -> Value {
    match value {
        Some(value) => json!({ "_tag": "Some", "value": value }),
        None => json!({ "_tag": "None" }),
    }
}

fn iso(millis: i64) -> String {
    crate::iso::format(millis as f64).unwrap_or_default()
}

fn source_json(source: &ResourceMonitorSourceHealth) -> Value {
    json!({
        "status": source.status,
        "lastSampleAt": option(source.last_sample_at.clone().map(Value::from)),
        "lastError": option(source.last_error.clone().map(Value::from)),
    })
}

fn health_json(health: &ResourceMonitorHealth) -> Value {
    json!({
        "native": source_json(&health.native),
        "desktop": source_json(&health.desktop),
        "sidecarVersion": option(health.sidecar_version.clone().map(Value::from)),
        "sidecarPid": option(health.sidecar_pid.map(Value::from)),
        "restartCount": health.restart_count,
        "collectionDurationMicros": health.collection_duration_micros,
        "scannedProcessCount": health.scanned_process_count,
        "retainedProcessCount": health.retained_process_count,
        "inaccessibleProcessCount": health.inaccessible_process_count,
    })
}

/// The contract's `ResourceMonitorSnapshot` on the wire.
pub fn snapshot_json(snapshot: &ResourceMonitorSnapshot) -> Value {
    let processes: Vec<Value> = snapshot
        .processes
        .iter()
        .map(|process| {
            let mut value = json!(process);
            if let Some(fields) = value.as_object_mut() {
                // Optional keys are left out, not null.
                fields.retain(|_, field| !field.is_null());
            }
            value
        })
        .collect();
    let entries: Vec<Value> = snapshot
        .attribution
        .entries
        .iter()
        .map(|entry| {
            json!({
                "component": entry.component,
                "operation": entry.operation,
                "logicalReadBytes": number(entry.logical_read_bytes),
                "logicalWriteBytes": number(entry.logical_write_bytes),
                "count": number(entry.count),
                "durationMs": number(entry.duration_ms),
            })
        })
        .collect();
    let mut wire = Map::new();
    wire.insert("readAt".into(), json!(iso(snapshot.read_at_ms)));
    wire.insert(
        "sampleIntervalMs".into(),
        json!(snapshot.sample_interval_ms),
    );
    wire.insert("processes".into(), Value::Array(processes));
    wire.insert("groups".into(), json!(snapshot.groups));
    wire.insert("power".into(), json!(snapshot.power));
    wire.insert(
        "speedLimitPercent".into(),
        option(snapshot.speed_limit_percent.map(number)),
    );
    wire.insert(
        "attribution".into(),
        json!({ "readAt": snapshot.attribution.read_at, "entries": entries }),
    );
    wire.insert("health".into(), health_json(&snapshot.health));
    Value::Object(wire)
}

fn buckets_json(buckets: &[ResourceMonitorHistoryBucket]) -> Value {
    buckets
        .iter()
        .map(|bucket| {
            json!({
                "startedAt": iso(bucket.started_at_ms),
                "endedAt": iso(bucket.ended_at_ms),
                "avgCpuPercent": number(bucket.avg_cpu_percent),
                "maxCpuPercent": number(bucket.max_cpu_percent),
                "maxRssBytes": bucket.max_rss_bytes,
                "ioReadBytes": bucket.io_read_bytes,
                "ioWriteBytes": bucket.io_write_bytes,
                "maxProcessCount": bucket.max_process_count,
            })
        })
        .collect()
}

fn summary_json(process: &ResourceMonitorProcessSummary) -> Value {
    json!({
        "identity": process.identity,
        "ppid": process.ppid,
        "depth": process.depth,
        "name": process.name,
        "command": process.command,
        "category": process.category,
        "firstSeenAt": process.first_seen_at,
        "lastSeenAt": process.last_seen_at,
        "currentCpuPercent": number(process.current_cpu_percent),
        "avgCpuPercent": number(process.avg_cpu_percent),
        "maxCpuPercent": number(process.max_cpu_percent),
        "cpuTimeMs": process.cpu_time_ms,
        "currentRssBytes": process.current_rss_bytes,
        "peakRssBytes": process.peak_rss_bytes,
        "ioReadBytes": process.io_read_bytes,
        "ioWriteBytes": process.io_write_bytes,
        "ioSemantics": process.io_semantics,
        "sampleCount": process.sample_count,
    })
}

/// The contract's `ResourceMonitorHistory` on the wire.
pub fn history_json(history: &ResourceMonitorHistoryWithLegacyBuckets) -> Value {
    json!({
        "readAt": iso(history.read_at_ms),
        "windowMs": history.window_ms,
        "bucketMs": history.bucket_ms,
        "sampleIntervalMs": history.sample_interval_ms,
        "retainedSampleCount": history.retained_sample_count,
        "buckets": buckets_json(&history.buckets),
        "topProcesses": history.top_processes.iter().map(summary_json).collect::<Vec<_>>(),
        "health": health_json(&history.health),
    })
}

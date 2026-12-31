//! The one resource sampler of ortresd, which samples its own tree for as long as
//! [`Resources::run_alone`] is held.

use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, StreamExt as _};
use ortres_protocol::Failure;
use ortres_shared::host_process;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{
    DesktopReceiver, NativeMonitorClient, ResourceMonitor, ResourceMonitorHealth,
    ResourceMonitorSnapshot, ResourceMonitorSourceHealth, make_for_server, sliding_stream,
};
use crate::device::local_device_host::scope::SystemClock;
use crate::diagnostics::process_diagnostics::{self, ProcessDiagnostics};
use crate::diagnostics::process_resource_monitor::{self, ProcessResourceMonitor};
use crate::resource_monitor::native_monitor_client::apply_collection_control as native;
use crate::resource_monitor::resource_monitor_binary::{self, ResourceMonitorBinary};
use crate::resource_monitor::resource_monitor_history::{
    ResourceMonitorHistoryBucket, ResourceMonitorHistoryWithLegacyBuckets,
    ResourceMonitorProcessSummary,
};
use crate::vcs_branch::ChunkStream;

/// The sampler: the monitor's client, and how it is ended.
pub trait Sampler: NativeMonitorClient {
    fn close(&self) -> BoxFuture<'_, ()>;
}

impl Sampler for native::NativeMonitorClient {
    fn close(&self) -> BoxFuture<'_, ()> {
        native::NativeMonitorClient::close(self).boxed()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The services of the running monitor.
pub struct Running {
    pub monitor: Arc<ResourceMonitor>,
    pub diagnostics: ProcessDiagnostics,
    pub history: ProcessResourceMonitor,
    sampler: Arc<dyn Sampler>,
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
}

/// The one of this process.
pub static RESOURCES: LazyLock<Resources> = LazyLock::new(Resources::new);

/// `configured` is the path the desktop app names, and the others are looked for from the folder of
/// ortresd.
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

/// Ends the monitor when whoever called [`Resources::run_alone`] lets go.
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
    pub fn new() -> Self {
        Self {
            now: now_ms,
            slot: Arc::default(),
            started: Arc::new(watch::Sender::new(())),
        }
    }

    pub fn running(&self) -> Option<Arc<Running>> {
        lock(&self.slot).running.clone()
    }

    /// Samples the tree of this process, for as long as the claim is held.
    pub async fn run_alone(
        &self,
        sampler: Arc<dyn Sampler>,
        desktop: Arc<dyn DesktopReceiver>,
    ) -> Result<Claim, Failure> {
        let claim = self.claim()?;
        self.open(std::process::id(), sampler, desktop).await;
        Ok(claim)
    }

    pub(super) fn claim(&self) -> Result<Claim, Failure> {
        let mut slot = lock(&self.slot);
        if slot.claimed {
            return Err(unavailable("A resource monitor is already running"));
        }
        slot.claimed = true;
        Ok(Claim {
            slot: Arc::clone(&self.slot),
        })
    }

    pub(super) async fn open(
        &self,
        root_pid: u32,
        sampler: Arc<dyn Sampler>,
        receiver: Arc<dyn DesktopReceiver>,
    ) {
        let attribution = Arc::new(crate::resource_attribution::make());
        let monitor = Arc::new(
            make_for_server(
                sampler.clone(),
                receiver,
                attribution,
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
            stopped: watch::Sender::new(false),
        }));
        self.started.send_replace(());
    }

    /// `subscribeResourceMonitor`. It outlives a monitor that stops and goes on with the next one.
    /// Without any to begin with, the request fails.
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
}

/// `server.retryResourceMonitor`'s result.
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

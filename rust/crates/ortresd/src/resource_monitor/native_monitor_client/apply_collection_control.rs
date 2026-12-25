#![allow(dead_code, clippy::result_large_err)]

//! `make` of `apps/server/src/resourceMonitor/NativeMonitorClient.ts` (lines 366–1127): the client
//! that starts the `t3-resource-monitor` sidecar, talks NDJSON to it and restarts it.

use std::collections::HashMap;
use std::convert::Infallible;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use ortres_provider::node_child_process::{ChildCommand, ChildScope, spawn_child};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, Semaphore, broadcast, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use super::decode_monitor_event::{
    RESOURCE_MONITOR_PROTOCOL_VERSION, ResourceMonitorEvent, ResourceMonitorProcessTableEntry,
    can_command_native_monitor_sidecar, can_request_native_monitor_retry, decode_monitor_event,
    encode_monitor_command, error_message, event_version, restart_delay,
    retain_recent_native_monitor_failures,
};
use super::{
    ClientState, CollectionControl, HANDSHAKE_TIMEOUT, HISTORY_REQUEST_TIMEOUT,
    IDLE_SAMPLE_INTERVAL_MS, MAX_FAILURES_PER_WINDOW, NativeMonitorClientError,
    NativeMonitorClientHealth, NativeMonitorCommandFailed, NativeMonitorDecodeFailed,
    NativeMonitorExited, NativeMonitorHandshakeTimedOut, NativeMonitorProtocolMismatch,
    NativeMonitorRequestTimedOut, NativeMonitorSnapshot, NativeMonitorSpawnFailed,
    NativeMonitorStreamClosed, NativeMonitorUnavailable, PROCESS_TABLE_REQUEST_TIMEOUT,
    PendingHistoryRequest, SAMPLE_REQUEST_TIMEOUT, commit_collection_control_update, initial_state,
    lock, resolve_native_sample_interval_ms, synchronize_collection_control_on_start, to_health,
};
use crate::device::local_device_host::scope::DeviceClock;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    BackgroundBooleanState, DesktopHostPowerSnapshot, HostPowerSource, HostPowerThermalState,
};
use crate::resource_monitor::model::ResourceMonitorSnapshotEvent;
use crate::resource_monitor::resource_monitor::{self, ExternalProcess};
use crate::resource_monitor::resource_monitor_binary::ResourceMonitorBinary;

const FORCE_KILL_AFTER: Duration = Duration::from_secs(2);

type Outcome<T> = Result<T, NativeMonitorClientError>;
type Reply<T> = oneshot::Sender<Outcome<T>>;
type Pending<V> = Mutex<HashMap<String, V>>;

/// The parts of the sidecar's process the client uses.
pub trait ChildProcess: Send + Sync {
    /// The exit code, or how the process ended without one.
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>>;
    /// Asks the process to end, forces it when it does not, and returns after its exit.
    fn close(&self) -> BoxFuture<'_, ()>;
}

pub struct SpawnedChildProcess {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    pub stderr: Box<dyn AsyncRead + Send + Unpin>,
    pub process: Box<dyn ChildProcess>,
}

pub trait ChildProcessSpawner: Send + Sync {
    fn spawn(&self, path: &str, cwd: &str) -> Result<SpawnedChildProcess, String>;
}

impl ChildProcess for ChildScope {
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>> {
        ChildScope::exit_code(self).boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        ChildScope::close(self).boxed()
    }
}

/// Starts real processes.
pub struct NodeChildProcessSpawner;

impl ChildProcessSpawner for NodeChildProcessSpawner {
    fn spawn(&self, path: &str, cwd: &str) -> Result<SpawnedChildProcess, String> {
        let child = spawn_child(&ChildCommand {
            command: path.to_owned(),
            cwd: Some(cwd.to_owned()),
            force_kill_after: Some(FORCE_KILL_AFTER),
            ..ChildCommand::default()
        })
        .map_err(|error| error.to_string())?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.scope.take_stdin(), child.stdout, child.stderr)
        else {
            return Err("The process has no pipes".to_owned());
        };
        Ok(SpawnedChildProcess {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            process: Box::new(child.scope),
        })
    }
}

/// The running sidecar.
pub struct ChildProcessHandle {
    stdin: tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    process: Box<dyn ChildProcess>,
}

fn command_failed(operation: &str, cause: impl Into<Value>) -> NativeMonitorClientError {
    NativeMonitorClientError::CommandFailed(NativeMonitorCommandFailed {
        tag: "NativeMonitorCommandFailed".to_owned(),
        operation: operation.to_owned(),
        cause: Some(cause.into()),
    })
}

fn decode_failed(cause: impl Into<Value>) -> NativeMonitorClientError {
    NativeMonitorClientError::DecodeFailed(NativeMonitorDecodeFailed {
        tag: "NativeMonitorDecodeFailed".to_owned(),
        cause: Some(cause.into()),
    })
}

fn unavailable(reason: Option<String>, fallback: &str) -> NativeMonitorClientError {
    NativeMonitorClientError::Unavailable(NativeMonitorUnavailable {
        tag: "NativeMonitorUnavailable".to_owned(),
        reason: reason.unwrap_or_else(|| fallback.to_owned()),
    })
}

fn stream_closed() -> NativeMonitorClientError {
    NativeMonitorClientError::StreamClosed(NativeMonitorStreamClosed {
        tag: "NativeMonitorStreamClosed".to_owned(),
    })
}

fn to_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn version_number(version: f64) -> serde_json::Number {
    // The range check keeps the cast exact.
    if version.fract() == 0.0 && version.abs() < 9e15 {
        return (version as i64).into();
    }
    serde_json::Number::from_f64(version).unwrap_or_else(|| 0.into())
}

fn sampled_at_iso(sampled_at_unix_ms: i64) -> Option<String> {
    crate::iso::format(sampled_at_unix_ms as f64)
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

/// Resolves once the client is closed or dropped.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    // An error means the client is gone.
    let _ = stop.wait_for(|stopped| *stopped).await;
}

/// Writes one command line. It runs as its own task so that a caller giving up cannot leave half a
/// line in the pipe.
async fn write_command(handle: &Arc<ChildProcessHandle>, command: Value) -> Outcome<()> {
    let operation = command
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let line =
        encode_monitor_command(&command).map_err(|cause| command_failed(&operation, cause))?;
    let handle = Arc::clone(handle);
    let written = tokio::spawn(async move {
        let mut stdin = handle.stdin.lock().await;
        stdin.write_all(format!("{line}\n").as_bytes()).await?;
        stdin.flush().await
    })
    .await;
    match written {
        Ok(Ok(())) => Ok(()),
        Ok(Err(cause)) => Err(command_failed(&operation, cause.to_string())),
        Err(cause) => Err(command_failed(&operation, cause.to_string())),
    }
}

struct PendingGuard<'a, V> {
    pending: &'a Pending<V>,
    request_id: String,
}

impl<V> Drop for PendingGuard<'_, V> {
    fn drop(&mut self) {
        lock(self.pending).remove(&self.request_id);
    }
}

struct Inner {
    binary: ResourceMonitorBinary,
    spawner: Arc<dyn ChildProcessSpawner>,
    clock: Arc<dyn DeviceClock>,
    cwd: String,
    root_pid: u32,
    state: Mutex<ClientState>,
    collection_control: Mutex<CollectionControl>,
    applied_collection_control: Mutex<CollectionControl>,
    external_processes: Mutex<Vec<ExternalProcess>>,
    pending_samples: Pending<Reply<NativeMonitorSnapshot>>,
    pending_process_tables: Pending<Reply<Vec<ResourceMonitorProcessTableEntry>>>,
    pending_histories: Pending<PendingHistoryRequest>,
    snapshots: broadcast::Sender<NativeMonitorSnapshot>,
    health_changes: broadcast::Sender<NativeMonitorClientHealth>,
    /// Holds at most one permit, as the sliding queue of one it replaces.
    retry_queue: Notify,
    control_mutex: Semaphore,
}

impl Inner {
    fn current_health(&self) -> NativeMonitorClientHealth {
        let state = lock(&self.state);
        to_health(&state, lock(&self.collection_control).sample_interval_ms)
    }

    fn publish_health(&self) {
        // Sent under the state lock, so that the last health sent is the newest.
        let state = lock(&self.state);
        let health = to_health(&state, lock(&self.collection_control).sample_interval_ms);
        // Nobody may be listening.
        let _ = self.health_changes.send(health);
    }

    fn update_state(&self, update: impl FnOnce(&mut ClientState)) {
        update(&mut lock(&self.state));
    }

    fn fail_pending(&self, error: &NativeMonitorClientError) {
        let samples = std::mem::take(&mut *lock(&self.pending_samples));
        let process_tables = std::mem::take(&mut *lock(&self.pending_process_tables));
        let histories = std::mem::take(&mut *lock(&self.pending_histories));
        // A send fails only when its caller has given up.
        for deferred in samples.into_values() {
            let _ = deferred.send(Err(error.clone()));
        }
        for deferred in process_tables.into_values() {
            let _ = deferred.send(Err(error.clone()));
        }
        for request in histories.into_values() {
            let _ = request.deferred.send(Err(error.clone()));
        }
    }

    /// Marks the sidecar healthy after a sample; whether that changed anything.
    fn mark_sampled(&self, last_sample_at: Option<String>) {
        let health_changed = {
            let mut state = lock(&self.state);
            let changed = state.status != "healthy" || state.last_error.is_some();
            state.status = "healthy".to_owned();
            state.last_error = None;
            if last_sample_at.is_some() {
                state.last_sample_at = last_sample_at;
            }
            changed
        };
        if health_changed {
            self.publish_health();
        }
    }

    fn process_event(
        &self,
        event: ResourceMonitorEvent,
        hello_deferred: &mut Option<oneshot::Sender<Value>>,
        generation: i64,
    ) -> Outcome<()> {
        match event {
            ResourceMonitorEvent::Hello(hello) => {
                self.update_state(|state| {
                    state.status = "starting".to_owned();
                    state.hello = Some(hello.clone());
                    state.last_error = None;
                });
                self.publish_health();
                if let Some(deferred) = hello_deferred.take() {
                    let _ = deferred.send(hello);
                }
            }
            ResourceMonitorEvent::Snapshot {
                request_id,
                sampled_at_unix_ms,
                event,
            } => {
                self.mark_sampled(sampled_at_iso(sampled_at_unix_ms));
                let native_snapshot = NativeMonitorSnapshot {
                    generation,
                    snapshot: event,
                };
                let deferred = request_id
                    .and_then(|request_id| lock(&self.pending_samples).remove(&request_id));
                let _ = self.snapshots.send(native_snapshot.clone());
                if let Some(deferred) = deferred {
                    let _ = deferred.send(Ok(native_snapshot));
                }
            }
            ResourceMonitorEvent::ProcessTable {
                request_id,
                processes,
            } => {
                let deferred = lock(&self.pending_process_tables).remove(&request_id);
                if let Some(deferred) = deferred {
                    let _ = deferred.send(Ok(processes));
                }
            }
            ResourceMonitorEvent::HistoryChunk {
                request_id,
                done,
                snapshots,
            } => {
                self.mark_sampled(
                    snapshots
                        .last()
                        .and_then(|snapshot| sampled_at_iso(snapshot.sampled_at_unix_ms)),
                );
                let completed = {
                    let mut pending = lock(&self.pending_histories);
                    if let Some(request) = pending.get_mut(&request_id) {
                        request.snapshots.extend(snapshots);
                    }
                    if done {
                        pending.remove(&request_id)
                    } else {
                        None
                    }
                };
                if let Some(request) = completed {
                    let _ = request.deferred.send(Ok(request.snapshots));
                }
            }
            ResourceMonitorEvent::Error {
                code,
                message,
                recoverable,
            } => {
                self.update_state(|state| {
                    state.status = "degraded".to_owned();
                    state.last_error = Some(message.clone());
                });
                self.publish_health();
                if !recoverable {
                    return Err(command_failed(&code, message));
                }
            }
        }
        Ok(())
    }

    /// Reads NDJSON events until the stream ends.
    async fn read_events(
        &self,
        stdout: Box<dyn AsyncRead + Send + Unpin>,
        hello: oneshot::Sender<Value>,
        generation: i64,
    ) -> Outcome<()> {
        let mut hello = Some(hello);
        let mut stdout = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            let length = stdout
                .read_until(b'\n', &mut line)
                .await
                .map_err(|cause| decode_failed(cause.to_string()))?;
            if length == 0 {
                return Ok(());
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let value: Value =
                serde_json::from_slice(&line).map_err(|cause| decode_failed(cause.to_string()))?;
            if let Some(version) = event_version(&value)
                && version != RESOURCE_MONITOR_PROTOCOL_VERSION as f64
            {
                return Err(NativeMonitorClientError::ProtocolMismatch(
                    NativeMonitorProtocolMismatch {
                        tag: "NativeMonitorProtocolMismatch".to_owned(),
                        expected_version: RESOURCE_MONITOR_PROTOCOL_VERSION as i64,
                        received_version: version_number(version),
                    },
                ));
            }
            let event = decode_monitor_event(value).map_err(decode_failed)?;
            self.process_event(event, &mut hello, generation)?;
        }
    }

    /// Runs the sidecar until it fails.
    async fn drive(
        self: &Arc<Self>,
        handle: &Arc<ChildProcessHandle>,
        stdout: Box<dyn AsyncRead + Send + Unpin>,
        mut stderr: Box<dyn AsyncRead + Send + Unpin>,
        generation: i64,
    ) -> Outcome<Infallible> {
        let (hello_deferred, hello) = oneshot::channel();
        let mut events = JoinSet::new();
        let inner = Arc::clone(self);
        events.spawn(async move { inner.read_events(stdout, hello_deferred, generation).await });
        let mut drain = JoinSet::new();
        drain.spawn(async move {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        });

        let hello = tokio::select! {
            biased;
            Ok(hello) = hello => hello,
            () = self.clock.sleep(HANDSHAKE_TIMEOUT) => {
                return Err(NativeMonitorClientError::HandshakeTimedOut(
                    NativeMonitorHandshakeTimedOut {
                        tag: "NativeMonitorHandshakeTimedOut".to_owned(),
                        timeout_ms: to_millis(HANDSHAKE_TIMEOUT),
                    },
                ));
            }
        };
        synchronize_collection_control_on_start(
            &self.control_mutex,
            &self.collection_control,
            &self.applied_collection_control,
            |control| async move {
                let external_processes = lock(&self.external_processes).clone();
                write_command(
                    handle,
                    json!({
                        "version": RESOURCE_MONITOR_PROTOCOL_VERSION,
                        "type": "configure",
                        "rootPid": self.root_pid,
                        "sampleIntervalMs": control.sample_interval_ms,
                        "externalProcesses": external_processes,
                    }),
                )
                .await?;
                if control.live_subscriber_count > 0 {
                    write_command(handle, set_streaming_command(true)).await?;
                }
                Ok(())
            },
            || {
                self.update_state(|state| {
                    state.status = "healthy".to_owned();
                    state.hello = Some(hello);
                });
                self.publish_health();
            },
        )
        .await?;

        let external_processes = lock(&self.external_processes).clone();
        write_command(handle, set_external_processes_command(&external_processes)).await?;

        tokio::select! {
            biased;
            exit = handle.process.exit_code() => Err(match exit {
                Ok(exit_code) => NativeMonitorClientError::Exited(NativeMonitorExited {
                    tag: "NativeMonitorExited".to_owned(),
                    exit_code: exit_code.into(),
                }),
                Err(cause) => command_failed("waitForExit", cause),
            }),
            ended = events.join_next() => Err(match ended {
                Some(Ok(Err(error))) => error,
                Some(Err(cause)) => decode_failed(cause.to_string()),
                Some(Ok(Ok(()))) | None => stream_closed(),
            }),
        }
    }

    /// One run of the sidecar, from start to exit. `None` when the client was closed.
    async fn run_attempt(
        self: &Arc<Self>,
        stop: &mut watch::Receiver<bool>,
    ) -> Option<NativeMonitorClientError> {
        let path = match self.binary.resolve() {
            Ok(path) => path,
            Err(error) => return Some(NativeMonitorClientError::ResourceMonitorBinary(error)),
        };
        let child = match self.spawner.spawn(&path, &self.cwd) {
            Ok(child) => child,
            Err(cause) => {
                return Some(NativeMonitorClientError::SpawnFailed(
                    NativeMonitorSpawnFailed {
                        tag: "NativeMonitorSpawnFailed".to_owned(),
                        path,
                        cause: Some(cause.into()),
                    },
                ));
            }
        };
        let handle = Arc::new(ChildProcessHandle {
            stdin: tokio::sync::Mutex::new(child.stdin),
            process: child.process,
        });
        let generation = {
            let mut state = lock(&self.state);
            state.status = "starting".to_owned();
            state.handle = Some(Arc::clone(&handle));
            state.hello = None;
            state.restart_count
        };
        self.publish_health();
        let error = tokio::select! {
            biased;
            () = stopped(stop) => None,
            outcome = self.drive(&handle, child.stdout, child.stderr, generation) => match outcome {
                Err(error) => Some(error),
                Ok(never) => match never {},
            },
        };
        handle.process.close().await;
        self.update_state(|state| state.handle = None);
        error
    }

    async fn supervise(self: &Arc<Self>, stop: &mut watch::Receiver<bool>) {
        let mut failures: Vec<i64> = Vec::new();
        let mut restart_attempt = 0;
        while let Some(error) = self.run_attempt(stop).await {
            let now = self.clock.now_ms();
            let recent_failures = retain_recent_native_monitor_failures(&failures, now);
            if recent_failures.is_empty() {
                restart_attempt = 0;
            }
            failures = recent_failures;
            failures.push(now);
            let exhausted = failures.len() >= MAX_FAILURES_PER_WINDOW;
            self.update_state(|state| {
                state.status = if exhausted { "unavailable" } else { "degraded" }.to_owned();
                state.hello = None;
                state.last_error = Some(error_message(&error));
                state.restart_count += 1;
            });
            self.publish_health();
            self.fail_pending(&error);

            if exhausted {
                tokio::select! {
                    biased;
                    () = stopped(stop) => return,
                    () = self.retry_queue.notified() => {}
                }
                failures.clear();
                restart_attempt = 0;
                self.update_state(|state| {
                    state.status = "starting".to_owned();
                    state.hello = None;
                    state.last_error = None;
                });
                self.publish_health();
                continue;
            }

            let manually_retried = tokio::select! {
                biased;
                () = stopped(stop) => return,
                () = self.retry_queue.notified() => true,
                () = self.clock.sleep(restart_delay(restart_attempt)) => false,
            };
            restart_attempt = if manually_retried {
                0
            } else {
                restart_attempt + 1
            };
        }
    }

    fn commandable_handle(&self) -> Option<Arc<ChildProcessHandle>> {
        let state = lock(&self.state);
        can_command_native_monitor_sidecar(&state.status, state.handle.is_some())
            .then(|| state.handle.clone())
            .flatten()
    }

    async fn apply_collection_control(
        &self,
        previous: CollectionControl,
        next: CollectionControl,
    ) -> Outcome<()> {
        let Some(handle) = self.commandable_handle() else {
            return Ok(());
        };
        if previous.sample_interval_ms != next.sample_interval_ms {
            write_command(
                &handle,
                json!({
                    "version": RESOURCE_MONITOR_PROTOCOL_VERSION,
                    "type": "setSampleInterval",
                    "sampleIntervalMs": next.sample_interval_ms,
                }),
            )
            .await?;
        }
        let was_streaming = previous.live_subscriber_count > 0;
        let is_streaming = next.live_subscriber_count > 0;
        if was_streaming != is_streaming {
            write_command(&handle, set_streaming_command(is_streaming)).await?;
        }
        Ok(())
    }

    async fn update_collection_control(
        &self,
        update: impl FnOnce(&CollectionControl) -> CollectionControl,
    ) -> Outcome<()> {
        let _permit = self.control_mutex.acquire().await.ok();
        let updated = commit_collection_control_update(
            &self.collection_control,
            &self.applied_collection_control,
            update,
            |previous, next| self.apply_collection_control(previous, next),
        )
        .await;
        self.publish_health();
        updated.map(drop)
    }

    async fn change_live_subscriber_count(&self, delta: i64) -> Outcome<()> {
        self.update_collection_control(|current| {
            let live_subscriber_count = (current.live_subscriber_count + delta).max(0);
            CollectionControl {
                host_power: current.host_power.clone(),
                live_subscriber_count,
                sample_interval_ms: resolve_native_sample_interval_ms(
                    &current.host_power,
                    live_subscriber_count,
                ),
            }
        })
        .await
    }

    /// Sends a request and waits for the event that answers it.
    async fn request<T, V>(
        &self,
        (operation, timeout): (&str, Duration),
        pending: &Pending<V>,
        register: impl FnOnce(Reply<T>) -> V,
        fields: Value,
    ) -> Outcome<T> {
        let Some(handle) = self.commandable_handle() else {
            return Err(unavailable(
                lock(&self.state).last_error.clone(),
                "sidecar is not running",
            ));
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut command = json!({
            "version": RESOURCE_MONITOR_PROTOCOL_VERSION,
            "type": operation,
            "requestId": request_id,
        });
        if let (Value::Object(command), Value::Object(fields)) = (&mut command, fields) {
            command.extend(fields);
        }
        let (deferred, reply) = oneshot::channel();
        lock(pending).insert(request_id.clone(), register(deferred));
        let _guard = PendingGuard {
            pending,
            request_id,
        };
        write_command(&handle, command).await?;
        tokio::select! {
            biased;
            Ok(reply) = reply => reply,
            () = self.clock.sleep(timeout) => Err(NativeMonitorClientError::RequestTimedOut(
                NativeMonitorRequestTimedOut {
                    tag: "NativeMonitorRequestTimedOut".to_owned(),
                    operation: operation.to_owned(),
                    timeout_ms: to_millis(timeout),
                },
            )),
        }
    }
}

fn set_streaming_command(enabled: bool) -> Value {
    json!({
        "version": RESOURCE_MONITOR_PROTOCOL_VERSION,
        "type": "setStreaming",
        "enabled": enabled,
    })
}

fn set_external_processes_command(processes: &[ExternalProcess]) -> Value {
    json!({
        "version": RESOURCE_MONITOR_PROTOCOL_VERSION,
        "type": "setExternalProcesses",
        "processes": processes,
    })
}

/// One live subscriber. Dropping it takes back the count that `acquire` raised.
struct LiveSubscriber {
    inner: Arc<Inner>,
    /// Spawned, so that a reader giving up cannot leave the count half raised.
    acquire: Option<JoinHandle<Outcome<()>>>,
    acquired: bool,
}

impl LiveSubscriber {
    fn new(inner: Arc<Inner>) -> Self {
        let raise = Arc::clone(&inner);
        Self {
            inner,
            acquire: Some(tokio::spawn(async move {
                raise.change_live_subscriber_count(1).await
            })),
            acquired: false,
        }
    }

    async fn acquired(&mut self) -> Outcome<()> {
        let Some(acquire) = &mut self.acquire else {
            return Ok(());
        };
        let raised = acquire
            .await
            .unwrap_or_else(|cause| Err(command_failed("setStreaming", cause.to_string())));
        self.acquire = None;
        self.acquired = raised.is_ok();
        raised
    }
}

impl Drop for LiveSubscriber {
    fn drop(&mut self) {
        let acquire = self.acquire.take();
        if acquire.is_none() && !self.acquired {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        runtime.spawn(async move {
            if let Some(acquire) = acquire
                && !matches!(acquire.await, Ok(Ok(())))
            {
                return;
            }
            // A failure is sent again with the next change.
            let _ = inner.change_live_subscriber_count(-1).await;
        });
    }
}

/// `NativeMonitorClient`. Dropping it stops the sidecar in the background; `close` waits for that.
pub struct NativeMonitorClient {
    inner: Arc<Inner>,
    stop: watch::Sender<bool>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

/// `subscribeHealth`'s result.
pub struct NativeMonitorHealthSubscription {
    pub latest: NativeMonitorClientHealth,
    pub changes: BoxStream<'static, NativeMonitorClientHealth>,
}

/// `make`. Starts the sidecar; must run inside a tokio runtime.
pub fn make(
    binary: ResourceMonitorBinary,
    spawner: Arc<dyn ChildProcessSpawner>,
    clock: Arc<dyn DeviceClock>,
    cwd: String,
) -> NativeMonitorClient {
    make_for_root(binary, spawner, clock, cwd, std::process::id())
}

/// `make` for a sidecar that samples the tree of another process, the Node server.
pub fn make_for_root(
    binary: ResourceMonitorBinary,
    spawner: Arc<dyn ChildProcessSpawner>,
    clock: Arc<dyn DeviceClock>,
    cwd: String,
    root_pid: u32,
) -> NativeMonitorClient {
    let collection_control = CollectionControl {
        host_power: DesktopHostPowerSnapshot {
            source: HostPowerSource::Unknown,
            idle: BackgroundBooleanState::Unknown,
            idle_seconds: None,
            locked: BackgroundBooleanState::Unknown,
            suspended: false,
            on_battery: BackgroundBooleanState::Unknown,
            low_power_mode: BackgroundBooleanState::Unknown,
            thermal_state: HostPowerThermalState::Unknown,
            stale: true,
            updated_at: sampled_at_iso(clock.now_ms()).unwrap_or_default(),
        },
        live_subscriber_count: 0,
        sample_interval_ms: IDLE_SAMPLE_INTERVAL_MS,
    };
    let inner = Arc::new(Inner {
        binary,
        spawner,
        clock,
        cwd,
        root_pid,
        state: Mutex::new(initial_state()),
        applied_collection_control: Mutex::new(collection_control.clone()),
        collection_control: Mutex::new(collection_control),
        external_processes: Mutex::default(),
        pending_samples: Mutex::default(),
        pending_process_tables: Mutex::default(),
        pending_histories: Mutex::default(),
        snapshots: broadcast::Sender::new(8),
        health_changes: broadcast::Sender::new(4),
        retry_queue: Notify::new(),
        control_mutex: Semaphore::new(1),
    });
    let (stop, mut stop_requested) = watch::channel(false);
    let supervised = Arc::clone(&inner);
    let supervisor = tokio::spawn(async move {
        let run = AssertUnwindSafe(supervised.supervise(&mut stop_requested)).catch_unwind();
        if run.await.is_err() {
            supervised.update_state(|state| {
                state.status = "unavailable".to_owned();
                state.handle = None;
                state.hello = None;
                state.last_error =
                    Some("Resource monitor supervisor stopped unexpectedly.".to_owned());
            });
            supervised.publish_health();
            tracing::warn!("Resource monitor supervisor failed");
        }
    });
    NativeMonitorClient {
        inner,
        stop,
        supervisor: Mutex::new(Some(supervisor)),
    }
}

impl NativeMonitorClient {
    /// Stops the sidecar and returns after its exit. It is not started again.
    pub async fn close(&self) {
        self.stop.send_replace(true);
        let supervisor = lock(&self.supervisor).take();
        if let Some(supervisor) = supervisor {
            // The supervisor catches its own panics.
            let _ = supervisor.await;
        }
    }

    /// The `capabilities` of the sidecar's hello.
    pub fn capabilities(&self) -> Outcome<Value> {
        let state = lock(&self.inner.state);
        state
            .hello
            .as_ref()
            .and_then(|hello| hello.get("capabilities"))
            .cloned()
            .ok_or_else(|| unavailable(state.last_error.clone(), "handshake is incomplete"))
    }

    /// The live snapshots. The sidecar samples on a timer for as long as one such stream is read.
    pub fn snapshots(&self) -> BoxStream<'static, Outcome<NativeMonitorSnapshot>> {
        let inner = Arc::clone(&self.inner);
        stream::once(async move {
            let changes = inner.snapshots.subscribe();
            let mut subscriber = LiveSubscriber::new(inner);
            match subscriber.acquired().await {
                Err(error) => stream::once(async { Err(error) }).boxed(),
                Ok(()) => sliding_stream(changes)
                    .map(move |snapshot| {
                        let _held = &subscriber;
                        Ok(snapshot)
                    })
                    .boxed(),
            }
        })
        .flatten()
        .boxed()
    }

    pub async fn read_history(&self, window_ms: i64) -> Outcome<Vec<ResourceMonitorSnapshotEvent>> {
        self.inner
            .request(
                ("readHistory", HISTORY_REQUEST_TIMEOUT),
                &self.inner.pending_histories,
                |deferred| PendingHistoryRequest {
                    deferred,
                    snapshots: Vec::new(),
                },
                json!({ "windowMs": window_ms.max(0) }),
            )
            .await
    }

    pub async fn set_external_processes(&self, processes: Vec<ExternalProcess>) -> Outcome<()> {
        let command = set_external_processes_command(&processes);
        *lock(&self.inner.external_processes) = processes;
        match self.inner.commandable_handle() {
            Some(handle) => write_command(&handle, command).await,
            None => Ok(()),
        }
    }

    pub async fn set_host_power_state(&self, host_power: DesktopHostPowerSnapshot) -> Outcome<()> {
        self.inner
            .update_collection_control(|current| CollectionControl {
                sample_interval_ms: resolve_native_sample_interval_ms(
                    &host_power,
                    current.live_subscriber_count,
                ),
                live_subscriber_count: current.live_subscriber_count,
                host_power,
            })
            .await
    }

    pub async fn sample_now(&self) -> Outcome<NativeMonitorSnapshot> {
        self.inner
            .request(
                ("sampleNow", SAMPLE_REQUEST_TIMEOUT),
                &self.inner.pending_samples,
                |deferred| deferred,
                Value::Null,
            )
            .await
    }

    pub async fn process_table(&self) -> Outcome<Vec<ResourceMonitorProcessTableEntry>> {
        self.inner
            .request(
                ("processTable", PROCESS_TABLE_REQUEST_TIMEOUT),
                &self.inner.pending_process_tables,
                |deferred| deferred,
                Value::Null,
            )
            .await
    }

    /// Starts the sidecar again now; whether there was anything to retry.
    pub fn retry(&self) -> bool {
        let accepted = {
            let state = lock(&self.inner.state);
            can_request_native_monitor_retry(&state.status, state.handle.is_some())
        };
        if accepted {
            self.inner.retry_queue.notify_one();
        }
        accepted
    }

    pub fn health(&self) -> NativeMonitorClientHealth {
        self.inner.current_health()
    }

    pub fn subscribe_health(&self) -> NativeMonitorHealthSubscription {
        // Subscribed before the read, so that no change falls between them.
        let changes = self.inner.health_changes.subscribe();
        NativeMonitorHealthSubscription {
            latest: self.health(),
            changes: sliding_stream(changes),
        }
    }
}

impl resource_monitor::NativeMonitorClient for NativeMonitorClient {
    fn subscribe_health(
        &self,
    ) -> (
        NativeMonitorClientHealth,
        BoxStream<'static, NativeMonitorClientHealth>,
    ) {
        let subscription = NativeMonitorClient::subscribe_health(self);
        (subscription.latest, subscription.changes)
    }

    fn health(&self) -> BoxFuture<'_, NativeMonitorClientHealth> {
        async { NativeMonitorClient::health(self) }.boxed()
    }

    fn set_external_processes(
        &self,
        processes: Vec<ExternalProcess>,
    ) -> BoxFuture<'_, Outcome<()>> {
        NativeMonitorClient::set_external_processes(self, processes).boxed()
    }

    fn set_host_power_state(&self, power: DesktopHostPowerSnapshot) -> BoxFuture<'_, Outcome<()>> {
        NativeMonitorClient::set_host_power_state(self, power).boxed()
    }

    fn snapshots(&self) -> BoxStream<'static, Outcome<NativeMonitorSnapshot>> {
        NativeMonitorClient::snapshots(self)
    }

    fn sample_now(&self) -> BoxFuture<'_, Outcome<NativeMonitorSnapshot>> {
        NativeMonitorClient::sample_now(self).boxed()
    }

    fn read_history(
        &self,
        window_ms: i64,
    ) -> BoxFuture<'_, Outcome<Vec<ResourceMonitorSnapshotEvent>>> {
        NativeMonitorClient::read_history(self, window_ms).boxed()
    }

    fn retry(&self) -> BoxFuture<'_, bool> {
        async { NativeMonitorClient::retry(self) }.boxed()
    }
}

#[cfg(test)]
mod tests;

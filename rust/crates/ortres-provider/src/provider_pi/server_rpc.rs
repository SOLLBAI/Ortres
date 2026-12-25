#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/rpc.ts` lines 24–110 and
//! 198–480 (the transport half). Slice 3 of #1432 (C8). The framing half
//! (JSONL framer, record parsing, error summary, model slugs) is already
//! merged in `crate::pi_rpc` from #1099 and is reused here, not redefined.
//! The live `ChildProcessSpawner` spawn is an injected slice; process-group
//! signalling reuses the merged `claude_process::signal_process_group`.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot, watch};

use crate::claude_process::{ProcessSignal, signal_process_group};
use crate::pi_rpc::{
    MAX_PI_RECORD_CHARS, PiJsonlFramer, describe_pi_stdout_closure, parse_pi_record,
    summarize_pi_error,
};

/// `PiRpcError` (lines 24–32).
#[derive(Debug, Clone, PartialEq)]
pub struct PiRpcError {
    pub operation: String,
    pub detail: Option<String>,
    pub cause: Option<Value>,
}

impl PiRpcError {
    pub fn new(operation: &str) -> Self {
        Self {
            operation: operation.to_string(),
            detail: None,
            cause: None,
        }
    }

    pub fn with_detail(operation: &str, detail: String) -> Self {
        Self {
            operation: operation.to_string(),
            detail: Some(detail),
            cause: None,
        }
    }

    pub fn with_cause(operation: &str, cause: Value) -> Self {
        Self {
            operation: operation.to_string(),
            detail: None,
            cause: Some(cause),
        }
    }
}

impl fmt::Display for PiRpcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(formatter, "Pi RPC {} failed: {}.", self.operation, detail),
            None => write!(formatter, "Pi RPC {} failed.", self.operation),
        }
    }
}

impl std::error::Error for PiRpcError {}

/// `PiRpcTimeoutError` (lines 34–44).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRpcTimeoutError {
    pub operation: String,
    pub timeout_ms: i64,
}

impl fmt::Display for PiRpcTimeoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Pi RPC {} failed: timed out after {}ms.",
            self.operation, self.timeout_ms
        )
    }
}

impl std::error::Error for PiRpcTimeoutError {}

/// `PiRpcError | PiRpcTimeoutError` (Effect error channel).
#[derive(Debug, Clone, PartialEq)]
pub enum PiRpcRequestError {
    Rpc(PiRpcError),
    Timeout(PiRpcTimeoutError),
}

impl fmt::Display for PiRpcRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(error) => write!(formatter, "{error}"),
            Self::Timeout(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for PiRpcRequestError {}

impl From<PiRpcError> for PiRpcRequestError {
    fn from(error: PiRpcError) -> Self {
        Self::Rpc(error)
    }
}

impl From<PiRpcTimeoutError> for PiRpcRequestError {
    fn from(error: PiRpcTimeoutError) -> Self {
        Self::Timeout(error)
    }
}

/// `PiRpcRecord` (line 46).
pub type PiRpcRecord = Map<String, Value>;

/// `piRecordField` (lines 48–50).
pub fn pi_record_field<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.as_object().and_then(|object| object.get(key))
}

/// `piRecordString` (lines 52–55).
pub fn pi_record_string<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    pi_record_field(input, key).and_then(Value::as_str)
}

/// `piRecordNumber` (lines 57–60).
pub fn pi_record_number(input: &Value, key: &str) -> Option<f64> {
    pi_record_field(input, key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

/// `PiRpcSpawnOptions` (lines 89–94).
#[derive(Debug, Clone, PartialEq)]
pub struct PiRpcSpawnOptions {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: HashMap<String, String>,
}

pub use ortres_shared::shell::ResolvedSpawnCommand;

/// Node's `shell: true`: the resolved words are already quoted for the shell's one line.
fn spawn_command(resolved: &ResolvedSpawnCommand) -> Command {
    if !resolved.shell {
        let mut command = Command::new(&resolved.command);
        command.args(&resolved.args);
        return command;
    }
    let line = std::iter::once(resolved.command.as_str())
        .chain(resolved.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    #[cfg(windows)]
    {
        let mut command =
            Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
        command
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{line}\""));
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &line]);
        command
    }
}

/// Command resolver slice (`resolveSpawnCommand`).
pub type ResolveSpawnCommandFn = Arc<
    dyn Fn(String, Vec<String>, HashMap<String, String>) -> Result<ResolvedSpawnCommand, String>
        + Send
        + Sync,
>;

/// Platform string slice (`HostProcess.Platform`).
pub fn host_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// `DEFAULT_REQUEST_TIMEOUT_MS` (line 107).
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
const TERMINATION_GRACE: Duration = Duration::from_secs(1);
const TERMINATION_POLL_INTERVAL: Duration = Duration::from_millis(20);

type PendingMap = HashMap<String, oneshot::Sender<Result<Value, PiRpcError>>>;

#[derive(Clone)]
struct TransportDown {
    watch_rx: watch::Receiver<Option<PiRpcError>>,
}

impl TransportDown {
    async fn get(&self) -> Option<PiRpcError> {
        self.watch_rx.borrow().clone()
    }

    async fn wait(&self) -> Option<PiRpcError> {
        let mut rx = self.watch_rx.clone();
        loop {
            if let Some(error) = rx.borrow().clone() {
                return Some(error);
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    }
}

struct SharedState {
    pending: Arc<TokioMutex<PendingMap>>,
    transport_watch_tx: watch::Sender<Option<PiRpcError>>,
    events_tx: mpsc::UnboundedSender<Result<PiRpcRecord, PiRpcError>>,
    exit_cell: Arc<TokioMutex<Option<Result<i64, PiRpcError>>>>,
    exit_notify: Arc<Notify>,
    child_exited: Arc<TokioMutex<bool>>,
    diagnosing_stdout_close: Arc<TokioMutex<bool>>,
}

impl SharedState {
    async fn fail_transport(&self, error: PiRpcError) {
        {
            let current = self.transport_watch_tx.borrow().clone();
            if current.is_some() {
                return;
            }
        }
        let _ = self.transport_watch_tx.send(Some(error.clone()));
        let drained: Vec<_> = {
            let mut pending = self.pending.lock().await;
            pending.drain().collect()
        };
        for (_, sender) in drained {
            let _ = sender.send(Err(error.clone()));
        }
        let _ = self.events_tx.send(Err(error));
    }

    async fn current_exit(&self) -> Option<Result<i64, PiRpcError>> {
        self.exit_cell.lock().await.clone()
    }
}

/// One request's place in `pending`, given up when the request ends.
struct PendingEntry {
    pending: Arc<TokioMutex<PendingMap>>,
    id: String,
}

impl Drop for PendingEntry {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.try_lock() {
            pending.remove(&self.id);
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (pending, id) = (Arc::clone(&self.pending), std::mem::take(&mut self.id));
            runtime.spawn(async move { pending.lock().await.remove(&id) });
        }
    }
}

/// `PiRpcConnection` (lines 96–105) over a spawned child.
pub struct PiRpcConnection {
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<TokioMutex<PendingMap>>,
    next_id: Arc<TokioMutex<i64>>,
    events_rx: Arc<TokioMutex<mpsc::UnboundedReceiver<Result<PiRpcRecord, PiRpcError>>>>,
    transport_down: TransportDown,
    exit_cell: Arc<TokioMutex<Option<Result<i64, PiRpcError>>>>,
    exit_notify: Arc<Notify>,
    child_pid: i64,
    platform: String,
    child_exited: Arc<TokioMutex<bool>>,
    state: Arc<SharedState>,
    terminated: AtomicBool,
}

/// The TypeScript connection's scope finalizer, for a caller that stops waiting.
impl Drop for PiRpcConnection {
    fn drop(&mut self) {
        let exited = self.child_exited.try_lock().is_ok_and(|exited| *exited);
        if exited || self.terminated.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let stop = stop_pi_process(
                Arc::clone(&self.state),
                self.child_pid,
                self.platform.clone(),
            );
            // Stdin stays open until Pi has been signalled, or it quits on EOF first.
            let stdin = self.outgoing.clone();
            runtime.spawn(async move {
                stop.await;
                drop(stdin);
            });
        }
    }
}

async fn stop_pi_process(state: Arc<SharedState>, pid: i64, platform: String) {
    state
        .fail_transport(PiRpcError::with_detail(
            "terminate",
            "pi process was stopped".to_string(),
        ))
        .await;
    if platform == "win32" {
        // The pid of an exited child can already name another program.
        if !*state.child_exited.lock().await {
            terminate_windows_tree(pid).await;
        }
    } else {
        terminate_pi_process_remote(pid, Arc::clone(&state.child_exited)).await;
    }
}

impl PiRpcConnection {
    /// `send` (lines 433–443).
    pub async fn send(&self, record: &Value) -> Result<(), PiRpcError> {
        let mut bytes = serde_json::to_vec(record)
            .map_err(|error| PiRpcError::with_cause("encode", Value::String(error.to_string())))?;
        bytes.push(b'\n');
        if let Some(error) = self.transport_down.get().await {
            return Err(error);
        }
        match self.outgoing.send(bytes) {
            Ok(()) => Ok(()),
            Err(_) => Err(self
                .transport_down
                .get()
                .await
                .unwrap_or_else(|| PiRpcError::new("write"))),
        }
    }

    /// `request` (lines 445–469).
    pub async fn request(
        &self,
        record: &Value,
        timeout_ms: Option<u64>,
    ) -> Result<Value, PiRpcRequestError> {
        let timeout_ms = timeout_ms.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
        let operation = record
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("request")
            .to_string();
        let id = {
            let mut next = self.next_id.lock().await;
            let value = format!("t3-{}", *next);
            *next += 1;
            value
        };
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), sender);
        // Also for a caller that stops waiting.
        let _entry = PendingEntry {
            pending: Arc::clone(&self.pending),
            id: id.clone(),
        };
        let mut outgoing_record = record.clone();
        if let Value::Object(map) = &mut outgoing_record {
            map.insert("id".to_string(), Value::String(id.clone()));
        }
        if let Err(error) = self.send(&outgoing_record).await {
            return Err(PiRpcRequestError::Rpc(error));
        }
        let transport_down = self.transport_down.clone();
        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), async move {
            tokio::select! {
                biased;
                result = receiver => {
                    match result {
                        Ok(Ok(value)) => Ok::<Value, PiRpcRequestError>(value),
                        Ok(Err(error)) => Err(PiRpcRequestError::Rpc(error)),
                        Err(_) => Err(PiRpcRequestError::Rpc(PiRpcError::new("request"))),
                    }
                }
                error = transport_down.wait() => {
                    Err(PiRpcRequestError::Rpc(
                        error.unwrap_or_else(|| PiRpcError::new("request")),
                    ))
                }
            }
        })
        .await;
        match outcome {
            Ok(result) => result,
            Err(_elapsed) => Err(PiRpcRequestError::Timeout(PiRpcTimeoutError {
                operation,
                timeout_ms: timeout_ms as i64,
            })),
        }
    }

    /// Puts `record` in the same queue as Pi's own, so the two keep their order. False once the
    /// transport failed or ended.
    pub fn offer_event(&self, record: PiRpcRecord) -> bool {
        self.transport_down.watch_rx.borrow().is_none()
            && self.state.events_tx.send(Ok(record)).is_ok()
    }

    /// `Queue.fail(connection.events, error)`: queued records are still read before the error.
    pub fn fail_events(&self, error: PiRpcError) {
        // The receiver lives in this connection, so the send cannot fail.
        let _ = self.state.events_tx.send(Err(error));
    }

    /// Reads and drops the records, for a connection nothing listens to.
    pub fn discard_events(&self) {
        let events = Arc::clone(&self.events_rx);
        tokio::spawn(async move { while events.lock().await.recv().await.is_some() {} });
    }

    /// `events` queue receiver (line 102).
    pub async fn next_event(&self) -> Option<Result<PiRpcRecord, PiRpcError>> {
        self.events_rx.lock().await.recv().await
    }

    /// `exited` deferred (line 103).
    pub async fn exited(&self) -> Result<i64, PiRpcError> {
        loop {
            // Registered before the cell is read, or an exit in between is missed.
            let notified = self.exit_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = self.exit_cell.lock().await.clone() {
                return result;
            }
            notified.await;
        }
    }

    /// `terminate` (lines 476–478): fail the transport, then terminate the process.
    pub async fn terminate(&self) {
        stop_pi_process(
            Arc::clone(&self.state),
            self.child_pid,
            self.platform.clone(),
        )
        .await;
        self.terminated.store(true, Ordering::SeqCst);
    }
}

/// `hasExited` probe (lines 251–260).
pub async fn process_has_exited(child_exited: &TokioMutex<bool>, pid: i64, platform: &str) -> bool {
    if *child_exited.lock().await {
        return true;
    }
    // Windows has no signal 0 here; the exit watcher's flag is all there is.
    platform != "win32" && process_group_exited(pid)
}

/// Signal 0 to the group: any error means it cannot be signalled.
#[cfg(unix)]
fn process_group_exited(pid: i64) -> bool {
    test_process_group(pid).is_err()
}

#[cfg(not(unix))]
fn process_group_exited(_pid: i64) -> bool {
    false
}

/// Never the own group (0) or every process (-1).
#[cfg(unix)]
fn test_process_group(pid: i64) -> Result<(), rustix::io::Errno> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 1)
        .and_then(rustix::process::Pid::from_raw)
        .ok_or(rustix::io::Errno::SRCH)?;
    rustix::process::test_kill_process_group(pid)
}

/// `processGroupGone` (lines 263–270): only ESRCH ends the SIGTERM grace early.
#[cfg(unix)]
pub async fn process_group_gone(pid: i64) -> bool {
    // EPERM means a group member is still alive.
    test_process_group(pid) == Err(rustix::io::Errno::SRCH)
}

#[cfg(not(unix))]
pub async fn process_group_gone(_pid: i64) -> bool {
    false
}

/// `terminatePiProcess` (lines 198–211) with injected probes.
/// `hasExited` is consulted before each signal; once the original child is
/// gone its pid/pgid can be recycled, so escalating blindly could deliver
/// SIGKILL to an unrelated process.
pub async fn terminate_pi_process_with<F, G, H>(mut kill: F, mut has_exited: G, mut group_gone: H)
where
    F: FnMut(ProcessSignal) -> bool,
    G: FnMut() -> bool,
    H: FnMut() -> bool,
{
    if has_exited() {
        return;
    }
    if !kill(ProcessSignal::Term) {
        return;
    }
    let deadline = tokio::time::Instant::now() + TERMINATION_GRACE;
    loop {
        if group_gone() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
    }
    if has_exited() {
        return;
    }
    kill(ProcessSignal::Kill);
}

async fn terminate_pi_process_remote(pid: i64, child_exited: Arc<TokioMutex<bool>>) {
    if process_has_exited(&child_exited, pid, "unix").await {
        return;
    }
    if signal_process_group(pid, ProcessSignal::Term)
        .await
        .is_err()
    {
        return;
    }
    let deadline = tokio::time::Instant::now() + TERMINATION_GRACE;
    loop {
        if process_group_gone(pid).await || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
    }
    if process_has_exited(&child_exited, pid, "unix").await {
        return;
    }
    let _ = signal_process_group(pid, ProcessSignal::Kill).await;
}

/// `terminateWindowsTree` (lines 273–284): Windows `process.kill` leaves
/// extension children and pipes alive; `taskkill /T` reaps the tree.
pub async fn terminate_windows_tree(pid: i64) {
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|key| std::env::var(key).ok(),
        "taskkill.exe",
    );
    let _ = Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

/// `routeRecord` core (lines 312–335): response records resolve pending
/// requests; everything else goes to the events queue.
pub fn route_record(
    record: &Value,
    pending: &mut PendingMap,
    events: &mpsc::UnboundedSender<Result<PiRpcRecord, PiRpcError>>,
) {
    if record.get("type").and_then(Value::as_str) == Some("response")
        && let Some(id) = record.get("id").and_then(Value::as_str)
        && let Some(sender) = pending.remove(id)
    {
        if record.get("success") == Some(&Value::Bool(true)) {
            let _ = sender.send(Ok(record.get("data").cloned().unwrap_or(Value::Null)));
        } else {
            let operation = record
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("request")
                .to_string();
            let error_value = record.get("error").cloned();
            let detail = error_value
                .as_ref()
                .map(summarize_pi_error)
                .unwrap_or_else(|| "unknown error".to_string());
            let mut error = PiRpcError::with_detail(&operation, detail);
            error.cause = error_value.filter(|value| !value.is_null());
            let _ = sender.send(Err(error));
        }
        return;
    }
    if let Value::Object(map) = record.clone() {
        let _ = events.send(Ok(map));
    }
}

/// `makePiRpcConnection` (lines 213–480) over a spawned child.
pub async fn make_pi_rpc_connection(
    resolve_spawn: &ResolveSpawnCommandFn,
    options: &PiRpcSpawnOptions,
    platform: &str,
) -> Result<PiRpcConnection, PiRpcError> {
    let resolved = resolve_spawn(
        options.command.clone(),
        options.args.clone(),
        options.env.clone(),
    )
    .map_err(|cause| PiRpcError::with_cause("spawn", Value::String(cause)))?;
    let mut command = spawn_command(&resolved);
    if let Some(cwd) = &options.cwd {
        command.current_dir(cwd);
    }
    command.env_clear();
    for (key, value) in &options.env {
        command.env(key, value);
    }
    // On stdin EOF Pi quits without its SIGTERM handler, so the later SIGTERM kills it mid-cleanup.
    command.stdin(std::process::Stdio::piped());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    if platform != "win32" {
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|error| PiRpcError::with_cause("spawn", Value::String(error.to_string())))?;
    let child_pid = child.id().map(|id| id as i64).unwrap_or(0);

    let (transport_tx, transport_rx) = watch::channel(None);
    let (events_tx, events_rx) = mpsc::unbounded_channel::<Result<PiRpcRecord, PiRpcError>>();
    let (outgoing_tx, mut outgoing_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let state = Arc::new(SharedState {
        pending: Arc::new(TokioMutex::new(HashMap::new())),
        transport_watch_tx: transport_tx,
        events_tx: events_tx.clone(),
        exit_cell: Arc::new(TokioMutex::new(None)),
        exit_notify: Arc::new(Notify::new()),
        child_exited: Arc::new(TokioMutex::new(false)),
        diagnosing_stdout_close: Arc::new(TokioMutex::new(false)),
    });

    // stdin writer
    if let Some(mut stdin) = child.stdin.take() {
        let state_writer = Arc::clone(&state);
        tokio::spawn(async move {
            while let Some(bytes) = outgoing_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    if *state_writer.diagnosing_stdout_close.lock().await {
                        break;
                    }
                    state_writer.fail_transport(PiRpcError::new("write")).await;
                    break;
                }
            }
        });
    }

    // stdout reader + framer + routing (started before the writer's flush so
    // stdout-close diagnosis can win over broken-pipe stdin).
    if let Some(mut stdout) = child.stdout.take() {
        let state_reader = Arc::clone(&state);
        tokio::spawn(async move {
            let mut framer = PiJsonlFramer::new();
            let mut buffer = vec![0u8; 8192];
            let mut read_error: Option<PiRpcError> = None;
            let mut pending = Vec::new();
            loop {
                match stdout.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(count) => {
                        let chunk = decode_utf8(&mut pending, &buffer[..count]);
                        let framed = framer.push(&chunk);
                        log_dropped_records(&framed.dropped_lengths);
                        for line in framed.lines {
                            if let Some(map) = parse_pi_record(&line) {
                                let record = Value::Object(map);
                                let mut pending_lock = state_reader.pending.lock().await;
                                route_record(&record, &mut pending_lock, &state_reader.events_tx);
                            }
                        }
                    }
                    Err(error) => {
                        read_error = Some(PiRpcError::with_cause(
                            "read",
                            Value::String(error.to_string()),
                        ));
                        break;
                    }
                }
            }
            let flushed = framer.push("\n");
            log_dropped_records(&flushed.dropped_lengths);
            for line in flushed.lines {
                if let Some(map) = parse_pi_record(&line) {
                    let record = Value::Object(map);
                    let mut pending_lock = state_reader.pending.lock().await;
                    route_record(&record, &mut pending_lock, &state_reader.events_tx);
                }
            }
            if let Some(error) = read_error {
                state_reader.fail_transport(error).await;
                return;
            }
            // Claim stdout-close diagnosis before waiting so broken stdin cannot
            // replace the exit error.
            *state_reader.diagnosing_stdout_close.lock().await = true;
            let exit_code = poll_exit_code(&state_reader, Duration::from_millis(250)).await;
            let detail = describe_pi_stdout_closure(exit_code);
            state_reader
                .fail_transport(PiRpcError::with_detail("read", detail))
                .await;
        });
    }

    // stderr drain: discard (length-only logging upstream).
    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut buffer = vec![0u8; 8192];
            loop {
                match stderr.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
    }

    // Exit watcher: populate the exit cell so immediate crashes are diagnosed.
    {
        let state_watcher = Arc::clone(&state);
        tokio::spawn(async move {
            let result = match child.wait().await {
                Ok(status) => {
                    // A signalled child leaves this unset, so the rest of its group is still killed.
                    if status.code().is_some() {
                        *state_watcher.child_exited.lock().await = true;
                    }
                    status
                        .code()
                        .map(|code| code as i64)
                        .ok_or_else(|| PiRpcError::new("exit"))
                }
                Err(error) => Err(PiRpcError::with_cause(
                    "exit",
                    Value::String(error.to_string()),
                )),
            };
            *state_watcher.exit_cell.lock().await = Some(result);
            state_watcher.exit_notify.notify_waiters();
        });
    }

    Ok(PiRpcConnection {
        outgoing: outgoing_tx,
        pending: Arc::clone(&state.pending),
        next_id: Arc::new(TokioMutex::new(0)),
        events_rx: Arc::new(TokioMutex::new(events_rx)),
        transport_down: TransportDown {
            watch_rx: transport_rx,
        },
        exit_cell: Arc::clone(&state.exit_cell),
        exit_notify: Arc::clone(&state.exit_notify),
        child_pid,
        platform: platform.to_string(),
        child_exited: Arc::clone(&state.child_exited),
        state,
        terminated: AtomicBool::new(false),
    })
}

fn log_dropped_records(lengths: &[usize]) {
    for length in lengths {
        eprintln!(
            "Dropping oversized pi stdout record. recordLength={length} maxRecordLength={MAX_PI_RECORD_CHARS}"
        );
    }
}

async fn poll_exit_code(state: &SharedState, timeout: Duration) -> Option<i64> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        // A child killed by a signal has no exit code.
        if let Some(exit) = state.current_exit().await {
            return exit.ok();
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// `Stream.decodeText`: a character split between chunks waits for its end.
fn decode_utf8(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut text = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                text.push_str(valid);
                pending.clear();
                return text;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                text.push_str(&String::from_utf8_lossy(&pending[..valid]));
                let Some(length) = error.error_len() else {
                    pending.drain(..valid);
                    return text;
                };
                text.push('\u{fffd}');
                pending.drain(..valid + length);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_a_character_split_between_two_reads() {
        let mut pending = Vec::new();
        let bytes = "a\u{1f600}b".as_bytes();
        assert_eq!(decode_utf8(&mut pending, &bytes[..3]), "a");
        assert_eq!(decode_utf8(&mut pending, &bytes[3..]), "\u{1f600}b");
        assert_eq!(decode_utf8(&mut pending, &[0xff, b'c']), "\u{fffd}c");
    }

    fn test_state() -> Arc<SharedState> {
        let (transport_tx, _transport_rx) = watch::channel(None);
        let (events_tx, _events_rx) = mpsc::unbounded_channel::<Result<PiRpcRecord, PiRpcError>>();
        Arc::new(SharedState {
            pending: Arc::new(TokioMutex::new(HashMap::new())),
            transport_watch_tx: transport_tx,
            events_tx,
            exit_cell: Arc::new(TokioMutex::new(None)),
            exit_notify: Arc::new(Notify::new()),
            child_exited: Arc::new(TokioMutex::new(false)),
            diagnosing_stdout_close: Arc::new(TokioMutex::new(false)),
        })
    }

    // TS: PiRpcError/PiRpcTimeoutError message shapes (lines 29–43).
    #[test]
    fn error_message_shapes() {
        assert_eq!(PiRpcError::new("spawn").to_string(), "Pi RPC spawn failed.");
        assert_eq!(
            PiRpcError::with_detail("read", "pi process closed stdout".to_string()).to_string(),
            "Pi RPC read failed: pi process closed stdout."
        );
        assert_eq!(
            PiRpcTimeoutError {
                operation: "get_state".to_string(),
                timeout_ms: 30_000,
            }
            .to_string(),
            "Pi RPC get_state failed: timed out after 30000ms."
        );
    }

    // TS: piRecordField/piRecordString/piRecordNumber (lines 48–60).
    #[test]
    fn record_accessors() {
        let record = json!({"type": "response", "id": "t3-0", "count": 2.5, "flag": true});
        assert_eq!(pi_record_string(&record, "type"), Some("response"));
        assert_eq!(pi_record_string(&record, "missing"), None);
        assert_eq!(pi_record_number(&record, "count"), Some(2.5));
        assert_eq!(pi_record_number(&record, "flag"), None);
        assert_eq!(pi_record_field(&record, "id"), Some(&json!("t3-0")));
        assert_eq!(pi_record_field(&json!([1, 2]), "0"), None);
    }

    // TS: routeRecord resolves pending responses and queues other records
    // (lines 312–335).
    #[tokio::test]
    async fn routes_responses_to_pending_and_events() {
        let (events_tx, mut events_rx) =
            mpsc::unbounded_channel::<Result<PiRpcRecord, PiRpcError>>();
        let mut pending: PendingMap = HashMap::new();
        let (sender, receiver) = oneshot::channel();
        pending.insert("t3-0".to_string(), sender);

        let response =
            json!({"type": "response", "id": "t3-0", "success": true, "data": {"ok": 1}});
        route_record(&response, &mut pending, &events_tx);
        assert!(pending.is_empty());
        assert_eq!(receiver.await.expect("resolved"), Ok(json!({"ok": 1})));

        let (sender2, receiver2) = oneshot::channel();
        pending.insert("t3-1".to_string(), sender2);
        let failure = json!({"type": "response", "id": "t3-1", "command": "prompt", "success": false, "error": "boom"});
        route_record(&failure, &mut pending, &events_tx);
        let error = receiver2.await.expect("failed").expect_err("rpc error");
        assert_eq!(error.operation, "prompt");
        assert_eq!(error.detail.as_deref(), Some("boom"));
        assert_eq!(error.cause, Some(json!("boom")));

        // Unknown id falls through to events.
        let stray = json!({"type": "response", "id": "t3-9", "success": true, "data": 1});
        route_record(&stray, &mut pending, &events_tx);
        let queued = events_rx.recv().await.expect("event").expect("event ok");
        assert_eq!(queued.get("id"), Some(&json!("t3-9")));

        // Plain events pass through.
        let event = json!({"type": "agent_start"});
        route_record(&event, &mut pending, &events_tx);
        let queued = events_rx.recv().await.expect("event").expect("event ok");
        assert_eq!(queued.get("type"), Some(&json!("agent_start")));
    }

    // TS: terminatePiProcess consults hasExited before each signal and only
    // SIGKILLs when the group is still alive after the grace (lines 198–211).
    #[tokio::test]
    async fn terminate_consults_exit_before_signalling() {
        let signals = Arc::new(TokioMutex::new(Vec::new()));
        let captured = Arc::clone(&signals);
        let mut exited = false;
        terminate_pi_process_with(
            move |signal| {
                let captured = Arc::clone(&captured);
                futures::executor::block_on(async move {
                    captured.lock().await.push(signal);
                });
                true
            },
            || exited,
            || false,
        )
        .await;
        // Already-exited children are never signalled.
        let signals0 = signals.lock().await.clone();
        assert_eq!(signals0, vec![ProcessSignal::Term, ProcessSignal::Kill]);
        exited = true;
        let captured2 = Arc::clone(&signals);
        terminate_pi_process_with(
            move |signal| {
                let captured = Arc::clone(&captured2);
                futures::executor::block_on(async move {
                    captured.lock().await.push(signal);
                });
                true
            },
            || exited,
            || false,
        )
        .await;
        assert_eq!(signals.lock().await.len(), 2, "no extra signals after exit");
    }

    /// A Pi that neither answers nor reads stdin, so only a kill ends it.
    fn silent_pi() -> (&'static str, Vec<String>) {
        if cfg!(windows) {
            let wait = "waitfor /t 600 OrtresSilentPi".to_string();
            ("cmd", vec!["/d".to_string(), "/c".to_string(), wait])
        } else {
            ("sh", vec!["-c".to_string(), "exec sleep 600".to_string()])
        }
    }

    #[tokio::test]
    async fn dropping_a_connection_ends_its_process() {
        let (command, args) = silent_pi();
        let options = PiRpcSpawnOptions {
            command: command.to_string(),
            args,
            cwd: None,
            env: std::env::vars().collect(),
        };
        let resolve: ResolveSpawnCommandFn = Arc::new(|command, args, _| {
            Ok(ResolvedSpawnCommand {
                command,
                args,
                shell: false,
            })
        });
        let connection = make_pi_rpc_connection(&resolve, &options, host_platform())
            .await
            .expect("spawn");
        let exit_cell = Arc::clone(&connection.exit_cell);
        let exit_notify = Arc::clone(&connection.exit_notify);
        let exited = exit_notify.notified();
        tokio::pin!(exited);
        exited.as_mut().enable();
        drop(connection);
        if exit_cell.lock().await.is_none() {
            tokio::time::timeout(Duration::from_secs(60), exited)
                .await
                .expect("the process ends");
        }
    }

    async fn connect(command: &str, args: &[&str]) -> PiRpcConnection {
        let options = PiRpcSpawnOptions {
            command: command.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: None,
            env: std::env::vars().collect(),
        };
        let resolve: ResolveSpawnCommandFn = Arc::new(|command, args, _| {
            Ok(ResolvedSpawnCommand {
                command,
                args,
                shell: false,
            })
        });
        make_pi_rpc_connection(&resolve, &options, host_platform())
            .await
            .expect("spawn")
    }

    /// No test here may hang on a fake that never answers.
    const LIMIT: Duration = Duration::from_secs(60);

    async fn next_record(connection: &PiRpcConnection) -> Result<PiRpcRecord, PiRpcError> {
        tokio::time::timeout(LIMIT, async {
            connection.events_rx.lock().await.recv().await
        })
        .await
        .expect("an event in time")
        .expect("event")
    }

    #[tokio::test]
    async fn reports_a_nonzero_exit_code_instead_of_an_unexplained_stdout_close() {
        let (command, args) = if cfg!(windows) {
            let script = "process.stderr.write('API_KEY=super-secret\\n'); process.exitCode = 1;";
            ("node", ["-e", script])
        } else {
            ("sh", ["-c", "echo 'API_KEY=super-secret' >&2; exit 1"])
        };
        let connection = connect(command, &args).await;
        let error = next_record(&connection).await.expect_err("failure");
        assert_eq!(error.operation, "read");
        assert_eq!(
            error.detail.as_deref(),
            Some("pi process exited with code 1")
        );
        assert!(!format!("{error:?}").contains("super-secret"));
    }

    /// Notes SIGTERM and the end of stdin in the file it is given. It survives SIGTERM, so
    /// teardown's SIGKILL ends it; like pi, it quits once stdin ends. The read loop runs apart and
    /// ignores SIGTERM: shells differ in what an interrupted `read` answers, but not `wait`.
    #[cfg(unix)]
    const NOTING_PI: &str = r#"
exec 3<&0
trap '' TERM
( while read -r line; do :; done; echo 'stdin end' >> "$1" ) <&3 &
reader=$!
trap 'echo SIGTERM >> "$1"' TERM
printf '{"type":"ready"}\n'
while kill -0 "$reader" 2>/dev/null; do wait "$reader"; done
"#;

    /// A fake Pi in `sh`, returned once it has said it is ready.
    #[cfg(unix)]
    async fn ready_sh(script: &str, argument: &str) -> (PiRpcConnection, PiRpcRecord) {
        let connection = connect("sh", &["-c", script, "fake-pi", argument]).await;
        let ready = next_record(&connection).await.expect("record");
        assert_eq!(ready["type"], "ready");
        (connection, ready)
    }

    #[cfg(unix)]
    async fn terminate_in_time(connection: &PiRpcConnection) {
        tokio::time::timeout(LIMIT, connection.terminate())
            .await
            .expect("terminate in time");
    }

    /// A process that has ended but has not been collected yet is not running.
    #[cfg(unix)]
    fn is_running(pid: u64) -> bool {
        if std::path::Path::new("/proc/self/stat").exists() {
            return std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                let state = stat.rsplit(')').next().unwrap_or_default();
                !state.trim_start().starts_with(['Z', 'X'])
            });
        }
        let listed = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        let state = String::from_utf8_lossy(&listed.stdout);
        !state.trim().is_empty() && !state.trim().starts_with('Z')
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signals_pi_before_its_stdin_reaches_eof() {
        let folder = tempfile::tempdir().expect("folder");
        let cues = folder.path().join("cues");
        let (connection, _) = ready_sh(NOTING_PI, &cues.to_string_lossy()).await;
        terminate_in_time(&connection).await;
        let cues = std::fs::read_to_string(&cues).expect("cues");
        assert_eq!(cues.lines().collect::<Vec<_>>(), ["SIGTERM"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn returns_once_the_pi_process_group_exits_instead_of_waiting_out_the_grace() {
        let script = r#"
trap 'exit 0' TERM
printf '{"type":"ready"}\n'
while read -r line; do :; done
"#;
        let (connection, _) = ready_sh(script, "").await;
        let start = tokio::time::Instant::now();
        terminate_in_time(&connection).await;
        assert!(start.elapsed() < TERMINATION_GRACE);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signals_pi_before_its_stdin_reaches_eof_when_the_connection_is_dropped() {
        let folder = tempfile::tempdir().expect("folder");
        let cues = folder.path().join("cues");
        let (connection, _) = ready_sh(NOTING_PI, &cues.to_string_lossy()).await;
        let exit_cell = Arc::clone(&connection.exit_cell);
        let exit_notify = Arc::clone(&connection.exit_notify);
        let exited = exit_notify.notified();
        tokio::pin!(exited);
        exited.as_mut().enable();
        drop(connection);
        if exit_cell.lock().await.is_none() {
            tokio::time::timeout(LIMIT, exited)
                .await
                .expect("the process ends");
        }
        let cues = std::fs::read_to_string(&cues).expect("cues");
        assert_eq!(cues.lines().next(), Some("SIGTERM"));
    }

    /// Pi itself ends on SIGTERM; its child ignores it and must not outlive the connection.
    #[cfg(unix)]
    #[tokio::test]
    async fn kills_a_child_of_pi_that_ignores_sigterm() {
        let script = r#"
trap '' TERM
sleep 600 &
child=$!
trap - TERM
printf '{"type":"ready","child":%s}\n' "$child"
while read -r line; do :; done
"#;
        let (connection, ready) = ready_sh(script, "").await;
        let child = ready["child"].as_u64().expect("child pid");
        assert!(is_running(child));
        let start = tokio::time::Instant::now();
        terminate_in_time(&connection).await;
        assert!(start.elapsed() >= TERMINATION_GRACE);
        // SIGKILL is sent, not waited for.
        for _ in 0..250 {
            if !is_running(child) {
                break;
            }
            tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
        }
        assert!(!is_running(child), "the child of pi is still running");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_a_closed_stdout_when_a_signal_ends_pi() {
        let connection = connect("sh", &["-c", "kill -KILL $$"]).await;
        let error = next_record(&connection).await.expect_err("failure");
        assert_eq!(error.operation, "read");
        assert_eq!(error.detail.as_deref(), Some("pi process closed stdout"));
    }

    #[test]
    fn spawn_options_shape() {
        let options = PiRpcSpawnOptions {
            command: "pi".to_string(),
            args: vec!["--mode".to_string(), "rpc".to_string()],
            cwd: None,
            env: HashMap::new(),
        };
        assert_eq!(options.command, "pi");
        assert_eq!(options.args.len(), 2);
        let state = test_state();
        let _ = state;
    }
}

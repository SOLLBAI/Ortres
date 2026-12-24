#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/CursorAgentSdkProcessRunner.ts` lines 1–506 (part
//! 1): the shared types, the runner's services, `spawnWorker` up to the pipes it reads, and what
//! the worker's messages and exit do.
//!
//! `@cursor/sdk` is JavaScript, so the worker stays a Node child process. `write_frame` holds the
//! rest: the worker's requests, the sessions on it, and the `CursorAgentSdkRunner` itself. Its
//! `request` and `close` reach this part as `WorkerHooks`.

pub mod write_frame;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{BoxFuture, join_all};
use futures::stream::BoxStream;
use ortres_shared::agent_scope::AgentScopeShape;
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::node_child_process::{self, ChildCommand, ChildScope};
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::{
    CursorAgentSdkProtocolLogger, OnBackgroundShellFn, OnStartupPhaseFn, ProtocolLoggerForFn,
};
use crate::provider_cursor::server_cursor_agent_sdk::{
    CursorAgentSdkRunnerError, CursorBackgroundShellEvent, SdkErrorShape, sdk_error_reason_detailed,
};
use crate::provider_cursor::server_cursor_agent_sdk_worker_protocol::{
    CursorWorkerMessage, CursorWorkerOutcome, CursorWorkerRequestBody, CursorWorkerResponsePayload,
    SerializedBackgroundShellEvent, SerializedRunnerFailure, decode_worker_frame,
    deserialize_run_result, deserialize_worker_error,
};

pub const WORKER_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
pub const WORKER_EXIT_TIMEOUT: Duration = Duration::from_secs(2);
pub const MAX_STDERR_CHARS: usize = 8_192;

/// How long after stdout ends the pumps wait for the exit code, and after that for each other.
const EXIT_CODE_WAIT: Duration = Duration::from_millis(250);
const DRAIN_WAIT: Duration = Duration::from_millis(500);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Unregisters a process `register_process` recorded.
pub type UnregisterProcess = Box<dyn FnOnce() + Send>;
pub type RegisterProcess = Arc<dyn Fn(u32) -> Result<UnregisterProcess, Value> + Send + Sync>;

/// `CursorSdkWorkerLaunch`.
#[derive(Clone, Default)]
pub struct CursorSdkWorkerLaunch {
    pub command: String,
    pub args: Vec<String>,
    /// `None` mirrors an `undefined` variable, which the child does not get.
    pub env: Option<HashMap<String, Option<String>>>,
    pub register_process: Option<RegisterProcess>,
}

/// `RunQueueItem`: `_tag: "delta"` or `"done"`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunQueueItem {
    Delta(Value),
    Done(Result<Value, CursorAgentSdkRunnerError>),
}

/// The `waitDeferred` of a run: the first result wins.
pub type WaitDeferred = watch::Sender<Option<Result<Value, CursorAgentSdkRunnerError>>>;

fn settle(deferred: &WaitDeferred, result: Result<Value, CursorAgentSdkRunnerError>) {
    deferred.send_if_modified(|current| {
        let first = current.is_none();
        if first {
            *current = Some(result);
        }
        first
    });
}

/// `ActiveWorkerRun`.
pub struct ActiveWorkerRun {
    pub session_id: u64,
    pub queue: mpsc::UnboundedSender<RunQueueItem>,
    pub wait_deferred: WaitDeferred,
    pub on_startup_phase: Option<OnStartupPhaseFn>,
    pub done_enqueued: bool,
}

/// `toRunnerError`: a thrown value that already is a runner error keeps its `method`.
pub fn to_runner_error(method: &str, cause: &Value) -> CursorAgentSdkRunnerError {
    let text = |key: &str| cause.get(key).and_then(Value::as_str);
    if text("_tag") == Some("CursorAgentSdkRunnerError") {
        return CursorAgentSdkRunnerError::new(
            text("method").unwrap_or(method),
            text("cause").unwrap_or_default(),
        );
    }
    let reason = match text("message") {
        Some(message) => sdk_error_reason_detailed(&SdkErrorShape {
            message: Some(message.to_owned()),
            code: text("code").map(str::to_owned),
            status: cause.get("status").and_then(Value::as_i64),
            name: text("name").map(str::to_owned),
        })
        .unwrap_or_default(),
        None => cause
            .as_str()
            .map_or_else(|| cause.to_string(), str::to_owned),
    };
    CursorAgentSdkRunnerError {
        cause_value: Some(cause.clone()),
        ..CursorAgentSdkRunnerError::new(method, reason)
    }
}

/// `fromSerializedFailure`.
pub fn from_serialized_failure(failure: &SerializedRunnerFailure) -> CursorAgentSdkRunnerError {
    to_runner_error(&failure.method, &deserialize_worker_error(&failure.cause))
}

/// `workerExitError`: stderr is kept as the error's own cause, out of the failure message.
pub fn worker_exit_error(
    method: &str,
    exit_code: Option<i32>,
    stderr: &str,
) -> CursorAgentSdkRunnerError {
    let trimmed_stderr = stderr.trim();
    let code = exit_code.map_or_else(String::new, |code| format!(" (code {code})"));
    let detail = format!("Cursor SDK worker exited unexpectedly{code}.");
    let mut cause = json!({ "name": "Error", "message": detail });
    if !trimmed_stderr.is_empty() {
        cause["cause"] = json!({ "name": "Error", "message": trimmed_stderr });
    }
    to_runner_error(method, &cause)
}

/// A request waiting for its `response`.
pub struct PendingRequest {
    pub method: String,
    pub deferred: oneshot::Sender<Result<CursorWorkerResponsePayload, CursorAgentSdkRunnerError>>,
    pub on_worker_rejected: Option<Box<dyn FnOnce() + Send>>,
}

pub struct BackgroundShellSession {
    /// Replaced by a later `setBackgroundShellListener`; the drain task reads it per event.
    pub listener: Arc<Mutex<OnBackgroundShellFn>>,
    /// `None` ends the drain task.
    pub queue: mpsc::UnboundedSender<Option<CursorBackgroundShellEvent>>,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBackgroundShell {
    pub session_id: u64,
    pub id: String,
    pub pid: Option<i64>,
    pub command: String,
}

/// The mutable state of one worker. Its maps are keyed by ids that only grow, so they iterate in
/// insertion order as the TS `Map`s do.
#[derive(Default)]
pub struct WorkerState {
    pub next_request_id: u64,
    pub stderr_tail: String,
    pub closing: bool,
    /// Set once the worker is gone, with its exit code if it had one.
    pub terminated: Option<Option<i32>>,
    pub dead_teardown_scheduled: bool,
    pub pending_requests: BTreeMap<u64, PendingRequest>,
    pub active_runs: BTreeMap<u64, ActiveWorkerRun>,
    pub background_shell_sessions: BTreeMap<u64, BackgroundShellSession>,
    /// Keyed `sessionId:shellId`, in the order the shells started.
    pub active_background_shells: Vec<(String, ActiveBackgroundShell)>,
    /// The stop request in flight per `sessionId:shellId`, with the number that identifies it.
    pub pending_shell_stops: HashMap<String, (u64, JoinHandle<()>)>,
}

impl WorkerState {
    /// `hasDrainingRuns`.
    pub fn has_draining_runs(&self) -> bool {
        self.active_runs.values().any(|run| run.done_enqueued)
    }
}

pub type RequestFn = Arc<
    dyn Fn(
            Arc<SpawnedCursorWorker>,
            CursorWorkerRequestBody,
            &'static str,
        )
            -> BoxFuture<'static, Result<CursorWorkerResponsePayload, CursorAgentSdkRunnerError>>
        + Send
        + Sync,
>;
pub type CloseFn =
    Arc<dyn Fn(Arc<SpawnedCursorWorker>, bool) -> BoxFuture<'static, ()> + Send + Sync>;

/// `request` and `close` of `spawnWorker`.
#[derive(Clone)]
pub struct WorkerHooks {
    pub request: RequestFn,
    pub close: CloseFn,
}

/// What closing the worker's scope releases.
struct WorkerScope {
    child: ChildScope,
    unit: Option<String>,
    unregister: Option<UnregisterProcess>,
    pumps: Vec<AbortHandle>,
}

/// `SpawnedCursorWorker`.
pub struct SpawnedCursorWorker {
    runner: Arc<CursorAgentSdkProcessRunner>,
    hooks: WorkerHooks,
    /// Key of this worker's entry in `activeCleanups`.
    cleanup_id: u64,
    scope: Mutex<Option<WorkerScope>>,
    /// The child's stdin; holding the lock is the `writeMutex` permit.
    pub stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    pub closed: AtomicBool,
    /// `closedDone`.
    pub closed_done: watch::Sender<bool>,
    /// Routes worker-side protocol logs to the session that produced them.
    pub protocol_loggers: Mutex<HashMap<String, CursorAgentSdkProtocolLogger>>,
    pub session_protocol_loggers: Mutex<HashMap<u64, CursorAgentSdkProtocolLogger>>,
    pub state: Mutex<WorkerState>,
    shell_stop_count: AtomicU64,
}

/// `activeCleanup`.
pub type Cleanup = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub type ResolveLaunch =
    Arc<dyn Fn() -> BoxFuture<'static, Result<CursorSdkWorkerLaunch, Value>> + Send + Sync>;
pub type OnWorkerTerminated = Arc<dyn Fn(Option<i32>) + Send + Sync>;

/// The options of `makeCursorAgentSdkProcessRunner`.
#[derive(Clone)]
pub struct CursorAgentSdkProcessRunnerOptions {
    pub resolve_launch: ResolveLaunch,
    pub protocol_logger_for: ProtocolLoggerForFn,
    pub on_worker_terminated: Option<OnWorkerTerminated>,
}

/// The state `makeCursorAgentSdkProcessRunner` closes over.
pub struct CursorAgentSdkProcessRunner {
    pub options: CursorAgentSdkProcessRunnerOptions,
    agent_scope: Arc<dyn AgentScopeShape>,
    host_environment: HashMap<String, String>,
    active_cleanups: Mutex<BTreeMap<u64, Cleanup>>,
    next_cleanup_id: AtomicU64,
    /// The worker every session and text generation shares; the lock is `sharedLock`.
    shared: tokio::sync::Mutex<Option<Arc<write_frame::WorkerLease>>>,
}

/// `makeCursorAgentSdkProcessRunner`: `agentScope` and `hostEnvironment` are its services.
pub fn make_cursor_agent_sdk_process_runner(
    options: CursorAgentSdkProcessRunnerOptions,
    agent_scope: Arc<dyn AgentScopeShape>,
    host_environment: HashMap<String, String>,
) -> Arc<CursorAgentSdkProcessRunner> {
    Arc::new(CursorAgentSdkProcessRunner {
        options,
        agent_scope,
        host_environment,
        active_cleanups: Mutex::default(),
        next_cleanup_id: AtomicU64::new(0),
        shared: tokio::sync::Mutex::default(),
    })
}

impl CursorAgentSdkProcessRunner {
    /// The runner's finalizer: every worker still open is cleaned up at once.
    pub async fn finalize(&self) {
        let cleanups: Vec<Cleanup> = lock(&self.active_cleanups).values().cloned().collect();
        join_all(cleanups.iter().map(|cleanup| cleanup())).await;
    }

    fn launch_environment(&self, launch: &CursorSdkWorkerLaunch) -> Vec<(String, String)> {
        let mut env: BTreeMap<String, Option<String>> = self
            .host_environment
            .iter()
            .map(|(key, value)| (key.clone(), Some(value.clone())))
            .collect();
        env.extend(launch.env.clone().unwrap_or_default());
        env.insert("ELECTRON_RUN_AS_NODE".to_owned(), Some("1".to_owned()));
        env.into_iter()
            .filter_map(|(key, value)| Some((key, value?)))
            .collect()
    }

    /// `spawnWorker`.
    pub async fn spawn_worker(
        self: &Arc<Self>,
        hooks: WorkerHooks,
    ) -> Result<Arc<SpawnedCursorWorker>, CursorAgentSdkRunnerError> {
        let launch = (self.options.resolve_launch)()
            .await
            .map_err(|cause| to_runner_error("worker.launch", &cause))?;
        let env = self.launch_environment(&launch);
        let wrapped = self
            .agent_scope
            .wrap(
                launch.command.clone(),
                launch.args.clone(),
                "cursor-sdk".to_owned(),
                None,
                Some(env.iter().cloned().collect()),
                None,
                Some(true),
            )
            .await;

        let mut handle = node_child_process::spawn_child(&ChildCommand {
            command: wrapped.command.clone(),
            args: wrapped.args,
            env: Some(env),
            force_kill_after: Some(WORKER_EXIT_TIMEOUT),
            ..ChildCommand::default()
        })
        .map_err(|error| {
            let message = node_child_process::spawn_error_message(&wrapped.command, &error);
            to_runner_error(
                "worker.spawn",
                &json!({ "name": "Error", "message": message }),
            )
        })?;
        let mut scope = WorkerScope {
            child: handle.scope,
            unit: wrapped.unit,
            unregister: None,
            pumps: Vec::new(),
        };

        if let Some(register_process) = &launch.register_process {
            let registered = match scope.child.pid() {
                Some(pid) => register_process(pid),
                None => Err(json!("Cursor SDK worker has no process id.")),
            };
            match registered {
                Ok(unregister) => scope.unregister = Some(unregister),
                Err(cause) => {
                    self.release(scope).await;
                    return Err(to_runner_error("worker.register", &cause));
                }
            }
        }

        let stdin = scope.child.take_stdin();
        let exit_code = scope.child.exit_code();
        let cleanup_id = self.next_cleanup_id.fetch_add(1, Ordering::SeqCst);
        let worker = Arc::new(SpawnedCursorWorker {
            runner: Arc::clone(self),
            hooks,
            cleanup_id,
            scope: Mutex::new(Some(scope)),
            stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            closed: AtomicBool::new(false),
            closed_done: watch::Sender::new(false),
            protocol_loggers: Mutex::default(),
            session_protocol_loggers: Mutex::default(),
            state: Mutex::default(),
            shell_stop_count: AtomicU64::new(0),
        });
        // Until `acquire_worker` replaces it, cleaning up means closing the scope.
        let weak = Arc::downgrade(&worker);
        worker.set_active_cleanup(Arc::new(move || {
            let worker = weak.upgrade();
            Box::pin(async move {
                if let Some(worker) = worker {
                    worker.teardown_scope().await;
                }
            })
        }));
        worker.pump(
            node_child_process::chunks(handle.stdout.take()),
            node_child_process::chunks(handle.stderr.take()),
            async move { exit_code.await.ok() },
        );
        Ok(worker)
    }

    /// Closes a worker scope: its readers, its registration, then the process and its unit.
    async fn release(&self, scope: WorkerScope) {
        for pump in &scope.pumps {
            pump.abort();
        }
        if let Some(unregister) = scope.unregister {
            unregister();
        }
        scope.child.close().await;
        if let Some(unit) = scope.unit {
            self.agent_scope.stop(unit).await;
        }
    }
}

/// UTF-8 text of a byte stream, holding back a character split between two chunks.
#[derive(Default)]
struct Decoder {
    partial: Vec<u8>,
}

impl Decoder {
    fn decode(&mut self, chunk: &[u8]) -> String {
        self.partial.extend_from_slice(chunk);
        let mut text = String::new();
        loop {
            match std::str::from_utf8(&self.partial) {
                Ok(valid) => {
                    text.push_str(valid);
                    self.partial.clear();
                    return text;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    text.push_str(&String::from_utf8_lossy(&self.partial[..valid]));
                    match error.error_len() {
                        Some(length) => {
                            text.push(char::REPLACEMENT_CHARACTER);
                            self.partial.drain(..valid + length);
                        }
                        None => {
                            self.partial.drain(..valid);
                            return text;
                        }
                    }
                }
            }
        }
    }
}

/// `stderrTail`, cut to its last `MAX_STDERR_CHARS` characters.
fn append_stderr(tail: &mut String, chunk: &str) {
    tail.push_str(chunk);
    let excess = tail.chars().count().saturating_sub(MAX_STDERR_CHARS);
    if let Some((start, _)) = tail.char_indices().nth(excess) {
        tail.drain(..start);
    }
}

impl SpawnedCursorWorker {
    /// Replaces this worker's entry in `activeCleanups`.
    pub fn set_active_cleanup(&self, cleanup: Cleanup) {
        lock(&self.runner.active_cleanups).insert(self.cleanup_id, cleanup);
    }

    /// `teardownScope`.
    pub async fn teardown_scope(&self) {
        let scope = lock(&self.scope).take();
        if let Some(scope) = scope {
            self.runner.release(scope).await;
        }
        lock(&self.runner.active_cleanups).remove(&self.cleanup_id);
    }

    /// Reads the child's stderr and stdout, and fails what is pending once it is gone.
    fn pump(
        self: &Arc<Self>,
        mut stdout: BoxStream<'static, Vec<u8>>,
        mut stderr: BoxStream<'static, Vec<u8>>,
        exit_code: impl Future<Output = Option<i32>> + Send + 'static,
    ) {
        let (stderr_done, stderr_ended) = watch::channel(false);
        let (stdout_done, stdout_ended) = watch::channel(false);
        let exit_code = futures::FutureExt::shared(futures::FutureExt::boxed(exit_code));

        let worker = Arc::clone(self);
        let read_stderr = tokio::spawn(async move {
            let mut decoder = Decoder::default();
            while let Some(chunk) = stderr.next().await {
                let text = decoder.decode(&chunk);
                append_stderr(&mut lock(&worker.state).stderr_tail, &text);
            }
            stderr_done.send_replace(true);
        });

        let worker = Arc::clone(self);
        let exit = exit_code.clone();
        let mut stderr_end = stderr_ended.clone();
        let read_stdout = tokio::spawn(async move {
            let mut decoder = Decoder::default();
            let mut buffered = String::new();
            while let Some(chunk) = stdout.next().await {
                buffered.push_str(&decoder.decode(&chunk));
                while let Some(end) = buffered.find('\n') {
                    let line: String = buffered.drain(..=end).collect();
                    worker
                        .handle_line(line.trim_end_matches(['\r', '\n']))
                        .await;
                }
            }
            if !buffered.is_empty() {
                worker.handle_line(buffered.trim_end_matches('\r')).await;
            }
            stdout_done.send_replace(true);
            if lock(&worker.state).terminated.is_some() {
                return;
            }
            let code = tokio::time::timeout(EXIT_CODE_WAIT, exit)
                .await
                .ok()
                .flatten();
            let _ = tokio::time::timeout(DRAIN_WAIT, stderr_end.wait_for(|done| *done)).await;
            worker.fail_all_pending(code, false);
        });

        let worker = Arc::clone(self);
        let mut stdout_end = stdout_ended;
        let mut stderr_end = stderr_ended;
        let watch_exit = tokio::spawn(async move {
            let code = exit_code.await;
            // Drain buffered stdout replies and stderr tail before failing remaining requests.
            let _ = tokio::time::timeout(DRAIN_WAIT, async {
                let _ = stdout_end.wait_for(|done| *done).await;
                let _ = stderr_end.wait_for(|done| *done).await;
            })
            .await;
            worker.fail_all_pending(code, false);
        });

        if let Some(scope) = lock(&self.scope).as_mut() {
            scope.pumps = [read_stderr, read_stdout, watch_exit]
                .iter()
                .map(JoinHandle::abort_handle)
                .collect();
        }
    }

    /// `failAllPending`.
    pub fn fail_all_pending(self: &Arc<Self>, exit_code: Option<i32>, force_active_runs: bool) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let was_terminated = state.terminated.is_some();
        if !was_terminated {
            state.terminated = Some(exit_code);
        }
        for entry in std::mem::take(&mut state.pending_requests).into_values() {
            let error = worker_exit_error(&entry.method, exit_code, &state.stderr_tail);
            let _ = entry.deferred.send(Err(error));
        }
        for run in state.active_runs.values_mut() {
            let error = worker_exit_error("run.wait", exit_code, &state.stderr_tail);
            if !run.done_enqueued {
                run.done_enqueued = true;
                let _ = run.queue.send(RunQueueItem::Done(Err(error.clone())));
                settle(&run.wait_deferred, Err(error));
            } else if force_active_runs {
                // Forced teardown interrupts the FIFO consumer, so settle waiters directly.
                settle(&run.wait_deferred, Err(error));
            }
        }
        // Background shells live in the worker's process tree, so a dead worker ends them too.
        for (_, shell) in std::mem::take(&mut state.active_background_shells) {
            if let Some(session) = state.background_shell_sessions.get(&shell.session_id)
                && !session.closed
            {
                let _ = session.queue.send(Some(CursorBackgroundShellEvent::Ended {
                    id: shell.id,
                    pid: shell.pid,
                    command: shell.command,
                    stopped: true,
                    exit_code: None,
                    output_path: None,
                }));
            }
        }
        for session in state.background_shell_sessions.values_mut() {
            if !session.closed {
                session.closed = true;
                let _ = session.queue.send(None);
            }
        }
        let reap =
            !force_active_runs && !state.dead_teardown_scheduled && !state.has_draining_runs();
        if reap {
            state.dead_teardown_scheduled = true;
        }
        drop(guard);
        if !was_terminated && let Some(notify) = &self.runner.options.on_worker_terminated {
            notify(exit_code);
        }
        if reap {
            // Reap the dead worker's scope immediately instead of waiting for old sessions to idle out.
            tokio::spawn((self.hooks.close)(Arc::clone(self), false));
        }
    }

    /// `handleLine`: one line of the worker's stdout.
    pub async fn handle_line(self: &Arc<Self>, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let Some(message) = decode_worker_frame(line)
            .ok()
            .and_then(|frame| CursorWorkerMessage::deserialize(frame).ok())
        else {
            return;
        };
        match message {
            CursorWorkerMessage::Response { id, outcome } => {
                let Some(entry) = lock(&self.state).pending_requests.remove(&id) else {
                    return;
                };
                let result = match outcome {
                    CursorWorkerOutcome::Ok(result) => Ok(result),
                    CursorWorkerOutcome::Err(failure) => {
                        if let Some(on_worker_rejected) = entry.on_worker_rejected {
                            on_worker_rejected();
                        }
                        Err(from_serialized_failure(&failure))
                    }
                };
                let _ = entry.deferred.send(result);
            }
            CursorWorkerMessage::Delta { send_id, update } => {
                if let Some(run) = lock(&self.state).active_runs.get(&send_id)
                    && !run.done_enqueued
                {
                    let _ = run.queue.send(RunQueueItem::Delta(update));
                }
            }
            CursorWorkerMessage::StartupPhase { send_id, phase } => {
                let on_startup_phase = lock(&self.state)
                    .active_runs
                    .get(&send_id)
                    .and_then(|run| run.on_startup_phase.clone());
                if let Some(on_startup_phase) = on_startup_phase {
                    on_startup_phase(phase).await;
                }
            }
            CursorWorkerMessage::RunDone { send_id, outcome } => {
                if let Some(run) = lock(&self.state).active_runs.get_mut(&send_id)
                    && !run.done_enqueued
                {
                    run.done_enqueued = true;
                    let result = match outcome {
                        CursorWorkerOutcome::Ok(result) => {
                            deserialize_run_result(&result).map_err(|error| {
                                to_runner_error("run.wait", &json!(error.to_string()))
                            })
                        }
                        CursorWorkerOutcome::Err(failure) => Err(from_serialized_failure(&failure)),
                    };
                    let _ = run.queue.send(RunQueueItem::Done(result));
                }
            }
            CursorWorkerMessage::ProtocolLog {
                provider_session_id,
                session_id,
                event,
            } => {
                let logger = session_id
                    .and_then(|id| lock(&self.session_protocol_loggers).get(&id).cloned())
                    .or_else(|| {
                        lock(&self.protocol_loggers)
                            .get(&provider_session_id)
                            .cloned()
                    });
                if let Some(logger) = logger {
                    logger(event).await;
                }
            }
            CursorWorkerMessage::BackgroundShell { session_id, event } => {
                self.handle_background_shell(session_id, event);
            }
        }
    }

    fn handle_background_shell(
        self: &Arc<Self>,
        session_id: u64,
        event: SerializedBackgroundShellEvent,
    ) {
        let mut state = lock(&self.state);
        let Some(queue) = state
            .background_shell_sessions
            .get(&session_id)
            .filter(|session| !session.closed)
            .map(|session| session.queue.clone())
        else {
            return;
        };
        let event = match event {
            SerializedBackgroundShellEvent::Started { id, pid, command } => {
                let key = format!("{session_id}:{id}");
                let shell = ActiveBackgroundShell {
                    session_id,
                    id: id.clone(),
                    pid,
                    command: command.clone(),
                };
                let shells = &mut state.active_background_shells;
                match shells.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, known)) => *known = shell,
                    None => shells.push((key.clone(), shell)),
                }
                CursorBackgroundShellEvent::Started {
                    stop: self.stop_background_shell(key, session_id, id.clone()),
                    id,
                    pid,
                    command,
                }
            }
            SerializedBackgroundShellEvent::Ended {
                id,
                pid,
                command,
                stopped,
                exit_code,
                output_path,
            } => {
                let key = format!("{session_id}:{id}");
                state
                    .active_background_shells
                    .retain(|(known, _)| *known != key);
                CursorBackgroundShellEvent::Ended {
                    id,
                    pid,
                    command,
                    stopped,
                    exit_code,
                    output_path,
                }
            }
        };
        let _ = queue.send(Some(event));
    }

    /// The `stop` of a `started` event: asks the worker in the background, and keeps the task in
    /// `pendingShellStops` until it settles.
    fn stop_background_shell(
        self: &Arc<Self>,
        key: String,
        session_id: u64,
        shell_id: String,
    ) -> Arc<dyn Fn() + Send + Sync> {
        let worker: Weak<Self> = Arc::downgrade(self);
        let runtime = tokio::runtime::Handle::current();
        Arc::new(move || {
            let Some(worker) = worker.upgrade() else {
                return;
            };
            let number = worker.shell_stop_count.fetch_add(1, Ordering::SeqCst);
            let request = (worker.hooks.request)(
                Arc::clone(&worker),
                CursorWorkerRequestBody::StopBackgroundShell {
                    session_id,
                    shell_id: shell_id.clone(),
                },
                "shell.stop",
            );
            // Held across the spawn, so the task cannot look for itself before it is listed.
            let mut state = lock(&worker.state);
            let task = {
                let worker = Arc::clone(&worker);
                let key = key.clone();
                runtime.spawn(async move {
                    let _ = request.await;
                    let stops = &mut lock(&worker.state).pending_shell_stops;
                    if stops.get(&key).is_some_and(|(listed, _)| *listed == number) {
                        stops.remove(&key);
                    }
                })
            };
            state
                .pending_shell_stops
                .insert(key.clone(), (number, task));
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use futures::FutureExt as _;
    use ortres_shared::agent_scope::AgentScope;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_cursor::server_cursor_agent_sdk::cursor_sdk_failure_message;

    type Closes = mpsc::UnboundedReceiver<bool>;
    type Requests = mpsc::UnboundedReceiver<(CursorWorkerRequestBody, &'static str)>;

    fn hooks() -> (WorkerHooks, Closes, Requests) {
        let (closes, closed) = mpsc::unbounded_channel();
        let (requests, requested) = mpsc::unbounded_channel();
        let hooks = WorkerHooks {
            request: Arc::new(move |_worker, body, method| {
                requests.send((body, method)).unwrap();
                async { Ok(Value::Null) }.boxed()
            }),
            close: Arc::new(move |worker, graceful| {
                let closes = closes.clone();
                async move {
                    worker.teardown_scope().await;
                    let _ = closes.send(graceful);
                }
                .boxed()
            }),
        };
        (hooks, closed, requested)
    }

    fn runner(
        launch: Result<CursorSdkWorkerLaunch, Value>,
        on_worker_terminated: Option<OnWorkerTerminated>,
    ) -> Arc<CursorAgentSdkProcessRunner> {
        make_cursor_agent_sdk_process_runner(
            CursorAgentSdkProcessRunnerOptions {
                resolve_launch: Arc::new(move || {
                    let launch = launch.clone();
                    async move { launch }.boxed()
                }),
                protocol_logger_for: Arc::new(|_input| None),
                on_worker_terminated,
            },
            Arc::new(AgentScope),
            std::env::vars().collect(),
        )
    }

    fn shell(script_unix: &str, script_windows: &str) -> CursorSdkWorkerLaunch {
        let (command, args) = if cfg!(windows) {
            ("cmd", ["/d", "/c", script_windows])
        } else {
            ("sh", ["-c", script_unix, ""])
        };
        let args = args
            .into_iter()
            .filter(|arg| !arg.is_empty())
            .map(str::to_owned)
            .collect();
        CursorSdkWorkerLaunch {
            command: command.to_owned(),
            args,
            ..CursorSdkWorkerLaunch::default()
        }
    }

    /// A worker with no child: lines are handed to it directly.
    fn detached(
        hooks: WorkerHooks,
        on_worker_terminated: Option<OnWorkerTerminated>,
    ) -> Arc<SpawnedCursorWorker> {
        Arc::new(SpawnedCursorWorker {
            runner: runner(Ok(CursorSdkWorkerLaunch::default()), on_worker_terminated),
            hooks,
            cleanup_id: 0,
            scope: Mutex::new(None),
            stdin: Arc::new(tokio::sync::Mutex::new(None)),
            closed: AtomicBool::new(false),
            closed_done: watch::Sender::new(false),
            protocol_loggers: Mutex::default(),
            session_protocol_loggers: Mutex::default(),
            state: Mutex::default(),
            shell_stop_count: AtomicU64::new(0),
        })
    }

    type Run = (
        mpsc::UnboundedReceiver<RunQueueItem>,
        watch::Receiver<Option<Result<Value, CursorAgentSdkRunnerError>>>,
    );

    fn add_run(worker: &SpawnedCursorWorker, send_id: u64, phases: Arc<Mutex<Vec<String>>>) -> Run {
        let (queue, items) = mpsc::unbounded_channel();
        let wait_deferred = WaitDeferred::new(None);
        let waited = wait_deferred.subscribe();
        lock(&worker.state).active_runs.insert(
            send_id,
            ActiveWorkerRun {
                session_id: 1,
                queue,
                wait_deferred,
                on_startup_phase: Some(Arc::new(move |phase| {
                    lock(&phases).push(phase);
                    async {}.boxed()
                })),
                done_enqueued: false,
            },
        );
        (items, waited)
    }

    fn add_request(
        worker: &SpawnedCursorWorker,
        id: u64,
        method: &str,
        rejected: Arc<AtomicUsize>,
    ) -> oneshot::Receiver<Result<Value, CursorAgentSdkRunnerError>> {
        let (deferred, response) = oneshot::channel();
        lock(&worker.state).pending_requests.insert(
            id,
            PendingRequest {
                method: method.to_owned(),
                deferred,
                on_worker_rejected: Some(Box::new(move || {
                    rejected.fetch_add(1, Ordering::SeqCst);
                })),
            },
        );
        response
    }

    #[tokio::test]
    async fn responses_settle_requests_and_keep_the_sdk_error_classification() {
        let (hooks, _closed, _requests) = hooks();
        let worker = detached(hooks, None);
        let rejected = Arc::new(AtomicUsize::new(0));
        let ok = add_request(&worker, 1, "agent.create", rejected.clone());
        let failed = add_request(&worker, 2, "agent.create", rejected.clone());
        worker
            .handle_line("non-json noise that must be ignored")
            .await;
        worker
            .handle_line(
                r#"{"type":"response","id":1,"ok":true,"result":{"agentId":"agent-worker-1"}}"#,
            )
            .await;
        worker
            .handle_line(r#"{"type":"response","id":2,"ok":false,"error":{"method":"agent.create","cause":{"name":"ConfigurationError","message":"Cannot use this model: bad-model","sdkErrorKind":"ConfigurationError"}}}"#)
            .await;
        assert_eq!(
            ok.await.unwrap(),
            Ok(json!({ "agentId": "agent-worker-1" }))
        );
        let error = failed.await.unwrap().unwrap_err();
        assert_eq!(error.method, "agent.create");
        assert!(error.cause.starts_with("Cannot use this model:"));
        let cause = error.cause_value.unwrap();
        assert_eq!(cause["name"], "ConfigurationError");
        assert_eq!(rejected.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_run_gets_its_startup_phases_deltas_and_first_done_in_order() {
        let (hooks, _closed, _requests) = hooks();
        let worker = detached(hooks, None);
        let phases = Arc::new(Mutex::new(Vec::new()));
        let (mut items, _waited) = add_run(&worker, 7, phases.clone());
        for line in [
            r#"{"type":"startupPhase","sendId":7,"phase":"plugins"}"#,
            r#"{"type":"delta","sendId":7,"update":{"text":"early-"}}"#,
            r#"{"type":"runDone","sendId":7,"ok":true,"result":{"status":"finished"}}"#,
            r#"{"type":"delta","sendId":7,"update":{"text":"after"}}"#,
            r#"{"type":"runDone","sendId":7,"ok":true,"result":{"status":"cancelled"}}"#,
        ] {
            worker.handle_line(line).await;
        }
        assert_eq!(*lock(&phases), ["plugins"]);
        assert_eq!(
            items.try_recv().unwrap(),
            RunQueueItem::Delta(json!({ "text": "early-" }))
        );
        assert_eq!(
            items.try_recv().unwrap(),
            RunQueueItem::Done(Ok(json!({ "status": "finished" })))
        );
        assert!(items.try_recv().is_err());
    }

    #[tokio::test]
    async fn protocol_logs_go_to_the_session_logger_before_the_provider_session_one() {
        let (hooks, _closed, _requests) = hooks();
        let worker = detached(hooks, None);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let logger = |name: &'static str| -> CursorAgentSdkProtocolLogger {
            let seen = seen.clone();
            Arc::new(move |event: Value| {
                lock(&seen).push((name, event));
                async {}.boxed()
            })
        };
        lock(&worker.protocol_loggers).insert("provider".to_owned(), logger("provider"));
        lock(&worker.session_protocol_loggers).insert(3, logger("session"));
        for session in [r#","sessionId":3"#, r#","sessionId":4"#, ""] {
            let line = format!(
                r#"{{"type":"protocolLog","providerSessionId":"provider"{session},"event":1}}"#
            );
            worker.handle_line(&line).await;
        }
        let names: Vec<&str> = lock(&seen).iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["session", "provider", "provider"]);
    }

    #[tokio::test]
    async fn a_dead_worker_fails_what_is_pending_with_its_code_and_stderr() {
        let (hooks, mut closed, _requests) = hooks();
        let terminated = Arc::new(Mutex::new(Vec::new()));
        let notify: OnWorkerTerminated = {
            let terminated = terminated.clone();
            Arc::new(move |code| lock(&terminated).push(code))
        };
        let worker = detached(hooks, Some(notify));
        let pending = add_request(&worker, 1, "agent.send", Arc::default());
        let (mut items, waited) = add_run(&worker, 2, Arc::default());
        lock(&worker.state).stderr_tail = "fatal worker boom\n".to_owned();
        worker.fail_all_pending(Some(17), false);
        worker.fail_all_pending(None, false);

        let error = pending.await.unwrap().unwrap_err();
        assert_eq!(error.method, "agent.send");
        let run_error = waited.borrow().clone().unwrap().unwrap_err();
        let message = cursor_sdk_failure_message(&run_error);
        assert!(message.contains("code 17"), "{message}");
        assert!(!message.contains("fatal worker boom"), "{message}");
        assert_eq!(
            run_error.cause_value.as_ref().unwrap()["cause"]["message"],
            "fatal worker boom"
        );
        assert_eq!(
            items.try_recv().unwrap(),
            RunQueueItem::Done(Err(run_error))
        );
        assert_eq!(*lock(&terminated), [Some(17)]);
        // The run is still draining, so nothing reaps the scope yet.
        assert!(closed.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_already_received_run_done_survives_the_worker_exit_until_forced() {
        let (hooks, _closed, _requests) = hooks();
        let worker = detached(hooks, None);
        let (_items, waited) = add_run(&worker, 2, Arc::default());
        worker
            .handle_line(r#"{"type":"runDone","sendId":2,"ok":true,"result":{}}"#)
            .await;
        worker.fail_all_pending(Some(0), false);
        assert_eq!(*waited.borrow(), None);
        worker.fail_all_pending(Some(0), true);
        assert!(waited.borrow().as_ref().is_some_and(Result::is_err));
    }

    #[tokio::test]
    async fn background_shells_are_forwarded_stopped_and_ended_with_the_worker() {
        let (hooks, mut closed, mut requests) = hooks();
        let worker = detached(hooks, None);
        let (queue, mut events) = mpsc::unbounded_channel();
        lock(&worker.state).background_shell_sessions.insert(
            1,
            BackgroundShellSession {
                listener: Arc::new(Mutex::new(Arc::new(|_event| async {}.boxed()))),
                queue,
                closed: false,
            },
        );
        for (id, pid, command) in [("sh-1", 4101, "sleep 60"), ("sh-2", 4102, "tail -f")] {
            let line = json!({
                "type": "backgroundShell",
                "sessionId": 1,
                "event": { "type": "started", "id": id, "pid": pid, "command": command },
            });
            worker.handle_line(&line.to_string()).await;
        }
        let Some(Some(CursorBackgroundShellEvent::Started { id, stop, .. })) = events.recv().await
        else {
            panic!("expected a started shell");
        };
        assert_eq!(id, "sh-1");
        stop();
        let (body, method) = requests.recv().await.unwrap();
        assert_eq!(method, "shell.stop");
        assert_eq!(
            body,
            CursorWorkerRequestBody::StopBackgroundShell {
                session_id: 1,
                shell_id: "sh-1".to_owned()
            }
        );
        worker
            .handle_line(r#"{"type":"backgroundShell","sessionId":1,"event":{"type":"ended","id":"sh-1","pid":4101,"command":"sleep 60","stopped":true}}"#)
            .await;
        worker.fail_all_pending(Some(19), false);

        assert!(matches!(
            events.recv().await,
            Some(Some(CursorBackgroundShellEvent::Started { id, .. })) if id == "sh-2"
        ));
        for expected in ["sh-1", "sh-2"] {
            assert!(matches!(
                events.recv().await,
                Some(Some(CursorBackgroundShellEvent::Ended { id, stopped: true, exit_code: None, .. }))
                    if id == expected
            ));
        }
        assert!(matches!(events.recv().await, Some(None)));
        // Nothing was draining, so the dead worker's scope is reaped at once.
        assert_eq!(closed.recv().await, Some(false));
    }

    #[tokio::test]
    async fn the_pipes_are_split_into_lines_and_the_stderr_tail_is_kept() {
        let (hooks, mut closed, _requests) = hooks();
        let worker = detached(hooks, None);
        let response = add_request(&worker, 1, "agent.create", Arc::default());
        let orphan = add_request(&worker, 2, "agent.send", Arc::default());
        let line = "{\"type\":\"response\",\"id\":1,\"ok\":true,\"result\":\"é\"}\r\n".as_bytes();
        // Split inside the two bytes of "é".
        let middle = line.iter().position(|byte| *byte >= 0x80).unwrap() + 1;
        let stdout = vec![line[..middle].to_vec(), line[middle..].to_vec()];
        let stderr = vec![vec![b'a'; MAX_STDERR_CHARS], b"boom".to_vec()];
        worker.pump(
            futures::stream::iter(stdout).boxed(),
            futures::stream::iter(stderr).boxed(),
            async { Some(17) },
        );
        assert_eq!(response.await.unwrap(), Ok(json!("é")));
        let error = orphan.await.unwrap().unwrap_err();
        assert!(error.cause.contains("code 17"), "{}", error.cause);
        assert_eq!(closed.recv().await, Some(false));
        let tail = lock(&worker.state).stderr_tail.clone();
        assert_eq!(tail.chars().count(), MAX_STDERR_CHARS);
        assert!(tail.ends_with("aboom"));
    }

    #[tokio::test]
    async fn a_spawned_worker_is_registered_and_released_when_it_exits() {
        let (hooks, mut closed, _requests) = hooks();
        let registered = Arc::new(Mutex::new(Vec::new()));
        let unregistered = Arc::new(AtomicUsize::new(0));
        let mut launch = shell(
            "read -r _; echo \"$ELECTRON_RUN_AS_NODE-$FAKE\" >&2; exit 17",
            "set /p _=& echo %ELECTRON_RUN_AS_NODE%-%FAKE% 1>&2& exit 17",
        );
        launch.env = Some(HashMap::from([(
            "FAKE".to_owned(),
            Some("mode".to_owned()),
        )]));
        launch.register_process = Some({
            let registered = registered.clone();
            let unregistered = unregistered.clone();
            Arc::new(move |pid| {
                lock(&registered).push(pid);
                let unregistered = unregistered.clone();
                Ok(Box::new(move || {
                    unregistered.fetch_add(1, Ordering::SeqCst);
                }) as UnregisterProcess)
            })
        });
        let runner = runner(Ok(launch), None);
        let worker = runner.spawn_worker(hooks).await.unwrap();
        assert_eq!(lock(&registered).len(), 1);
        let pending = add_request(&worker, 1, "agent.create", Arc::default());
        // The child waits for this line, so the request is listed before it exits.
        {
            use tokio::io::AsyncWriteExt as _;
            let mut stdin = worker.stdin.lock().await;
            stdin.as_mut().unwrap().write_all(b"go\n").await.unwrap();
        }
        let error = pending.await.unwrap().unwrap_err();
        assert!(error.cause.contains("code 17"), "{}", error.cause);
        assert_eq!(error.cause_value.unwrap()["cause"]["message"], "1-mode");
        assert_eq!(closed.recv().await, Some(false));
        assert_eq!(unregistered.load(Ordering::SeqCst), 1);
        assert!(lock(&runner.active_cleanups).is_empty());
    }

    #[tokio::test]
    async fn the_finalizer_closes_a_worker_that_is_still_running() {
        let (hooks, _closed, _requests) = hooks();
        let launch = shell("read -r _", "set /p _=");
        let runner = runner(Ok(launch), None);
        let worker = runner.spawn_worker(hooks).await.unwrap();
        runner.finalize().await;
        assert!(lock(&worker.scope).is_none());
        assert!(lock(&runner.active_cleanups).is_empty());
    }

    #[tokio::test]
    async fn a_worker_that_cannot_start_names_the_step_that_failed() {
        let failed = |launch| async {
            let (hooks, _closed, _requests) = hooks();
            let runner = runner(launch, None);
            let error = runner.spawn_worker(hooks).await.err().unwrap();
            assert!(lock(&runner.active_cleanups).is_empty());
            error.method
        };
        assert_eq!(failed(Err(json!("no launch"))).await, "worker.launch");
        let missing = CursorSdkWorkerLaunch {
            command: "ortres-no-such-program".to_owned(),
            ..CursorSdkWorkerLaunch::default()
        };
        assert_eq!(failed(Ok(missing)).await, "worker.spawn");
        let mut refused = shell("read -r _", "set /p _=");
        refused.register_process = Some(Arc::new(|_pid| Err(json!("refused"))));
        assert_eq!(failed(Ok(refused)).await, "worker.register");
    }

    #[test]
    fn a_runner_error_keeps_its_method_when_it_is_wrapped_again() {
        let wrapped = to_runner_error(
            "worker.launch",
            &json!({ "_tag": "CursorAgentSdkRunnerError", "method": "agent.open", "cause": "x" }),
        );
        assert_eq!(wrapped, CursorAgentSdkRunnerError::new("agent.open", "x"));
    }
}

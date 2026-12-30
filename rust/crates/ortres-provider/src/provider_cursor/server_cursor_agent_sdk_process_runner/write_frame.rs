#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/CursorAgentSdkProcessRunner.ts` lines 507–1188:
//! the worker's requests and shutdown, the lease every session shares, and the runner's sessions,
//! runs and text generation.
//!
//! Dropping a call's future interrupts it. The finalizers TypeScript then runs go on in a task of
//! their own, so a dropped caller cannot stop them halfway.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, join_all};
use ortres_shared::agent_scope::AgentScopeShape;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use super::{
    ActiveWorkerRun, BackgroundShellSession, CursorAgentSdkProcessRunner,
    CursorAgentSdkProcessRunnerOptions, PendingRequest, ResolveLaunch, RunQueueItem,
    SpawnedCursorWorker, WORKER_CLOSE_TIMEOUT, WORKER_EXIT_TIMEOUT, WaitDeferred, WorkerHooks,
    lock, make_cursor_agent_sdk_process_runner, settle, to_runner_error, worker_exit_error,
};
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::{
    CursorAgentSdkProtocolLogger, CursorAgentSdkSendCallbacks, EventNdjsonWriteFn,
    OnBackgroundShellFn, OnStartupPhaseFn, SendOnDeltaFn, logged_cursor_agent_options,
    logged_cursor_send_options, make_cursor_agent_sdk_protocol_logger,
};
use crate::provider_cursor::server_cursor_agent_sdk::{
    CursorAgentSdkOpenInput, CursorAgentSdkRun, CursorAgentSdkRunner, CursorAgentSdkRunnerError,
    CursorAgentSdkSendInput, CursorAgentSdkSession, CursorAgentSdkTextGenerateInput,
    CursorContextUsage, CursorSdkCall,
};
use crate::provider_cursor::server_cursor_agent_sdk_worker_protocol::{
    CursorWorkerRequest, CursorWorkerRequestBody, CursorWorkerResponsePayload,
    deserialize_run_result, encode_worker_frame,
};

type RunnerResult<T> = Result<T, CursorAgentSdkRunnerError>;
type Callback = Box<dyn FnOnce() + Send>;

/// The `callbacks` of `requestWithId`.
#[derive(Default)]
pub struct RequestCallbacks {
    pub on_transmitting: Option<Callback>,
    pub on_worker_rejected: Option<Callback>,
}

/// Runs to the end even when the caller is dropped.
async fn uninterrupted(work: impl Future<Output = ()> + Send + 'static) {
    let _ = tokio::spawn(work).await;
}

/// Runs what its owner leaves behind when it is dropped before `disarm`.
struct OnInterrupt(Option<Callback>);

impl OnInterrupt {
    fn new(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(cleanup)))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for OnInterrupt {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

/// A flag set by one of a request's callbacks.
fn flag_setter(flag: &Arc<AtomicBool>) -> Option<Callback> {
    let flag = Arc::clone(flag);
    Some(Box::new(move || flag.store(true, Ordering::SeqCst)))
}

fn worker_hooks() -> WorkerHooks {
    WorkerHooks {
        request: Arc::new(|worker, body, method| {
            async move { worker.request(body, method).await }.boxed()
        }),
        close: Arc::new(|worker, graceful| async move { worker.close(graceful).await }.boxed()),
    }
}

impl SpawnedCursorWorker {
    /// `writeFrame`.
    async fn write_frame(
        &self,
        frame: &CursorWorkerRequest,
        method: &str,
        on_transmitting: Option<Callback>,
    ) -> RunnerResult<()> {
        let failed = |message: String| {
            to_runner_error(method, &json!({ "name": "Error", "message": message }))
        };
        let line = encode_worker_frame(frame).map_err(|error| failed(error.to_string()))?;
        let mut stdin = Arc::clone(&self.stdin).lock_owned().await;
        {
            let state = lock(&self.state);
            if let Some(exit_code) = state.terminated {
                return Err(worker_exit_error(method, exit_code, &state.stderr_tail));
            }
        }
        if let Some(on_transmitting) = on_transmitting {
            on_transmitting();
        }
        // In a task of its own: a frame cut off halfway would corrupt the next one.
        let written = tokio::spawn(async move {
            let stdin = stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        });
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(failed(error.to_string())),
            Err(error) => Err(failed(error.to_string())),
        }
    }

    /// `requestWithId`.
    pub async fn request_with_id(
        self: &Arc<Self>,
        id: u64,
        body: CursorWorkerRequestBody,
        method: &str,
        callbacks: RequestCallbacks,
    ) -> RunnerResult<CursorWorkerResponsePayload> {
        let (deferred, response) = oneshot::channel();
        {
            let mut state = lock(&self.state);
            if let Some(exit_code) = state.terminated {
                return Err(worker_exit_error(method, exit_code, &state.stderr_tail));
            }
            state.pending_requests.insert(
                id,
                PendingRequest {
                    method: method.to_owned(),
                    deferred,
                    on_worker_rejected: callbacks.on_worker_rejected,
                },
            );
        }
        // A failure to write and an interruption both leave the request behind.
        let worker = Arc::clone(self);
        let _forget = OnInterrupt::new(move || {
            lock(&worker.state).pending_requests.remove(&id);
        });
        let frame = CursorWorkerRequest { id, body };
        self.write_frame(&frame, method, callbacks.on_transmitting)
            .await?;
        response.await.unwrap_or_else(|_| {
            let state = lock(&self.state);
            let exit_code = state.terminated.flatten();
            Err(worker_exit_error(method, exit_code, &state.stderr_tail))
        })
    }

    /// `nextId`.
    pub fn next_id(&self) -> u64 {
        let mut state = lock(&self.state);
        state.next_request_id += 1;
        state.next_request_id
    }

    /// `request`.
    pub async fn request(
        self: &Arc<Self>,
        body: CursorWorkerRequestBody,
        method: &str,
    ) -> RunnerResult<CursorWorkerResponsePayload> {
        let id = self.next_id();
        self.request_with_id(id, body, method, RequestCallbacks::default())
            .await
    }

    /// `close`.
    pub async fn close(self: &Arc<Self>, graceful: bool) {
        lock(&self.state).closing = true;
        let mut closed_done = self.closed_done.subscribe();
        if !self.closed.swap(true, Ordering::SeqCst) {
            let worker = Arc::clone(self);
            tokio::spawn(async move {
                if graceful && lock(&worker.state).terminated.is_none() {
                    worker.shut_down().await;
                }
                let exit_code = lock(&worker.state).terminated.flatten();
                worker.fail_all_pending(exit_code, true);
                worker.teardown_scope().await;
                worker.closed_done.send_replace(true);
            });
        }
        let _ = closed_done.wait_for(|done| *done).await;
    }

    /// `gracefulShutdown`.
    async fn shut_down(self: &Arc<Self>) {
        let asked = self.request(CursorWorkerRequestBody::Close, "agent.close");
        let _ = timeout(WORKER_CLOSE_TIMEOUT, asked).await;
        let exit_code = lock(&self.scope)
            .as_ref()
            .map(|scope| scope.child.exit_code());
        if let Some(exit_code) = exit_code {
            let _ = timeout(WORKER_EXIT_TIMEOUT, exit_code).await;
        }
    }

    /// `registerRun`: the run's queue, and the `waitDeferred` its reader settles.
    pub fn register_run(
        &self,
        session_id: u64,
        send_id: u64,
        on_startup_phase: Option<OnStartupPhaseFn>,
    ) -> (mpsc::UnboundedReceiver<RunQueueItem>, WaitDeferred) {
        let (queue, items) = mpsc::unbounded_channel();
        let wait_deferred = WaitDeferred::new(None);
        lock(&self.state).active_runs.insert(
            send_id,
            ActiveWorkerRun {
                session_id,
                queue,
                wait_deferred: wait_deferred.clone(),
                on_startup_phase,
                done_enqueued: false,
            },
        );
        (items, wait_deferred)
    }

    /// `unregisterRun`.
    pub fn unregister_run(self: &Arc<Self>, send_id: u64) {
        let mut state = lock(&self.state);
        state.active_runs.remove(&send_id);
        if state.terminated.is_none() || state.dead_teardown_scheduled || state.has_draining_runs()
        {
            return;
        }
        state.dead_teardown_scheduled = true;
        drop(state);
        let worker = Arc::clone(self);
        // Without a runtime the worker's own tasks are gone as well.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { worker.close(false).await });
        }
    }

    /// `failSessionRuns`: settles only runs belonging to a closed session without disturbing
    /// peers.
    pub fn fail_session_runs(&self, session_id: u64) {
        let error = to_runner_error(
            "run.wait",
            &json!({ "name": "Error", "message": "Cursor SDK session was closed." }),
        );
        for run in lock(&self.state).active_runs.values_mut() {
            if run.session_id == session_id && !run.done_enqueued {
                run.done_enqueued = true;
                let _ = run.queue.send(RunQueueItem::Done(Err(error.clone())));
                settle(&run.wait_deferred, Err(error.clone()));
            }
        }
    }

    /// `setBackgroundShellListener`.
    pub fn set_background_shell_listener(&self, session_id: u64, listener: OnBackgroundShellFn) {
        let mut state = lock(&self.state);
        if let Some(existing) = state.background_shell_sessions.get(&session_id)
            && !existing.closed
        {
            *lock(&existing.listener) = listener;
            return;
        }
        let (queue, mut events) = mpsc::unbounded_channel();
        let listener = Arc::new(Mutex::new(listener));
        state.background_shell_sessions.insert(
            session_id,
            BackgroundShellSession {
                listener: Arc::clone(&listener),
                queue,
                closed: false,
            },
        );
        // Outside the worker's scope, so synthesized ended events finish draining when the worker
        // crashes.
        tokio::spawn(async move {
            while let Some(Some(event)) = events.recv().await {
                let deliver = Arc::clone(&*lock(&listener));
                deliver(event).await;
            }
        });
    }

    /// `drainBackgroundShellStops`.
    pub async fn drain_background_shell_stops(&self, session_id: u64) {
        let prefix = format!("{session_id}:");
        let stops: Vec<_> = lock(&self.state)
            .pending_shell_stops
            .extract_if(|key, _| key.starts_with(&prefix))
            .map(|(_, (_, stop))| stop)
            .collect();
        let _ = timeout(WORKER_CLOSE_TIMEOUT, join_all(stops)).await;
    }

    /// `closeBackgroundShellSession`.
    pub fn close_background_shell_session(&self, session_id: u64) {
        let mut state = lock(&self.state);
        state
            .active_background_shells
            .retain(|(_, shell)| shell.session_id != session_id);
        if let Some(session) = state.background_shell_sessions.remove(&session_id)
            && !session.closed
        {
            let _ = session.queue.send(None);
        }
    }

    /// `isAlive`.
    pub fn is_alive(&self) -> bool {
        let state = lock(&self.state);
        state.terminated.is_none() && !state.closing
    }

    /// Runs a task until the worker's scope closes.
    fn fork_in_scope(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut scope = lock(&self.scope);
        let task = tokio::spawn(task).abort_handle();
        match scope.as_mut() {
            Some(scope) => {
                scope.pumps.retain(|pump| !pump.is_finished());
                scope.pumps.push(task);
            }
            None => task.abort(),
        }
    }
}

/// `WorkerLease`. Every session and text generation shares one worker: a process per session
/// duplicates the SDK's ~250 MB baseline and pages the host under concurrent threads. Idle, the
/// worker exits.
pub struct WorkerLease {
    worker: Arc<SpawnedCursorWorker>,
    /// Changed only under `sharedLock`.
    users: Mutex<usize>,
}

impl CursorAgentSdkProcessRunner {
    /// `acquireWorker`.
    async fn acquire_worker(self: &Arc<Self>) -> RunnerResult<Arc<WorkerLease>> {
        let mut shared = self.shared.lock().await;
        if let Some(lease) = shared.as_ref().filter(|lease| lease.worker.is_alive()) {
            *lock(&lease.users) += 1;
            return Ok(Arc::clone(lease));
        }
        let worker = self.spawn_worker(worker_hooks()).await?;
        // Forced worker teardown instead of closing the scope, so runner shutdown settles runs.
        let weak = Arc::downgrade(&worker);
        worker.set_active_cleanup(Arc::new(move || {
            let worker = weak.upgrade();
            async move {
                if let Some(worker) = worker {
                    worker.close(false).await;
                }
            }
            .boxed()
        }));
        let lease = Arc::new(WorkerLease {
            worker,
            users: Mutex::new(1),
        });
        *shared = Some(Arc::clone(&lease));
        Ok(lease)
    }

    /// `releaseWorker`.
    async fn release_worker(&self, lease: &Arc<WorkerLease>) {
        {
            let mut shared = self.shared.lock().await;
            let mut users = lock(&lease.users);
            *users = users.saturating_sub(1);
            if *users > 0 {
                return;
            }
            if shared
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, lease))
            {
                *shared = None;
            }
        }
        lease.worker.close(true).await;
    }

    /// `open`.
    async fn open_session(
        self: Arc<Self>,
        input: CursorAgentSdkOpenInput,
    ) -> RunnerResult<Arc<dyn CursorAgentSdkSession>> {
        let log = SessionLog((self.options.protocol_logger_for)(&input));
        let mut opening = Map::new();
        opening.insert("type".to_owned(), json!("agent.open"));
        opening.insert("operation".to_owned(), json!(input.operation));
        if let Some(agent_id) = &input.agent_id {
            opening.insert("agentId".to_owned(), json!(agent_id));
        }
        opening.insert(
            "options".to_owned(),
            logged_cursor_agent_options(&input.options),
        );
        log.write("outgoing", Value::Object(opening)).await;

        let lease = self.acquire_worker().await?;
        let worker = Arc::clone(&lease.worker);
        let session_id = worker.next_id();
        if let Some(logger) = &log.0 {
            lock(&worker.protocol_loggers)
                .insert(input.provider_session_id.clone(), Arc::clone(logger));
            lock(&worker.session_protocol_loggers).insert(session_id, Arc::clone(logger));
        }
        let session = Arc::new(WorkerSession {
            runner: self,
            lease,
            worker,
            session_id,
            provider_session_id: input.provider_session_id.clone(),
            log,
            closed: AtomicBool::new(false),
        });
        let transmitted = Arc::new(AtomicBool::new(false));
        let rejected = Arc::new(AtomicBool::new(false));
        let release = {
            let session = Arc::clone(&session);
            let (transmitted, rejected) = (Arc::clone(&transmitted), Arc::clone(&rejected));
            move || {
                // An open the worker took may still finish there.
                let taken = transmitted.load(Ordering::SeqCst) && !rejected.load(Ordering::SeqCst);
                session.release(taken)
            }
        };
        let on_interrupt = {
            let release = release.clone();
            let runtime = tokio::runtime::Handle::current();
            OnInterrupt::new(move || {
                runtime.spawn(release());
            })
        };

        let method = format!("agent.{}", input.operation);
        let opened = session
            .worker
            .request_with_id(
                session_id,
                CursorWorkerRequestBody::Open {
                    operation: input.operation,
                    agent_id: input.agent_id,
                    store_cwd: input.store_cwd,
                    options: input.options,
                    thread_id: input.thread_id,
                    provider_session_id: input.provider_session_id,
                },
                &method,
                RequestCallbacks {
                    on_transmitting: flag_setter(&transmitted),
                    on_worker_rejected: flag_setter(&rejected),
                },
            )
            .await
            .and_then(|opened| response_text(&opened, "agentId", &method));
        let agent_id = match opened {
            Ok(agent_id) => agent_id,
            Err(error) => {
                on_interrupt.disarm();
                uninterrupted(release()).await;
                return Err(error);
            }
        };
        session
            .log
            .write(
                "incoming",
                json!({ "type": "agent.opened", "agentId": agent_id }),
            )
            .await;
        on_interrupt.disarm();
        Ok(Arc::new(ProcessSession {
            agent_id,
            session,
            close: Mutex::new(None),
        }))
    }

    /// `textGenerate`.
    async fn generate_text(
        self: Arc<Self>,
        input: CursorAgentSdkTextGenerateInput,
    ) -> RunnerResult<Value> {
        let lease = self.acquire_worker().await?;
        let text_generate_id = lease.worker.next_id();
        let on_interrupt = {
            let (runner, lease) = (Arc::clone(&self), Arc::clone(&lease));
            let runtime = tokio::runtime::Handle::current();
            OnInterrupt::new(move || {
                runtime.spawn(async move {
                    let cancel = CursorWorkerRequestBody::CancelTextGenerate { text_generate_id };
                    let cancelled = lease.worker.request(cancel, "textGenerate");
                    let _ = timeout(WORKER_CLOSE_TIMEOUT, cancelled).await;
                    runner.release_worker(&lease).await;
                });
            })
        };
        let result = lease
            .worker
            .request_with_id(
                text_generate_id,
                CursorWorkerRequestBody::TextGenerate {
                    prompt: input.prompt,
                    api_key: input.api_key,
                    model: input.model,
                    cwd: input.cwd,
                    state_root: input.state_root,
                },
                "textGenerate",
                RequestCallbacks::default(),
            )
            .await;
        on_interrupt.disarm();
        uninterrupted(async move { self.release_worker(&lease).await }).await;
        deserialize_run_result(&result?)
            .map_err(|error| to_runner_error("textGenerate", &json!(error.to_string())))
    }
}

/// A text member the worker's response must have.
fn response_text(response: &Value, key: &str, method: &str) -> RunnerResult<String> {
    response
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            let message = format!("Cursor SDK worker response has no {key}.");
            to_runner_error(method, &json!({ "name": "Error", "message": message }))
        })
}

impl CursorAgentSdkRunner for Arc<CursorAgentSdkProcessRunner> {
    fn open(
        &self,
        input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        Arc::clone(self).open_session(input).boxed()
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        async { Ok(()) }.boxed()
    }

    fn text_generate(
        &self,
        input: CursorAgentSdkTextGenerateInput,
    ) -> Option<CursorSdkCall<Value>> {
        Some(Arc::clone(self).generate_text(input).boxed())
    }
}

/// `log` of an open session.
#[derive(Clone)]
struct SessionLog(Option<CursorAgentSdkProtocolLogger>);

impl SessionLog {
    async fn write(&self, direction: &str, payload: Value) {
        if let Some(logger) = &self.0 {
            logger(json!({ "direction": direction, "stage": "decoded", "payload": payload })).await;
        }
    }
}

/// What `open` keeps about its session on the shared worker.
struct WorkerSession {
    runner: Arc<CursorAgentSdkProcessRunner>,
    lease: Arc<WorkerLease>,
    worker: Arc<SpawnedCursorWorker>,
    session_id: u64,
    provider_session_id: String,
    log: SessionLog,
    /// `sessionClosed`.
    closed: AtomicBool,
}

impl WorkerSession {
    /// `forgetLogger`.
    fn forget_logger(&self) {
        self.worker.close_background_shell_session(self.session_id);
        lock(&self.worker.session_protocol_loggers).remove(&self.session_id);
        // A later session of the same provider session may have replaced it.
        let mut loggers = lock(&self.worker.protocol_loggers);
        if let (Some(current), Some(own)) = (loggers.get(&self.provider_session_id), &self.log.0)
            && Arc::ptr_eq(current, own)
        {
            loggers.remove(&self.provider_session_id);
        }
    }

    /// `closeWorkerSession`. The session counts as closed from this call on, not from the first
    /// poll.
    fn close_worker_session(self: &Arc<Self>) -> BoxFuture<'static, ()> {
        self.closed.store(true, Ordering::SeqCst);
        let session = Arc::clone(self);
        async move {
            let session_id = session.session_id;
            let closing = async {
                session
                    .worker
                    .drain_background_shell_stops(session_id)
                    .await;
                let close = CursorWorkerRequestBody::CloseSession { session_id };
                let _ = session.worker.request(close, "agent.close").await;
            };
            let _ = timeout(WORKER_CLOSE_TIMEOUT, closing).await;
            session.worker.fail_session_runs(session_id);
        }
        .boxed()
    }

    /// `release`.
    fn release(self: &Arc<Self>, close_in_worker: bool) -> BoxFuture<'static, ()> {
        let closing = close_in_worker.then(|| self.close_worker_session());
        let session = Arc::clone(self);
        async move {
            if let Some(closing) = closing {
                closing.await;
            }
            session.forget_logger();
            session.runner.release_worker(&session.lease).await;
        }
        .boxed()
    }

    /// Stops the run of a `send` that never handed it to its caller.
    fn abandon_run(
        self: &Arc<Self>,
        send_id: u64,
        acknowledged: bool,
        transmitted: bool,
    ) -> BoxFuture<'static, ()> {
        let session = Arc::clone(self);
        // A send interrupted after hitting stdin may still start in the worker.
        let closing = (!acknowledged && transmitted).then(|| self.close_worker_session());
        async move {
            if acknowledged {
                let cancel = CursorWorkerRequestBody::Cancel { send_id };
                let cancelled = session.worker.request(cancel, "run.cancel");
                // Other threads share the worker; closing this agent stops the run.
                if !matches!(timeout(WORKER_CLOSE_TIMEOUT, cancelled).await, Ok(Ok(_))) {
                    session.close_worker_session().await;
                }
            } else if let Some(closing) = closing {
                closing.await;
            }
            session.worker.unregister_run(send_id);
        }
        .boxed()
    }

    /// `send`.
    async fn send(
        self: Arc<Self>,
        input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> RunnerResult<Arc<dyn CursorAgentSdkRun>> {
        let resuming = input.resume == Some(true);
        let options = logged_cursor_send_options(input.options.as_ref());
        let payload = if resuming {
            json!({ "type": "run.resume", "options": options })
        } else {
            json!({ "type": "run.start", "message": input.message, "options": options })
        };
        self.log.write("outgoing", payload).await;

        let worker = &self.worker;
        let send_id = worker.next_id();
        let listens = callbacks.on_background_shell.is_some();
        if let Some(on_background_shell) = callbacks.on_background_shell {
            worker.set_background_shell_listener(self.session_id, on_background_shell);
        }
        let (items, wait_deferred) =
            worker.register_run(self.session_id, send_id, callbacks.on_startup_phase);
        let transmitted = Arc::new(AtomicBool::new(false));
        let rejected = Arc::new(AtomicBool::new(false));
        let acknowledged = Arc::new(AtomicBool::new(false));
        let abandon = {
            let session = Arc::clone(&self);
            let (transmitted, rejected) = (Arc::clone(&transmitted), Arc::clone(&rejected));
            let acknowledged = Arc::clone(&acknowledged);
            move || {
                let taken = transmitted.load(Ordering::SeqCst) && !rejected.load(Ordering::SeqCst);
                session.abandon_run(send_id, acknowledged.load(Ordering::SeqCst), taken)
            }
        };
        let on_interrupt = {
            let abandon = abandon.clone();
            let runtime = tokio::runtime::Handle::current();
            OnInterrupt::new(move || {
                runtime.spawn(abandon());
            })
        };

        let method = if resuming { "run.resume" } else { "run.start" };
        let started = worker
            .request_with_id(
                send_id,
                CursorWorkerRequestBody::Send {
                    session_id: self.session_id,
                    message: input.message,
                    options: input.options,
                    summarize: input.summarize,
                    resume: input.resume,
                    listen_background_shells: listens.then_some(true),
                },
                method,
                RequestCallbacks {
                    on_transmitting: flag_setter(&transmitted),
                    on_worker_rejected: flag_setter(&rejected),
                },
            )
            .await
            .and_then(|started| {
                acknowledged.store(true, Ordering::SeqCst);
                let run_id = response_text(&started, "runId", method)?;
                Ok((run_id, response_text(&started, "agentId", method)?))
            });
        let (run_id, agent_id) = match started {
            Ok(started) => started,
            Err(error) => {
                on_interrupt.disarm();
                uninterrupted(abandon()).await;
                return Err(error);
            }
        };
        self.log
            .write(
                "incoming",
                json!({ "type": "run.started", "runId": run_id, "agentId": agent_id }),
            )
            .await;

        let settled = wait_deferred.subscribe();
        let reader = RunReader {
            log: self.log.clone(),
            run_id: run_id.clone(),
            on_delta: callbacks.on_delta,
            wait_deferred,
        };
        let unregister = {
            let worker = Arc::clone(worker);
            OnInterrupt::new(move || worker.unregister_run(send_id))
        };
        worker.fork_in_scope(async move {
            let _unregister = unregister;
            reader.read(items).await;
        });
        on_interrupt.disarm();
        Ok(Arc::new(ProcessRun {
            run_id,
            agent_id,
            send_id,
            session: Arc::clone(&self),
            settled,
        }))
    }
}

/// Consumes a run's deltas and terminal completion sequentially from one FIFO queue, so every
/// preceding `onDelta` finishes before `run.wait` resolves, matching the in-process runner.
struct RunReader {
    log: SessionLog,
    run_id: String,
    on_delta: Option<SendOnDeltaFn>,
    wait_deferred: WaitDeferred,
}

impl RunReader {
    async fn read(self, mut items: mpsc::UnboundedReceiver<RunQueueItem>) {
        let mut callback_failure: Option<Value> = None;
        while let Some(item) = items.recv().await {
            let done = match item {
                RunQueueItem::Delta(_) if callback_failure.is_some() => continue,
                RunQueueItem::Delta(update) => {
                    callback_failure = self.deliver(update).await.err();
                    continue;
                }
                RunQueueItem::Done(done) => done,
            };
            let result = match (done, callback_failure) {
                (Ok(_), Some(cause)) => Err(to_runner_error("run.wait", &cause)),
                (Ok(result), None) => {
                    let payload = json!({ "type": "run.completed", "result": result });
                    self.log.write("incoming", payload).await;
                    Ok(result)
                }
                (Err(error), _) => Err(error),
            };
            settle(&self.wait_deferred, result);
            return;
        }
    }

    async fn deliver(&self, update: Value) -> Result<(), Value> {
        let payload =
            json!({ "type": "interaction.update", "runId": self.run_id, "update": update });
        self.log.write("incoming", payload).await;
        match &self.on_delta {
            Some(on_delta) => on_delta(update).await,
            None => Ok(()),
        }
    }
}

/// The session `open` returns.
struct ProcessSession {
    agent_id: String,
    session: Arc<WorkerSession>,
    /// `closeSession`: set by the first close, which every later one waits for.
    close: Mutex<Option<Shared<BoxFuture<'static, ()>>>>,
}

impl ProcessSession {
    /// Asks the worker about this session.
    fn ask<T: 'static>(
        &self,
        body: CursorWorkerRequestBody,
        method: &'static str,
        read: impl FnOnce(Value) -> RunnerResult<T> + Send + 'static,
    ) -> CursorSdkCall<T> {
        let worker = Arc::clone(&self.session.worker);
        async move { read(worker.request(body, method).await?) }.boxed()
    }
}

impl CursorAgentSdkSession for ProcessSession {
    fn agent_id(&self) -> String {
        self.agent_id.clone()
    }

    fn send(
        &self,
        input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
        Arc::clone(&self.session).send(input, callbacks).boxed()
    }

    fn list_messages(&self) -> CursorSdkCall<Vec<Value>> {
        let session = Arc::clone(&self.session);
        let agent_id = self.agent_id.clone();
        async move {
            let asked = json!({ "type": "agent.messages.list", "agentId": agent_id });
            session.log.write("outgoing", asked).await;
            let list = CursorWorkerRequestBody::ListMessages {
                session_id: session.session_id,
            };
            let messages = session.worker.request(list, "agent.messages.list").await?;
            let listed =
                json!({ "type": "agent.messages", "agentId": agent_id, "messages": messages });
            session.log.write("incoming", listed).await;
            serde_json::from_value(messages)
                .map_err(|error| to_runner_error("agent.messages.list", &json!(error.to_string())))
        }
        .boxed()
    }

    fn read_context_usage(&self) -> Option<CursorSdkCall<Option<CursorContextUsage>>> {
        let body = CursorWorkerRequestBody::ReadContextUsage {
            session_id: self.session.session_id,
        };
        Some(self.ask(body, "agent.checkpoint.load", |usage| {
            serde_json::from_value(usage).map_err(|error| {
                to_runner_error("agent.checkpoint.load", &json!(error.to_string()))
            })
        }))
    }

    fn run_checkpointed(&self, run_id: Option<String>) -> Option<CursorSdkCall<bool>> {
        let body = CursorWorkerRequestBody::RunCheckpointed {
            session_id: self.session.session_id,
            run_id,
        };
        Some(self.ask(body, "agent.run.get", |checkpointed| {
            Ok(checkpointed == Value::Bool(true))
        }))
    }

    fn rewind_after_run(&self, run_id: String) -> Option<CursorSdkCall<()>> {
        let session = Arc::clone(&self.session);
        let agent_id = self.agent_id.clone();
        let rewind = async move {
            let payload =
                json!({ "type": "agent.rewind", "agentId": agent_id, "afterRunId": run_id });
            session.log.write("outgoing", payload).await;
            let body = CursorWorkerRequestBody::RewindAfterRun {
                session_id: session.session_id,
                run_id,
            };
            session.worker.request(body, "agent.rewind").await?;
            Ok(())
        };
        Some(rewind.boxed())
    }

    fn is_alive(&self) -> Option<bool> {
        Some(!self.session.closed.load(Ordering::SeqCst) && self.session.worker.is_alive())
    }

    fn close(&self) -> CursorSdkCall<()> {
        let mut close = self.close.lock().unwrap_or_else(PoisonError::into_inner);
        let closing = close.get_or_insert_with(|| {
            let session = Arc::clone(&self.session);
            let payload = json!({ "type": "agent.close", "agentId": self.agent_id });
            async move {
                uninterrupted(async move {
                    session.log.write("outgoing", payload).await;
                    session.release(true).await;
                })
                .await;
            }
            .boxed()
            .shared()
        });
        closing.clone().map(Ok).boxed()
    }
}

/// The run `send` returns.
struct ProcessRun {
    run_id: String,
    agent_id: String,
    send_id: u64,
    session: Arc<WorkerSession>,
    settled: watch::Receiver<Option<RunnerResult<Value>>>,
}

impl CursorAgentSdkRun for ProcessRun {
    fn run_id(&self) -> String {
        self.run_id.clone()
    }

    fn agent_id(&self) -> String {
        self.agent_id.clone()
    }

    fn wait(&self) -> CursorSdkCall<Value> {
        let mut settled = self.settled.clone();
        let worker = Arc::clone(&self.session.worker);
        async move {
            let result = match settled.wait_for(Option::is_some).await {
                Ok(result) => result.clone(),
                Err(_) => None,
            };
            // Every sender is gone without a result only once the worker is.
            result.unwrap_or_else(|| {
                let state = lock(&worker.state);
                let exit_code = state.terminated.flatten();
                Err(worker_exit_error("run.wait", exit_code, &state.stderr_tail))
            })
        }
        .boxed()
    }

    fn cancel(&self) -> CursorSdkCall<()> {
        let session = Arc::clone(&self.session);
        let payload = json!({ "type": "run.cancel", "runId": self.run_id });
        let body = CursorWorkerRequestBody::Cancel {
            send_id: self.send_id,
        };
        async move {
            session.log.write("outgoing", payload).await;
            session.worker.request(body, "run.cancel").await?;
            Ok(())
        }
        .boxed()
    }

    fn steer(&self, text: String) -> Option<CursorSdkCall<Value>> {
        let session = Arc::clone(&self.session);
        let run_id = self.run_id.clone();
        let send_id = self.send_id;
        let steer = async move {
            let payload = json!({ "type": "run.steer", "runId": run_id, "text": text });
            session.log.write("outgoing", payload).await;
            let body = CursorWorkerRequestBody::Steer { send_id, text };
            let outcome = session.worker.request(body, "run.steer").await?;
            let payload = json!({ "type": "run.steered", "runId": run_id, "outcome": outcome });
            session.log.write("incoming", payload).await;
            Ok(outcome)
        };
        Some(steer.boxed())
    }
}

/// `layer`. `native_event_logger`, `agent_scope` and `host_environment` are the services it reads;
/// the caller runs `finalize` when the layer's scope closes.
pub fn layer(
    resolve_launch: ResolveLaunch,
    native_event_logger: Option<EventNdjsonWriteFn>,
    agent_scope: Arc<dyn AgentScopeShape>,
    host_environment: HashMap<String, String>,
) -> Arc<CursorAgentSdkProcessRunner> {
    make_cursor_agent_sdk_process_runner(
        CursorAgentSdkProcessRunnerOptions {
            resolve_launch,
            protocol_logger_for: Arc::new(move |input| {
                make_cursor_agent_sdk_protocol_logger(
                    native_event_logger.clone(),
                    input.thread_id.clone(),
                    input.provider_session_id.clone(),
                )
            }),
            on_worker_terminated: None,
        },
        agent_scope,
        host_environment,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand};
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use super::super::{CursorSdkWorkerLaunch, OnWorkerTerminated, UnregisterProcess};
    use super::*;
    use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::is_cursor_cancellation_error;
    use crate::provider_cursor::server_cursor_agent_sdk::{
        CursorBackgroundShellEvent, SdkErrorShape, cursor_sdk_failure_message,
        is_cursor_usage_limit_error,
    };
    use crate::provider_cursor::server_cursor_agent_sdk_worker_protocol::{
        deserialize_worker_error, serialize_run_result, serialize_worker_error,
    };
    use crate::provider_cursor::server_sdk::{
        CURSOR_SDK_ERROR_KIND, CursorSdkError, CursorSdkErrorKind, is_cursor_sdk_error,
    };

    /// Minimal fake worker script implementing the NDJSON worker protocol in a real child Node
    /// process.
    const FAKE_WORKER_SCRIPT: &str = r##"
const readline = require("node:readline");
const rawWrite = process.stdout.write.bind(process.stdout);
const send = (msg) => rawWrite(JSON.stringify(msg) + "\n");
const mode = process.env.FAKE_WORKER_MODE || "ok";

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const req = JSON.parse(line);
  if (req.type === "open") {
    if (mode === "config-error") {
      send({
        type: "response",
        id: req.id,
        ok: false,
        error: {
          method: "agent.create",
          cause: {
            name: "ConfigurationError",
            message: "Cannot use this model: bad-model",
            sdkErrorKind: "ConfigurationError",
          },
        },
      });
      return;
    }
    rawWrite("non-json noise that must be ignored\n");
    send({ type: "response", id: req.id, ok: true, result: { agentId: "agent-worker-1" } });
    return;
  }
  if (req.type === "send") {
    if (mode === "hang-send") {
      send({ type: "protocolLog", providerSessionId: "provider-session-worker-test", event: { direction: "incoming", stage: "decoded", payload: { type: "run.started", runId: "pending", agentId: "agent-worker-1" } } });
      return;
    }
    if (mode === "crash-mid-run") {
      send({ type: "response", id: req.id, ok: true, result: { runId: "run-crash", agentId: "agent-worker-1" } });
      process.stderr.write("fatal worker boom\n");
      process.exit(17);
      return;
    }
    // Emit an early delta before the send response to verify parent buffering/ordering.
    send({ type: "startupPhase", sendId: req.id, phase: "plugins" });
    send({ type: "delta", sendId: req.id, update: { type: "text-delta", text: "early-" } });
    send({ type: "response", id: req.id, ok: true, result: { runId: "run-worker-1", agentId: "agent-worker-1" } });
    if (mode === "cancel") {
      return;
    }
    send({ type: "delta", sendId: req.id, update: { type: "text-delta", text: "late" } });
    send({
      type: "runDone",
      sendId: req.id,
      ok: true,
      result: {
        id: "run-worker-1",
        requestId: "req-1",
        status: "finished",
        result: "early-late",
        model: { id: "default" },
        durationMs: 5,
      },
    });
    if (mode === "exit-after-done") {
      rawWrite("", () => process.exit(0));
    }
    if (mode === "background-shell" && req.listenBackgroundShells) {
      send({ type: "backgroundShell", sessionId: req.sessionId, event: { type: "started", id: "sh-1", pid: 4101, command: "sleep 60" } });
      send({ type: "backgroundShell", sessionId: req.sessionId, event: { type: "started", id: "sh-2", pid: 4102, command: "tail -f" } });
    }
    return;
  }
  if (req.type === "stopBackgroundShell") {
    send({ type: "backgroundShell", sessionId: req.sessionId, event: { type: "ended", id: req.shellId, pid: 4101, command: "sleep 60", stopped: true, exitCode: undefined, outputPath: undefined } });
    send({ type: "response", id: req.id, ok: true, result: null });
    if (mode === "background-shell") {
      rawWrite("", () => process.exit(19));
    }
    return;
  }
  if (req.type === "steer") {
    send({ type: "response", id: req.id, ok: true, result: "complete_delivered" });
    return;
  }
  if (req.type === "cancel") {
    send({ type: "protocolLog", providerSessionId: "provider-session-worker-test", event: { direction: "incoming", stage: "decoded", payload: { type: "run.cancel", runId: "run-worker-1" } } });
    send({ type: "response", id: req.id, ok: true, result: null });
    send({
      type: "runDone",
      sendId: req.sendId,
      ok: true,
      result: {
        id: "run-worker-1",
        requestId: "req-1",
        status: "cancelled",
        model: { id: "default" },
        durationMs: 2,
      },
    });
    return;
  }
  if (req.type === "listMessages") {
    send({ type: "response", id: req.id, ok: true, result: [{ id: "m1", role: "assistant", text: "early-late" }] });
    return;
  }
  if (req.type === "readContextUsage") {
    send({ type: "response", id: req.id, ok: true, result: { usedTokens: 120, maxTokens: 1000 } });
    return;
  }
  if (req.type === "runCheckpointed") {
    send({ type: "response", id: req.id, ok: true, result: req.runId === "run-worker-1" });
    return;
  }
  if (req.type === "rewindAfterRun") {
    send({ type: "response", id: req.id, ok: true, result: null });
    return;
  }
  if (req.type === "textGenerate" && mode === "hang-text") {
    send({ type: "protocolLog", providerSessionId: "provider-session-worker-test", event: { direction: "incoming", stage: "decoded", payload: { type: "run.started", runId: "text", agentId: "text" } } });
    return;
  }
  if (req.type === "cancelTextGenerate") {
    send({ type: "protocolLog", providerSessionId: "provider-session-worker-test", event: { direction: "incoming", stage: "decoded", payload: { type: "run.cancel", runId: "text" } } });
    send({ type: "response", id: req.id, ok: true, result: null });
    return;
  }
  if (req.type === "textGenerate") {
    if (mode === "rate-limit-text") {
      send({
        type: "response",
        id: req.id,
        ok: true,
        result: {
          id: "run-tg-1",
          requestId: "req-tg-1",
          status: "error",
          model: { id: "default" },
          durationMs: 3,
          error: {
            name: "RateLimitError",
            message: "Too many requests",
            code: "PRO_USER_USAGE_LIMIT",
            status: 429,
            sdkErrorKind: "CursorSdkError",
          },
        },
      });
      return;
    }
    send({
      type: "response",
      id: req.id,
      ok: true,
      result: {
        id: "run-tg-1",
        requestId: "req-tg-1",
        status: "finished",
        result: JSON.stringify({ title: "Out of process" }),
        model: { id: "default" },
        durationMs: 3,
      },
    });
    return;
  }
  if (req.type === "closeSession") {
    send({ type: "response", id: req.id, ok: true, result: null });
    return;
  }
  if (req.type === "close") {
    send({ type: "response", id: req.id, ok: true, result: null });
    rawWrite("", () => process.exit(0));
  }
});
rl.on("close", () => process.exit(0));
"##;

    type Log = Arc<Mutex<Vec<String>>>;

    /// A runner whose workers are the fake script, with what the test hooks into.
    struct Fake {
        directory: TempDir,
        launch: CursorSdkWorkerLaunch,
        logger: Option<CursorAgentSdkProtocolLogger>,
        on_worker_terminated: Option<OnWorkerTerminated>,
        scope: Arc<dyn AgentScopeShape>,
    }

    impl Fake {
        fn new(mode: &str) -> Self {
            let directory = tempfile::Builder::new()
                .prefix("t3-cursor-worker-test-")
                .tempdir()
                .unwrap();
            let script = directory.path().join("fake-worker.cjs");
            std::fs::write(&script, FAKE_WORKER_SCRIPT).unwrap();
            Self {
                launch: CursorSdkWorkerLaunch {
                    command: "node".to_owned(),
                    args: vec![script.to_string_lossy().into_owned()],
                    env: Some(HashMap::from([(
                        "FAKE_WORKER_MODE".to_owned(),
                        Some(mode.to_owned()),
                    )])),
                    register_process: None,
                },
                directory,
                logger: None,
                on_worker_terminated: None,
                scope: Arc::new(AgentScope),
            }
        }

        /// Runs `registered` and `unregistered` with the worker's pid.
        fn register(
            &mut self,
            registered: impl Fn(u32) + Send + Sync + 'static,
            unregistered: impl Fn(u32) + Send + Sync + 'static,
        ) {
            let unregistered = Arc::new(unregistered);
            self.launch.register_process = Some(Arc::new(move |pid| {
                registered(pid);
                let unregistered = Arc::clone(&unregistered);
                Ok(Box::new(move || unregistered(pid)) as UnregisterProcess)
            }));
        }

        fn start(&self) -> Arc<CursorAgentSdkProcessRunner> {
            assert!(self.directory.path().exists());
            let launch = self.launch.clone();
            let logger = self.logger.clone();
            make_cursor_agent_sdk_process_runner(
                CursorAgentSdkProcessRunnerOptions {
                    resolve_launch: Arc::new(move || {
                        let launch = launch.clone();
                        async move { Ok(launch) }.boxed()
                    }),
                    protocol_logger_for: Arc::new(move |_input| logger.clone()),
                    on_worker_terminated: self.on_worker_terminated.clone(),
                },
                Arc::clone(&self.scope),
                std::env::vars().collect(),
            )
        }
    }

    /// `AgentScope` that names a unit for every command and lists the units it stops.
    struct UnitScope(Log);

    impl AgentScopeShape for UnitScope {
        fn wrap(
            &self,
            command: String,
            args: Vec<String>,
            name: String,
            _thread_id: Option<String>,
            _env: Option<HashMap<String, String>>,
            _survives_restart: Option<bool>,
            _shared: Option<bool>,
        ) -> BoxFuture<'static, AgentScopeCommand> {
            async move {
                AgentScopeCommand {
                    command,
                    args,
                    unit: Some(format!("unit-{name}")),
                }
            }
            .boxed()
        }

        fn oom_killed(&self, _thread_id: String) -> BoxFuture<'static, bool> {
            async { false }.boxed()
        }

        fn stop(&self, unit: String) -> BoxFuture<'static, ()> {
            lock(&self.0).push(unit);
            async {}.boxed()
        }

        fn kill(&self, _thread_id: String) -> BoxFuture<'static, bool> {
            async { false }.boxed()
        }

        fn clear(&self, _thread_id: String) -> BoxFuture<'static, ()> {
            async {}.boxed()
        }
    }

    fn open_input(suffix: &str) -> CursorAgentSdkOpenInput {
        CursorAgentSdkOpenInput {
            operation: "create".to_owned(),
            agent_id: None,
            store_cwd: None,
            options: json!({ "model": { "id": "default" } }),
            thread_id: format!("thread-worker-test{suffix}"),
            provider_session_id: format!("provider-session-worker-test{suffix}"),
        }
    }

    fn message(text: &str) -> CursorAgentSdkSendInput {
        CursorAgentSdkSendInput {
            message: json!(text),
            options: None,
            summarize: None,
            resume: None,
        }
    }

    fn title_input() -> CursorAgentSdkTextGenerateInput {
        CursorAgentSdkTextGenerateInput {
            prompt: "title".to_owned(),
            api_key: "key".to_owned(),
            model: json!({ "id": "default" }),
            cwd: "/tmp".to_owned(),
            state_root: "/tmp".to_owned(),
        }
    }

    /// Notifies `notify` for the events `matches` picks, which get `(type, direction)`.
    fn notify_on(
        matches: impl Fn(&str, &str) -> Option<Arc<Notify>> + Send + Sync + 'static,
    ) -> Option<CursorAgentSdkProtocolLogger> {
        Some(Arc::new(move |event| {
            let kind = event["payload"]["type"].as_str().unwrap();
            if let Some(notify) = matches(kind, event["direction"].as_str().unwrap()) {
                notify.notify_one();
            }
            async {}.boxed()
        }))
    }

    // CursorAgentSdkProcessRunner.test.ts:275
    #[tokio::test]
    async fn runs_a_full_session_with_ordered_deltas_scope_hooks_and_clean_shutdown() {
        let registered = Arc::new(Mutex::new(Vec::new()));
        let unregistered = Arc::new(Mutex::new(Vec::new()));
        let stopped_units = Log::default();
        let protocol_events = Log::default();
        let mut fake = Fake::new("ok");
        fake.register(
            {
                let registered = Arc::clone(&registered);
                move |pid| lock(&registered).push(pid)
            },
            {
                let unregistered = Arc::clone(&unregistered);
                move |pid| lock(&unregistered).push(pid)
            },
        );
        fake.logger = Some({
            let protocol_events = Arc::clone(&protocol_events);
            Arc::new(move |event| {
                let kind = event["payload"]["type"].as_str().unwrap();
                lock(&protocol_events).push(kind.to_owned());
                async {}.boxed()
            })
        });
        fake.scope = Arc::new(UnitScope(Arc::clone(&stopped_units)));
        let runner = fake.start();

        let session = runner.open(open_input("")).await.unwrap();
        assert_eq!(session.agent_id(), "agent-worker-1");
        assert_eq!(session.is_alive(), Some(true));
        let other = runner.open(open_input("-2")).await.unwrap();
        other.close().await.unwrap();
        assert_eq!(other.is_alive(), Some(false));
        assert_eq!(session.is_alive(), Some(true));
        assert_eq!(lock(&registered).len(), 1);
        assert!(lock(&unregistered).is_empty());

        let deltas = Log::default();
        let phases = Log::default();
        let first_delta = Arc::new(Notify::new());
        let callbacks = CursorAgentSdkSendCallbacks {
            on_delta: Some({
                let (deltas, first_delta) = (Arc::clone(&deltas), Arc::clone(&first_delta));
                Arc::new(move |update: Value| {
                    let text = update["text"].as_str().unwrap_or_default().to_owned();
                    if text == "early-" {
                        first_delta.notify_one();
                    }
                    lock(&deltas).push(text);
                    async { Ok(()) }.boxed()
                })
            }),
            on_startup_phase: Some({
                let phases = Arc::clone(&phases);
                Arc::new(move |phase| {
                    lock(&phases).push(phase);
                    async {}.boxed()
                })
            }),
            on_background_shell: None,
        };
        let run = session.send(message("hi"), callbacks).await.unwrap();
        assert_eq!(run.run_id(), "run-worker-1");
        assert_eq!(*lock(&phases), ["plugins"]);
        first_delta.notified().await;

        let outcome = run.steer("change course".to_owned()).unwrap().await;
        assert_eq!(outcome, Ok(json!("complete_delivered")));

        let result = run.wait().await.unwrap();
        assert_eq!(result["status"], "finished");
        assert_eq!(result["result"], "early-late");
        assert_eq!(*lock(&deltas), ["early-", "late"]);

        let (messages_a, messages_b) =
            tokio::join!(session.list_messages(), session.list_messages());
        assert_eq!(messages_a.unwrap().len(), 1);
        assert_eq!(messages_b.unwrap().len(), 1);
        let usage = session.read_context_usage().unwrap().await.unwrap();
        assert_eq!(
            usage,
            Some(CursorContextUsage {
                used_tokens: 120,
                max_tokens: 1000
            })
        );
        let checkpointed = |run_id: &str| session.run_checkpointed(Some(run_id.to_owned()));
        assert_eq!(checkpointed("run-worker-1").unwrap().await, Ok(true));
        assert_eq!(checkpointed("other").unwrap().await, Ok(false));
        let rewound = session.rewind_after_run("run-worker-1".to_owned());
        rewound.unwrap().await.unwrap();
        session.close().await.unwrap();
        assert_eq!(session.is_alive(), Some(false));

        assert_eq!(*lock(&unregistered), *lock(&registered));
        assert_eq!(*lock(&stopped_units), ["unit-cursor-sdk"]);
        let protocol_events = lock(&protocol_events);
        for kind in [
            "agent.open",
            "agent.opened",
            "run.started",
            "interaction.update",
            "run.completed",
            "agent.close",
        ] {
            assert!(protocol_events.iter().any(|event| event == kind), "{kind}");
        }
    }

    // CursorAgentSdkProcessRunner.test.ts:381
    #[tokio::test]
    async fn preserves_configuration_errors_across_ipc_and_cleans_up_on_open_failure() {
        let unregistered = Arc::new(AtomicBool::new(false));
        let mut fake = Fake::new("config-error");
        fake.register(|_| {}, {
            let unregistered = Arc::clone(&unregistered);
            move |_| unregistered.store(true, Ordering::SeqCst)
        });
        let runner = fake.start();
        let error = runner.open(open_input("")).await.err().unwrap();
        let cause = error.cause_value.unwrap();
        assert_eq!(cause[CURSOR_SDK_ERROR_KIND], "ConfigurationError");
        let message = cause["message"].as_str().unwrap();
        assert!(message.starts_with("Cannot use this model:"), "{message}");
        assert!(unregistered.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn fails_open_when_the_worker_ends_before_it_answers() {
        let mut fake = Fake::new("");
        let script = "process.stdin.once('data', () => { console.error('boom'); process.exit(3) })";
        fake.launch.args = vec!["-e".to_owned(), script.to_owned()];
        let opened = fake.start().open(open_input(""));
        let opened = timeout(std::time::Duration::from_secs(30), opened).await;
        let failure = cursor_sdk_failure_message(&opened.unwrap().err().unwrap());
        assert!(failure.contains("code 3"), "{failure}");
    }

    // CursorAgentSdkProcessRunner.test.ts:413
    #[tokio::test]
    async fn fails_run_wait_with_exit_code_and_stderr_when_the_worker_crashes_mid_run() {
        let unregistered = Arc::new(Notify::new());
        let mut fake = Fake::new("crash-mid-run");
        fake.register(|_| {}, {
            let unregistered = Arc::clone(&unregistered);
            move |_| unregistered.notify_one()
        });
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        let run = session
            .send(message("hi"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        let error = run.wait().await.unwrap_err();
        let failure = cursor_sdk_failure_message(&error);
        assert!(failure.contains("code 17"), "{failure}");
        assert!(!failure.contains("fatal worker boom"), "{failure}");
        let diagnostic = &error.cause_value.as_ref().unwrap()["cause"]["message"];
        assert!(diagnostic.as_str().unwrap().contains("fatal worker boom"));
        // Dead worker scope tears down immediately instead of waiting for sessions to close.
        unregistered.notified().await;
        assert_eq!(session.is_alive(), Some(false));
        session.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:450
    #[tokio::test]
    async fn preserves_an_already_received_run_done_when_the_worker_exits_during_on_delta() {
        let terminated = Arc::new(Notify::new());
        let mut fake = Fake::new("exit-after-done");
        fake.on_worker_terminated = Some({
            let terminated = Arc::clone(&terminated);
            Arc::new(move |_| terminated.notify_one())
        });
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let callbacks = CursorAgentSdkSendCallbacks {
            on_delta: Some({
                let (started, release) = (Arc::clone(&started), Arc::clone(&release));
                Arc::new(move |update: Value| {
                    let (started, release) = (Arc::clone(&started), Arc::clone(&release));
                    async move {
                        if update["text"] == "early-" {
                            started.notify_one();
                            release.notified().await;
                        }
                        Ok(())
                    }
                    .boxed()
                })
            }),
            ..CursorAgentSdkSendCallbacks::default()
        };
        let run = session.send(message("hi"), callbacks).await.unwrap();
        started.notified().await;
        terminated.notified().await;
        release.notify_one();
        let result = run.wait().await.unwrap();
        assert_eq!(result["status"], "finished");
        assert_eq!(result["result"], "early-late");
        session.close().await.unwrap();
    }

    /// Starts a call, waits for `reached`, then interrupts it.
    async fn interrupt_at<T: Send + 'static>(call: CursorSdkCall<T>, reached: &Notify) {
        let task = tokio::spawn(call);
        reached.notified().await;
        task.abort();
        assert!(task.await.is_err_and(|error| error.is_cancelled()));
    }

    // CursorAgentSdkProcessRunner.test.ts:495
    #[tokio::test]
    async fn cancels_a_started_run_when_send_is_interrupted_before_handing_it_off() {
        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(Notify::new());
        let mut fake = Fake::new("cancel");
        fake.logger = Some({
            let (started, cancelled) = (Arc::clone(&started), Arc::clone(&cancelled));
            Arc::new(move |event| {
                if event["payload"]["type"] == "run.started" {
                    started.notify_one();
                    return futures::future::pending().boxed();
                }
                if event["payload"]["type"] == "run.cancel" && event["direction"] == "incoming" {
                    cancelled.notify_one();
                }
                async {}.boxed()
            })
        });
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        let sending = session.send(message("hi"), CursorAgentSdkSendCallbacks::default());
        interrupt_at(sending, &started).await;
        cancelled.notified().await;
        session.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:529
    #[tokio::test]
    async fn closes_the_session_when_send_is_interrupted_before_acknowledgment() {
        let received = Arc::new(Notify::new());
        let mut fake = Fake::new("hang-send");
        fake.logger = notify_on({
            let received = Arc::clone(&received);
            move |kind, _| (kind == "run.started").then(|| Arc::clone(&received))
        });
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        assert_eq!(session.is_alive(), Some(true));
        let sending = session.send(message("hi"), CursorAgentSdkSendCallbacks::default());
        interrupt_at(sending, &received).await;
        assert_eq!(session.is_alive(), Some(false));
        session.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:561
    #[tokio::test]
    async fn cancels_an_interrupted_text_generation_in_a_worker_other_sessions_keep_alive() {
        let received = Arc::new(Notify::new());
        let cancelled = Arc::new(Notify::new());
        let mut fake = Fake::new("hang-text");
        fake.logger = notify_on({
            let (received, cancelled) = (Arc::clone(&received), Arc::clone(&cancelled));
            move |kind, _| match kind {
                "run.started" => Some(Arc::clone(&received)),
                "run.cancel" => Some(Arc::clone(&cancelled)),
                _ => None,
            }
        });
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        interrupt_at(runner.text_generate(title_input()).unwrap(), &received).await;
        cancelled.notified().await;
        assert_eq!(session.is_alive(), Some(true));
        session.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:601
    #[tokio::test]
    async fn forwards_cancel_and_runs_text_generate_in_a_disposable_child_process() {
        let cancel = Fake::new("cancel");
        let runner = cancel.start();
        let session = runner.open(open_input("")).await.unwrap();
        let run = session
            .send(message("hi"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        run.cancel().await.unwrap();
        assert_eq!(run.wait().await.unwrap()["status"], "cancelled");
        session.close().await.unwrap();

        let unregistered = Arc::new(AtomicBool::new(false));
        let mut fake = Fake::new("rate-limit-text");
        fake.register(|_| {}, {
            let unregistered = Arc::clone(&unregistered);
            move |_| unregistered.store(true, Ordering::SeqCst)
        });
        let runner = fake.start();
        let result = runner.text_generate(title_input()).unwrap().await.unwrap();
        assert_eq!(result["status"], "error");
        assert!(is_cursor_usage_limit_error(
            None,
            Some(&SdkErrorShape::from(&result["error"]))
        ));
        assert!(unregistered.load(Ordering::SeqCst));
    }

    // CursorAgentSdkProcessRunner.test.ts:648
    #[tokio::test]
    async fn settles_runs_of_a_closed_session_without_disrupting_peers_on_the_shared_worker() {
        let registered = Arc::new(Mutex::new(Vec::new()));
        let mut fake = Fake::new("cancel");
        fake.register(
            {
                let registered = Arc::clone(&registered);
                move |pid| lock(&registered).push(pid)
            },
            |_| {},
        );
        let runner = fake.start();
        let session_a = runner.open(open_input("")).await.unwrap();
        let session_b = runner.open(open_input("-peer")).await.unwrap();
        assert_eq!(lock(&registered).len(), 1);

        // The run on session A stays pending while session B keeps the worker alive.
        let run_a = session_a
            .send(message("hi"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        let wait_a = tokio::spawn(run_a.wait());
        session_a.close().await.unwrap();
        let error = wait_a.await.unwrap().unwrap_err();
        let failure = cursor_sdk_failure_message(&error);
        assert!(failure.contains("closed"), "{failure}");
        assert_eq!(session_a.is_alive(), Some(false));
        assert_eq!(session_b.is_alive(), Some(true));
        assert_eq!(session_b.list_messages().await.unwrap().len(), 1);
        session_b.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:692
    #[tokio::test]
    async fn forwards_background_shells_routes_stop_and_ends_orphans_on_worker_crash() {
        let fake = Fake::new("background-shell");
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        let callbacks = CursorAgentSdkSendCallbacks {
            on_background_shell: Some(Arc::new(move |event| {
                events.send(event).unwrap();
                async {}.boxed()
            })),
            ..CursorAgentSdkSendCallbacks::default()
        };
        let run = session.send(message("watch it"), callbacks).await.unwrap();
        run.wait().await.unwrap();

        // Stopping sh-1 triggers a worker-side ended event, then the fake worker crashes to
        // verify sh-2 gets a synthesized ended(stopped: true) event.
        let mut seen = Vec::new();
        while seen.len() < 4 {
            seen.push(match received.recv().await.unwrap() {
                CursorBackgroundShellEvent::Started {
                    id,
                    pid,
                    command,
                    stop,
                } => {
                    if id == "sh-1" {
                        stop();
                    }
                    ("started", id, pid, command, None)
                }
                CursorBackgroundShellEvent::Ended {
                    id,
                    pid,
                    command,
                    stopped,
                    exit_code,
                    output_path,
                } => {
                    let ended = Some((stopped, exit_code, output_path));
                    ("ended", id, pid, command, ended)
                }
            });
        }
        let shell = |kind, id: &str, pid, command: &str, ended| {
            (kind, id.to_owned(), Some(pid), command.to_owned(), ended)
        };
        let stopped = Some((true, None, None));
        assert_eq!(
            seen,
            [
                shell("started", "sh-1", 4101, "sleep 60", None),
                shell("started", "sh-2", 4102, "tail -f", None),
                shell("ended", "sh-1", 4101, "sleep 60", stopped.clone()),
                shell("ended", "sh-2", 4102, "tail -f", stopped),
            ]
        );
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn the_finalizer_settles_runs_and_the_next_call_gets_a_new_worker() {
        let registered = Arc::new(Mutex::new(Vec::new()));
        let mut fake = Fake::new("cancel");
        fake.register(
            {
                let registered = Arc::clone(&registered);
                move |pid| lock(&registered).push(pid)
            },
            |_| {},
        );
        let runner = fake.start();
        let session = runner.open(open_input("")).await.unwrap();
        let run = session
            .send(message("hi"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        runner.finalize().await;
        assert!(run.wait().await.is_err());
        assert_eq!(session.is_alive(), Some(false));
        let next = runner.open(open_input("-next")).await.unwrap();
        assert_eq!(lock(&registered).len(), 2);
        next.close().await.unwrap();
        session.close().await.unwrap();
    }

    // CursorAgentSdkProcessRunner.test.ts:209. Its last check needs an object without a
    // prototype, which JSON does not have.
    #[test]
    fn preserves_sdk_error_classification_rate_limits_and_abort_causes() {
        let through_ipc =
            |error: Value| deserialize_worker_error(&serialize_worker_error(&error, 0));
        let config = through_ipc(json!({
            "name": "Error",
            "message": "Cannot use this model: mystery",
            CURSOR_SDK_ERROR_KIND: "ConfigurationError",
        }));
        let restored = CursorSdkError {
            kind: config[CURSOR_SDK_ERROR_KIND].as_str().unwrap().parse().ok(),
            ..CursorSdkError::new(config["message"].as_str().unwrap())
        };
        for (kind, expected) in [
            (CursorSdkErrorKind::ConfigurationError, true),
            (CursorSdkErrorKind::CursorSdkError, true),
            (CursorSdkErrorKind::AuthenticationError, false),
        ] {
            assert_eq!(is_cursor_sdk_error(Some(&restored), kind), expected);
        }

        let failed = json!({
            "id": "r1",
            "requestId": "req1",
            "status": "error",
            "model": { "id": "default" },
            "durationMs": 1,
            "error": {
                "name": "RateLimitError",
                "message": "Quota exceeded",
                "code": "PRO_USER_USAGE_LIMIT",
                "status": 429,
            },
        });
        let result = deserialize_run_result(&serialize_run_result(&failed).unwrap()).unwrap();
        let shape = SdkErrorShape::from(&result["error"]);
        assert!(is_cursor_usage_limit_error(None, Some(&shape)));
        assert_eq!(result["error"]["message"], "Quota exceeded");

        let aborted = json!({
            "name": "Error",
            "message": "outer",
            "cause": { "name": "AbortError", "message": "aborted" },
        });
        assert!(is_cursor_cancellation_error(&through_ipc(aborted)));
    }
}

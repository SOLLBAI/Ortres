#![allow(dead_code)]

//! Port of `apps/server/src/process/SpawnWorker.ts` lines 309–580 (part 2 of 2).
//!
//! The worker thread itself is a [`StartWorker`], `thread_worker` outside tests; this part owns the
//! children, picks and retires workers, and ends the children of a lost one.
//! `EventEmitter` listeners become [`PooledChild::on`], which replays what was
//! already emitted so a listener attached after `spawn` misses nothing.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use ortres_shared::windows_system::windows_system32_path;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::thread_worker::{kill_pid, start_thread_worker};
use super::{
    FromWorker, MAX_IDLE_WORKERS, MAX_WORKERS, StdioKind, ToWorker, WindowsSpawnLock, WorkerChild,
    WorkerHandle, WriteCallback, to_error,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The thread (`SpawnWorker.worker`).
pub trait Worker: Send + Sync {
    fn post_message(&self, message: ToWorker);
    /// `worker.ref()` / `worker.unref()`.
    fn set_referenced(&self, referenced: bool);
    /// Stops the thread and returns once it is gone.
    fn terminate(&self);
}

/// What the thread reports.
pub enum WorkerEvent {
    Message(FromWorker),
    Error(String),
    Exit,
}

pub type OnWorkerEvent = Arc<dyn Fn(WorkerEvent) + Send + Sync>;

/// Starts a thread with the id it holds the lock with, and the lock on Windows.
pub type StartWorker =
    Arc<dyn Fn(i32, Option<Arc<WindowsSpawnLock>>, OnWorkerEvent) -> Arc<dyn Worker> + Send + Sync>;

/// What `WorkerChild` emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildEvent {
    Spawn,
    Error(String),
    Exit(Option<i64>, Option<String>),
    Close(Option<i64>, Option<String>),
}

pub type ChildListener = Arc<dyn Fn(&ChildEvent) + Send + Sync>;

/// Work a `WorkerChild` asks for while it is locked, done once it is not.
enum Deferred {
    SyncRef,
    KillTree(i64),
}

#[derive(Default)]
struct Emitted {
    events: Vec<ChildEvent>,
    listeners: Vec<ChildListener>,
}

/// A `WorkerChild` shared between its caller and its worker.
pub struct PooledChild {
    child: Mutex<WorkerChild>,
    deferred: Arc<Mutex<Vec<Deferred>>>,
    emitted: Mutex<Emitted>,
    /// Counts what the worker reported, to wake whoever waits for it.
    reported: watch::Sender<u64>,
    worker: Weak<SpawnWorker>,
}

impl PooledChild {
    /// Runs `f` on the child. Write callbacks run inside it, so they must not use the child.
    pub fn with<T>(&self, f: impl FnOnce(&mut WorkerChild) -> T) -> T {
        let result = f(&mut lock(&self.child));
        let deferred = std::mem::take(&mut *lock(&self.deferred));
        if let Some(worker) = self.worker.upgrade() {
            for work in deferred {
                match work {
                    Deferred::SyncRef => worker.sync_ref(),
                    Deferred::KillTree(pid) => {
                        if let Some(pool) = worker.pool.upgrade() {
                            pool.kill_tree(pid, Box::new(|| {}));
                        }
                    }
                }
            }
        }
        result
    }

    pub fn on(&self, listener: ChildListener) {
        let mut seen = 0;
        loop {
            let event = {
                let mut emitted = lock(&self.emitted);
                match emitted.events.get(seen) {
                    Some(event) => event.clone(),
                    None => {
                        emitted.listeners.push(listener);
                        return;
                    }
                }
            };
            listener(&event);
            seen += 1;
        }
    }

    fn emit(&self, event: ChildEvent) {
        let listeners = {
            let mut emitted = lock(&self.emitted);
            emitted.events.push(event.clone());
            emitted.listeners.clone()
        };
        self.report();
        for listener in listeners {
            listener(&event);
        }
    }

    fn report(&self) {
        self.reported.send_modify(|count| *count += 1);
    }

    async fn first<T>(&self, pick: impl Fn(&ChildEvent) -> Option<T>) -> Option<T> {
        let mut reported = self.reported.subscribe();
        loop {
            reported.borrow_and_update();
            if let Some(found) = lock(&self.emitted).events.iter().find_map(&pick) {
                return Some(found);
            }
            reported.changed().await.ok()?;
        }
    }

    /// Resolves at `spawn`, or fails with a launch's `error`.
    pub async fn spawned(&self) -> Result<(), String> {
        self.first(|event| match event {
            ChildEvent::Spawn => Some(Ok(())),
            ChildEvent::Error(error) => Some(Err(error.clone())),
            _ => None,
        })
        .await
        .unwrap_or(Ok(()))
    }

    /// Resolves at `exit`, or fails with a launch's `error`.
    pub async fn exited(&self) -> Result<(Option<i64>, Option<String>), String> {
        self.spawned().await?;
        let exit = self.first(|event| match event {
            ChildEvent::Exit(code, signal) => Some((*code, signal.clone())),
            _ => None,
        });
        Ok(exit.await.unwrap_or((None, None)))
    }

    /// The next output of `fd`, or `None` at its end.
    pub async fn next(&self, fd: usize) -> Option<Vec<u8>> {
        let mut reported = self.reported.subscribe();
        loop {
            reported.borrow_and_update();
            // Before the data, which an end that follows it must not hide.
            let ended = self.with(|child| {
                child
                    .stdio
                    .get(fd)
                    .and_then(Option::as_ref)
                    .is_none_or(|stream| stream.readable_ended || stream.destroyed)
            });
            let data = self.read(fd);
            if !data.is_empty() {
                return Some(data);
            }
            if ended {
                return None;
            }
            reported.changed().await.ok()?;
        }
    }

    pub async fn write_all(&self, fd: i64, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let (written, result) = watch::channel(None);
        let callback: WriteCallback = Arc::new(move |error: Option<String>| {
            written.send_replace(Some(error));
        });
        self.write(fd, data, callback);
        self.completed(result, Err("write EPIPE".to_string())).await
    }

    pub async fn end(&self, fd: i64) {
        let (finished, result) = watch::channel(None);
        let callback: WriteCallback = Arc::new(move |error: Option<String>| {
            finished.send_replace(Some(error));
        });
        self.with(|child| child.write_final(fd, callback));
        let _ = self.completed(result, Ok(())).await;
    }

    /// Waits for a stream callback, which never comes once the worker is lost.
    async fn completed(
        &self,
        mut result: watch::Receiver<Option<Option<String>>>,
        lost: Result<(), String>,
    ) -> Result<(), String> {
        let completed = async {
            let error = result.wait_for(Option::is_some).await.ok()?.clone()?;
            Some(error.map_or(Ok(()), Err))
        };
        let closed = async {
            let mut reported = self.reported.subscribe();
            loop {
                reported.borrow_and_update();
                let is_closed = self
                    .worker
                    .upgrade()
                    .is_none_or(|worker| worker.closed.load(Ordering::SeqCst));
                if is_closed || reported.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            biased;
            result = completed => result.unwrap_or(lost),
            () = closed => lost,
        }
    }

    pub fn pid(&self) -> Option<i64> {
        self.with(|child| child.pid)
    }

    /// `child.kill()`; Node's default signal is `SIGTERM`.
    pub fn kill(&self) -> bool {
        self.with(|child| child.kill("SIGTERM"))
    }

    pub fn write(&self, fd: i64, chunk: &[u8], callback: WriteCallback) {
        self.with(|child| child.write(fd, chunk, callback));
    }

    /// Takes what `fd` has received, and lets a paused worker stream continue.
    pub fn read(&self, fd: usize) -> Vec<u8> {
        self.with(|child| {
            let data = child
                .stdio
                .get_mut(fd)
                .and_then(Option::as_mut)
                .map(|stream| std::mem::take(&mut stream.buffer))
                .unwrap_or_default();
            let fd = i64::try_from(fd).unwrap_or(-1);
            child.sync_stream(fd);
            child.read(fd);
            data
        })
    }

    fn exit(&self, code: Option<i64>, signal: Option<String>) {
        let first = self.with(|child| {
            let first = !child.exited;
            child.exit(code, signal.clone());
            first
        });
        if first {
            self.emit(ChildEvent::Exit(code, signal));
        }
    }
}

/// The `NodeChildProcess.SpawnOptions` a launch is given.
#[derive(Clone, Default)]
pub struct SpawnOptions {
    /// Everything but `signal`, under Node's names.
    pub rest: Map<String, Value>,
    /// An `AbortSignal`: `true` once aborted.
    pub signal: Option<watch::Receiver<bool>>,
}

fn stdio_kinds(io: Option<&Value>) -> Vec<Option<String>> {
    match io {
        None => vec![Some("pipe".to_string()); 3],
        Some(Value::String(mode)) => vec![Some(mode.clone()); 3],
        Some(Value::Array(modes)) => modes
            .iter()
            .map(|mode| mode.as_str().map(str::to_string))
            .collect(),
        Some(_) => Vec::new(),
    }
}

/// Only the relayed kinds matter to `WorkerChild`.
fn relayed_kind(kind: Option<&str>) -> Option<StdioKind> {
    match kind {
        Some("pipe") => Some("pipe"),
        Some("overlapped") => Some("overlapped"),
        _ => None,
    }
}

fn process_env() -> Value {
    Value::Object(
        std::env::vars_os()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    Value::String(value.to_string_lossy().into_owned()),
                )
            })
            .collect(),
    )
}

#[derive(Default)]
struct WorkerState {
    children: BTreeMap<i64, Arc<PooledChild>>,
    /// Launches sent but not yet answered; the worker is inside CreateProcess for one of them.
    launching: usize,
}

pub struct SpawnWorker {
    worker: OnceLock<Arc<dyn Worker>>,
    state: Mutex<WorkerState>,
    pool: Weak<SpawnWorkerPool>,
    /// The id the lock holds.
    thread_id: i32,
    closed: Arc<AtomicBool>,
}

impl SpawnWorker {
    fn new(pool: &Arc<SpawnWorkerPool>, thread_id: i32) -> Arc<Self> {
        let this = Arc::new(Self {
            worker: OnceLock::new(),
            state: Mutex::default(),
            pool: Arc::downgrade(pool),
            thread_id,
            closed: Arc::new(AtomicBool::new(false)),
        });
        let weak = Arc::downgrade(&this);
        let on: OnWorkerEvent = Arc::new(move |event| {
            let Some(worker) = weak.upgrade() else { return };
            match event {
                WorkerEvent::Message(message) => worker.on_message(message),
                WorkerEvent::Error(error) => worker.fail(&error),
                WorkerEvent::Exit => worker.fail("The process launcher thread exited."),
            }
        });
        let spawn_lock = (pool.platform == "win32").then(|| Arc::clone(&pool.windows_spawn_lock));
        let worker = (pool.start_worker)(thread_id, spawn_lock, on);
        worker.set_referenced(false);
        let _ = this.worker.set(worker);
        this
    }

    fn launching(&self) -> usize {
        lock(&self.state).launching
    }

    fn is_idle(&self) -> bool {
        let state = lock(&self.state);
        state.children.is_empty() && state.launching == 0
    }

    fn post(&self, message: ToWorker) {
        if !self.closed.load(Ordering::SeqCst)
            && let Some(worker) = self.worker.get()
        {
            worker.post_message(message);
        }
    }

    fn spawn(
        self: &Arc<Self>,
        id: i64,
        command: &str,
        args: &[String],
        options: SpawnOptions,
        kills_tree: bool,
    ) -> Arc<PooledChild> {
        let SpawnOptions { mut rest, signal } = options;
        let stdio = stdio_kinds(rest.get("stdio").filter(|io| !io.is_null()));
        let deferred: Arc<Mutex<Vec<Deferred>>> = Arc::default();
        let handle = Arc::new(WorkerHandle {
            post: {
                let worker = Arc::downgrade(self);
                Arc::new(move |message| {
                    if let Some(worker) = worker.upgrade() {
                        worker.post(message);
                    }
                })
            },
            closed: Arc::clone(&self.closed),
            sync_ref: {
                let deferred = Arc::clone(&deferred);
                Arc::new(move || lock(&deferred).push(Deferred::SyncRef))
            },
            kill_tree: {
                let deferred = Arc::clone(&deferred);
                Arc::new(move |pid| lock(&deferred).push(Deferred::KillTree(pid)))
            },
        });
        let kinds: Vec<Option<StdioKind>> = stdio
            .iter()
            .map(|kind| relayed_kind(kind.as_deref()))
            .collect();
        let mut child = WorkerChild::new(handle, id, &kinds);
        child.kills_tree = kills_tree;
        let child = Arc::new(PooledChild {
            child: Mutex::new(child),
            deferred,
            emitted: Mutex::default(),
            reported: watch::Sender::new(0),
            worker: Arc::downgrade(self),
        });
        {
            let mut state = lock(&self.state);
            state.children.insert(id, Arc::clone(&child));
            state.launching += 1;
        }
        self.sync_ref();
        rest.insert("stdio".to_string(), json!(stdio));
        // A worker's process.env is a copy from when it started; children get the server's current one.
        if rest.get("env").is_none_or(Value::is_null) {
            rest.insert("env".to_string(), process_env());
        }
        self.post(ToWorker::Spawn {
            id,
            command: command.to_string(),
            args: args.to_vec(),
            options: Value::Object(rest),
        });
        // An AbortSignal cannot cross to the worker, so this side kills on abort as Node would.
        if let Some(signal) = signal {
            abort_on(signal, &child);
        }
        // The worker was lost between being picked and taking this child.
        if self.closed.load(Ordering::SeqCst) {
            self.fail_children("The process launcher thread exited.");
        }
        child
    }

    fn sync_ref(&self) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let (launching, children) = {
            let state = lock(&self.state);
            (
                state.launching > 0,
                state.children.values().cloned().collect::<Vec<_>>(),
            )
        };
        let referenced = launching || children.iter().any(|child| lock(&child.child).referenced);
        if let Some(worker) = self.worker.get() {
            worker.set_referenced(referenced);
        }
    }

    fn answered(&self) {
        let mut state = lock(&self.state);
        state.launching = state.launching.saturating_sub(1);
    }

    fn on_message(&self, message: FromWorker) {
        let id = match &message {
            FromWorker::Spawn { id, .. }
            | FromWorker::Error { id, .. }
            | FromWorker::Data { id, .. }
            | FromWorker::Written { id, .. }
            | FromWorker::Eof { id, .. }
            | FromWorker::Finished { id, .. }
            | FromWorker::StreamError { id, .. }
            | FromWorker::Exit { id, .. }
            | FromWorker::Close { id } => *id,
        };
        let child = lock(&self.state).children.get(&id).cloned();
        let Some(child) = child else { return };
        self.relay(id, &child, message);
        child.report();
    }

    fn relay(&self, id: i64, child: &PooledChild, message: FromWorker) {
        match message {
            FromWorker::Spawn { pid, .. } => {
                self.answered();
                child.with(|child| {
                    child.spawned = true;
                    child.pid = pid;
                });
                child.emit(ChildEvent::Spawn);
            }
            FromWorker::Error { error, .. } => {
                let unspawned = child.with(|child| {
                    if !child.spawned {
                        child.exited = true;
                    }
                    !child.spawned
                });
                if unspawned {
                    self.answered();
                    self.release(id);
                }
                child.emit(ChildEvent::Error(to_error(&error)));
            }
            FromWorker::Data { fd, data, .. } => child.with(|child| child.on_data(fd, &data)),
            FromWorker::Written { fd, error, .. } => {
                child.with(|child| child.on_written(fd, error));
            }
            FromWorker::Eof { fd, .. } => child.with(|child| child.on_eof(fd)),
            FromWorker::Finished { fd, .. } => child.with(|child| child.on_finished(fd)),
            FromWorker::StreamError { fd, error, .. } => {
                child.with(|child| child.on_stream_error(fd, error));
            }
            FromWorker::Exit { code, signal, .. } => child.exit(code, signal),
            FromWorker::Close { .. } => {
                let (code, signal) =
                    child.with(|child| (child.exit_code, child.signal_code.clone()));
                child.emit(ChildEvent::Close(code, signal));
                self.release(id);
            }
        }
    }

    fn release(&self, id: i64) {
        lock(&self.state).children.remove(&id);
        self.sync_ref();
        if let Some(pool) = self.pool.upgrade() {
            pool.release(self);
        }
    }

    fn fail(&self, error: &str) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        self.close();
        self.fail_children(error);
    }

    fn fail_children(&self, error: &str) {
        let children = std::mem::take(&mut lock(&self.state).children);
        for child in children.into_values() {
            let (exited, spawned, pid) =
                child.with(|child| (child.exited, child.spawned, child.pid));
            if exited {
                child.with(WorkerChild::abandon);
                child.report();
                continue;
            }
            if !spawned {
                child.with(|child| child.exited = true);
                child.emit(ChildEvent::Error(error.to_string()));
                continue;
            }
            // The worker owned the only handle, so try to end the whole tree before reporting the exit.
            let finish = move || {
                child.exit(None, Some("SIGKILL".to_string()));
                child.with(WorkerChild::abandon);
                child.report();
            };
            match (pid, self.pool.upgrade()) {
                (Some(pid), Some(pool)) => pool.kill_tree(pid, Box::new(finish)),
                _ => finish(),
            }
        }
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let pool = self.pool.upgrade();
        if let Some(pool) = &pool {
            lock(&pool.workers).retain(|worker| !std::ptr::eq(Arc::as_ptr(worker), self));
        }
        if let Some(worker) = self.worker.get() {
            worker.terminate();
        }
        // The thread may have died holding the lock: free it so no waiter sleeps on it.
        if let Some(pool) = pool {
            pool.windows_spawn_lock.compare_exchange(self.thread_id, 0);
        }
    }
}

fn abort_on(mut signal: watch::Receiver<bool>, child: &Arc<PooledChild>) {
    if *signal.borrow() {
        child.kill();
        return;
    }
    let child = Arc::downgrade(child);
    tokio::spawn(async move {
        if signal.wait_for(|aborted| *aborted).await.is_ok()
            && let Some(child) = child.upgrade()
        {
            // Does nothing once the child has exited.
            child.kill();
        }
    });
}

pub(super) type Done = Box<dyn FnOnce() + Send>;

pub struct SpawnWorkerPool {
    workers: Mutex<Vec<Arc<SpawnWorker>>>,
    platform: String,
    next_id: AtomicI64,
    windows_spawn_lock: Arc<WindowsSpawnLock>,
    start_worker: StartWorker,
    /// `process.kill(pid, "SIGKILL")`, ignoring failure.
    kill_pid: Arc<dyn Fn(i64) + Send + Sync>,
    this: Weak<SpawnWorkerPool>,
}

impl SpawnWorkerPool {
    /// A pool of real launcher threads. Every one of them shares the spawn lock.
    pub fn live(platform: &str) -> Arc<Self> {
        static WINDOWS_SPAWN_LOCK: OnceLock<Arc<WindowsSpawnLock>> = OnceLock::new();
        Self::with_lock(
            platform,
            start_thread_worker(),
            Arc::new(kill_pid),
            Arc::clone(WINDOWS_SPAWN_LOCK.get_or_init(Arc::default)),
        )
    }

    pub fn new(
        platform: &str,
        start_worker: StartWorker,
        kill_pid: Arc<dyn Fn(i64) + Send + Sync>,
    ) -> Arc<Self> {
        Self::with_lock(platform, start_worker, kill_pid, Arc::default())
    }

    fn with_lock(
        platform: &str,
        start_worker: StartWorker,
        kill_pid: Arc<dyn Fn(i64) + Send + Sync>,
        windows_spawn_lock: Arc<WindowsSpawnLock>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            workers: Mutex::default(),
            platform: platform.to_string(),
            next_id: AtomicI64::new(0),
            windows_spawn_lock,
            start_worker,
            kill_pid,
            this: this.clone(),
        })
    }

    pub fn spawn(&self, command: &str, args: &[String], options: SpawnOptions) -> Arc<PooledChild> {
        self.spawn_child(command, args, options, false)
    }

    fn spawn_child(
        &self,
        command: &str,
        args: &[String],
        options: SpawnOptions,
        kills_tree: bool,
    ) -> Arc<PooledChild> {
        let worker = self.pick();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        worker.spawn(id, command, args, options, kills_tree)
    }

    fn pick(&self) -> Arc<SpawnWorker> {
        let mut workers = lock(&self.workers);
        // A worker inside CreateProcess cannot start another launch until it returns.
        if let Some(worker) = workers.iter().find(|candidate| candidate.launching() == 0) {
            return Arc::clone(worker);
        }
        if workers.len() >= MAX_WORKERS
            && let Some(worker) = workers.iter().min_by_key(|candidate| candidate.launching())
        {
            return Arc::clone(worker);
        }
        let worker = self.add();
        workers.push(Arc::clone(&worker));
        worker
    }

    fn add(&self) -> Arc<SpawnWorker> {
        // Process-wide, because pools share the lock it is held with.
        static NEXT_THREAD_ID: AtomicI64 = AtomicI64::new(0);
        let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst) + 1;
        let pool = self.this.upgrade().unwrap_or_else(|| {
            // Only reachable while the pool is being dropped; the worker then has no pool to serve.
            Self::with_lock(
                &self.platform,
                Arc::clone(&self.start_worker),
                Arc::clone(&self.kill_pid),
                Arc::clone(&self.windows_spawn_lock),
            )
        });
        SpawnWorker::new(&pool, i32::try_from(thread_id).unwrap_or(i32::MAX))
    }

    pub(super) fn kill_tree(&self, pid: i64, done: Done) {
        if self.platform != "win32" {
            (self.kill_pid)(pid);
            done();
            return;
        }
        // `error` and `exit` may both arrive; only the first settles it.
        let done = Mutex::new(Some(done));
        let kill_pid = Arc::clone(&self.kill_pid);
        let finish = move |killed: bool| {
            let Some(done) = lock(&done).take() else {
                return;
            };
            // As Effect's own kill does when taskkill fails, end at least the direct child.
            if !killed {
                kill_pid(pid);
            }
            done();
        };
        let options = json!({ "stdio": "ignore", "windowsHide": true });
        self.spawn(
            &windows_system32_path(&|name| std::env::var(name).ok(), "taskkill.exe"),
            &["/pid".into(), pid.to_string(), "/T".into(), "/F".into()],
            SpawnOptions {
                rest: options.as_object().cloned().unwrap_or_default(),
                signal: None,
            },
        )
        .on(Arc::new(move |event| match event {
            ChildEvent::Error(_) => finish(false),
            ChildEvent::Exit(code, _) => finish(*code == Some(0)),
            ChildEvent::Spawn | ChildEvent::Close(..) => {}
        }));
    }

    fn release(&self, worker: &SpawnWorker) {
        if !worker.is_idle() {
            return;
        }
        let idle = lock(&self.workers)
            .iter()
            .filter(|candidate| candidate.is_idle())
            .count();
        if idle > MAX_IDLE_WORKERS {
            worker.close();
        }
    }

    pub fn close(&self) {
        let workers = lock(&self.workers).clone();
        for worker in workers {
            worker.close();
        }
    }
}

/// A piped `child_process.spawn` for Windows launches outside Effect's spawner.
pub fn spawn_piped(command: &str, args: &[String], options: SpawnOptions) -> Arc<PooledChild> {
    static SHARED_POOL: OnceLock<Arc<SpawnWorkerPool>> = OnceLock::new();
    // The TS is Windows only; elsewhere this ends the child itself.
    let platform = if cfg!(windows) { "win32" } else { "linux" };
    let pool = SHARED_POOL.get_or_init(|| SpawnWorkerPool::live(platform));
    spawn_piped_in(pool, command, args, options)
}

fn spawn_piped_in(
    shared_pool: &SpawnWorkerPool,
    command: &str,
    args: &[String],
    mut options: SpawnOptions,
) -> Arc<PooledChild> {
    options
        .rest
        .insert("stdio".to_string(), json!(["pipe", "pipe", "pipe"]));
    // Windows has no process groups: ending only the CLI leaves its background shells running.
    shared_pool.spawn_child(command, args, options, true)
}

/// Which spawner `layerServer` provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSpawner {
    /// `layer`: a [`SpawnWorkerPool`], closed with its scope.
    Workers,
    /// `NodeChildProcessSpawner.layer`.
    Native,
}

/// Workers on Windows, and on Linux where `NonBlockingSpawner` has no GNU `env -C` to use.
pub fn layer_server(platform: &str, supports_env_chdir: impl FnOnce() -> bool) -> ServerSpawner {
    if platform == "win32" || (platform == "linux" && !supports_env_chdir()) {
        ServerSpawner::Workers
    } else {
        ServerSpawner::Native
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::SerializedError;
    use super::*;

    #[derive(Default)]
    struct FakeWorker {
        posts: Mutex<Vec<ToWorker>>,
        referenced: AtomicBool,
        terminated: AtomicBool,
    }
    impl Worker for FakeWorker {
        fn post_message(&self, message: ToWorker) {
            lock(&self.posts).push(message);
        }
        fn set_referenced(&self, referenced: bool) {
            self.referenced.store(referenced, Ordering::SeqCst);
        }
        fn terminate(&self) {
            self.terminated.store(true, Ordering::SeqCst);
        }
    }

    type Started = Arc<Mutex<Vec<(Arc<FakeWorker>, OnWorkerEvent, bool)>>>;

    struct Harness {
        pool: Arc<SpawnWorkerPool>,
        started: Started,
        killed: Arc<Mutex<Vec<i64>>>,
    }

    impl Harness {
        fn new(platform: &str) -> Self {
            let started: Started = Arc::default();
            let killed: Arc<Mutex<Vec<i64>>> = Arc::default();
            let pool = SpawnWorkerPool::new(
                platform,
                {
                    let started = Arc::clone(&started);
                    Arc::new(move |_, spawn_lock, on| {
                        let worker = Arc::new(FakeWorker::default());
                        lock(&started).push((worker.clone(), on, spawn_lock.is_some()));
                        worker
                    })
                },
                {
                    let killed = Arc::clone(&killed);
                    Arc::new(move |pid| lock(&killed).push(pid))
                },
            );
            Self {
                pool,
                started,
                killed,
            }
        }
        fn worker(&self, index: usize) -> Arc<FakeWorker> {
            lock(&self.started)[index].0.clone()
        }
        fn emit(&self, index: usize, event: WorkerEvent) {
            let on = lock(&self.started)[index].1.clone();
            on(event);
        }
        fn message(&self, index: usize, message: FromWorker) {
            self.emit(index, WorkerEvent::Message(message));
        }
        fn count(&self) -> usize {
            lock(&self.started).len()
        }
        fn spawn(&self) -> Arc<PooledChild> {
            self.pool.spawn("node", &[], SpawnOptions::default())
        }
    }

    fn record(child: &PooledChild) -> Arc<Mutex<Vec<ChildEvent>>> {
        let events: Arc<Mutex<Vec<ChildEvent>>> = Arc::default();
        let sink = Arc::clone(&events);
        child.on(Arc::new(move |event| lock(&sink).push(event.clone())));
        events
    }

    fn exit(id: i64, code: i64) -> FromWorker {
        FromWorker::Exit {
            id,
            code: Some(code),
            signal: None,
        }
    }

    // TS: "runs children on a launcher thread where the server thread would wait on them"
    #[test]
    fn runs_children_on_a_launcher_thread_where_the_server_thread_would_wait_on_them() {
        for (platform, has_env_chdir, on_server_thread) in [
            ("win32", true, false),
            ("linux", true, true),
            ("linux", false, false),
        ] {
            assert_eq!(
                layer_server(platform, || has_env_chdir) == ServerSpawner::Native,
                on_server_thread
            );
        }
    }

    #[test]
    fn relays_a_launch_from_spawn_to_close() {
        let harness = Harness::new("win32");
        let mut options = SpawnOptions::default();
        options.rest.insert("env".into(), json!({ "A": "1" }));
        let child = harness.pool.spawn("node", &["-e".into()], options);
        let worker = harness.worker(0);
        assert!(lock(&harness.started)[0].2, "Windows workers share a lock");
        assert!(worker.referenced.load(Ordering::SeqCst));
        assert_eq!(
            lock(&worker.posts)[0],
            ToWorker::Spawn {
                id: 1,
                command: "node".into(),
                args: vec!["-e".into()],
                options: json!({ "env": { "A": "1" }, "stdio": ["pipe", "pipe", "pipe"] }),
            }
        );
        let events = record(&child);
        harness.message(
            0,
            FromWorker::Spawn {
                id: 1,
                pid: Some(9),
            },
        );
        assert_eq!(child.pid(), Some(9));
        harness.message(
            0,
            FromWorker::Data {
                id: 1,
                fd: 1,
                data: b"ready".to_vec(),
            },
        );
        assert_eq!(child.read(1), b"ready");
        assert!(child.read(1).is_empty());
        harness.message(0, exit(1, 23));
        harness.message(0, FromWorker::Close { id: 1 });
        assert_eq!(
            *lock(&events),
            [
                ChildEvent::Spawn,
                ChildEvent::Exit(Some(23), None),
                ChildEvent::Close(Some(23), None)
            ]
        );
        assert_eq!(*lock(&record(&child)), *lock(&events), "late listeners");
        assert!(!worker.referenced.load(Ordering::SeqCst));
        assert!(!worker.terminated.load(Ordering::SeqCst));
    }

    // TS: "reports launch errors and exit codes, and keeps launching after either"
    #[test]
    fn a_launch_error_leaves_the_worker_usable() {
        let harness = Harness::new("win32");
        let events = record(&harness.spawn());
        harness.message(
            0,
            FromWorker::Error {
                id: 1,
                error: SerializedError::new("spawn ENOENT"),
            },
        );
        assert_eq!(*lock(&events), [ChildEvent::Error("spawn ENOENT".into())]);
        harness.spawn();
        assert_eq!(harness.count(), 1);
    }

    #[test]
    fn spreads_launches_and_retires_idle_workers() {
        let harness = Harness::new("win32");
        for _ in 0..5 {
            harness.spawn();
        }
        assert_eq!(harness.count(), MAX_WORKERS);
        assert_eq!(lock(&harness.worker(0).posts).len(), 2);
        for (index, id) in [(1, 2), (2, 3)] {
            harness.message(index, FromWorker::Spawn { id, pid: Some(id) });
            harness.message(index, exit(id, 0));
            harness.message(index, FromWorker::Close { id });
        }
        assert!(!harness.worker(1).terminated.load(Ordering::SeqCst));
        assert!(harness.worker(2).terminated.load(Ordering::SeqCst));
        harness.pool.close();
        assert!(harness.worker(0).terminated.load(Ordering::SeqCst));
        assert!(lock(&harness.pool.workers).is_empty());
    }

    #[test]
    fn a_lost_worker_ends_its_children() {
        let harness = Harness::new("linux");
        let running = record(&harness.spawn());
        harness.message(
            0,
            FromWorker::Spawn {
                id: 1,
                pid: Some(9),
            },
        );
        let waiting = record(&harness.spawn());
        harness.emit(0, WorkerEvent::Exit);
        assert_eq!(*lock(&harness.killed), [9]);
        assert_eq!(
            *lock(&running),
            [
                ChildEvent::Spawn,
                ChildEvent::Exit(None, Some("SIGKILL".into()))
            ]
        );
        assert_eq!(
            *lock(&waiting),
            [ChildEvent::Error(
                "The process launcher thread exited.".into()
            )]
        );
    }

    #[test]
    fn a_dead_worker_does_not_keep_the_spawn_lock() {
        let harness = Harness::new("win32");
        harness.spawn();
        let spawn_lock = &harness.pool.windows_spawn_lock;
        let holder = lock(&harness.pool.workers)[0].thread_id;
        assert_eq!(spawn_lock.compare_exchange(0, holder), 0);
        assert_eq!(spawn_lock.owner(), holder);
        harness.emit(0, WorkerEvent::Error("boom".into()));
        assert_eq!(spawn_lock.owner(), 0);
    }

    // TS: "kills running commands, detached or not, and on scope interruption"
    #[tokio::test]
    async fn an_abort_signal_kills_the_child() {
        let harness = Harness::new("linux");
        for aborted_at_start in [true, false] {
            let (abort, signal) = watch::channel(aborted_at_start);
            let child = harness.pool.spawn(
                "node",
                &[],
                SpawnOptions {
                    signal: Some(signal),
                    ..SpawnOptions::default()
                },
            );
            abort.send_replace(true);
            while !child.with(|child| child.killed) {
                tokio::task::yield_now().await;
            }
        }
    }

    #[test]
    fn a_piped_child_is_killed_with_its_tree_on_windows() {
        for (code, killed) in [(0, vec![]), (1, vec![9])] {
            let harness = Harness::new("win32");
            let child = spawn_piped_in(&harness.pool, "node", &[], SpawnOptions::default());
            harness.message(
                0,
                FromWorker::Spawn {
                    id: 1,
                    pid: Some(9),
                },
            );
            assert!(child.kill());
            let post = lock(&harness.worker(0).posts)[1].clone();
            let ToWorker::Spawn { command, args, .. } = post else {
                panic!("expected taskkill");
            };
            assert!(command.ends_with("taskkill.exe"));
            assert_eq!(args, ["/pid", "9", "/T", "/F"]);
            harness.message(0, exit(2, code));
            assert_eq!(*lock(&harness.killed), killed);
        }
    }
}

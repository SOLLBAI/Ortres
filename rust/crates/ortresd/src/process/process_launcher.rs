#![allow(dead_code)]

//! Port of `apps/server/src/process/ProcessLauncher.ts` (397 lines).
//!
//! The launcher helper is this executable again, reached over a Unix socket which
//! also carries each child's pipes (`process_launcher_worker.rs`). That transport
//! is injected as [`LauncherHost`]; everything that decides when to launch, host, time out,
//! kill or fall back is here. A `HostedChild` reports `spawn`, `error` and
//! `exit` through `spawned()` and `exited()` instead of event listeners.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::non_blocking_spawner::{NonBlockingSpawner, PlatformError, StandardCommand};

// A launcher that misses either is treated as hung; neither happens to a healthy one.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const SPAWN_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `NodeChildProcess.SpawnOptions["stdio"]`: one mode for all three, or one per fd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Stdio {
    All(Option<String>),
    Each(Vec<Option<String>>),
}

/// The `NodeChildProcess.SpawnOptions` fields sent to the launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    pub stdio: Stdio,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detached: Option<bool>,
}

/// `LauncherSpawnRequest` from `processLauncherWorker.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "spawn")]
pub struct LauncherSpawnRequest {
    pub id: u64,
    pub command: String,
    pub args: Vec<String>,
    pub options: SpawnOptions,
}

/// `LauncherError` from `processLauncherWorker.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LauncherError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errno: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syscall: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl LauncherError {
    fn new(message: &str) -> Self {
        Self {
            message: message.to_string(),
            ..Self::default()
        }
    }
}

/// `LauncherEvent` from `processLauncherWorker.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum LauncherEvent {
    Ready,
    Pid {
        id: u64,
        pid: i64,
    },
    Stdio {
        id: u64,
        fd: usize,
    },
    Spawn {
        id: u64,
    },
    Exit {
        id: u64,
        code: Option<i64>,
        signal: Option<String>,
    },
    Error {
        id: u64,
        error: LauncherError,
    },
}

pub type SocketIo<'a> = Pin<Box<dyn Future<Output = io::Result<usize>> + Send + 'a>>;

/// A pipe the launcher handed over (`NodeNet.Socket`).
pub trait Socket: Send + Sync {
    /// Reads what is there; 0 at the end and once destroyed.
    fn read<'a>(&'a self, buffer: &'a mut [u8]) -> SocketIo<'a>;
    /// Writes a first part of `bytes`; fails once destroyed.
    fn write<'a>(&'a self, bytes: &'a [u8]) -> SocketIo<'a>;
    fn destroy(&self);
    /// Drains and discards output nobody reads.
    fn resume(&self);
}

/// The launcher's own process (`Launcher.worker`).
pub trait Worker: Send + Sync {
    fn pid(&self) -> Option<i64>;
    fn send(&self, request: LauncherSpawnRequest) -> Result<(), String>;
    fn connected(&self) -> bool;
    fn disconnect(&self);
    fn kill(&self, signal: &str);
    /// Whether the channel keeps the server alive (`channel.ref()` / `channel.unref()`).
    fn set_channel_referenced(&self, referenced: bool);
}

/// What the launcher's process reports back.
pub enum WorkerMessage {
    Message(LauncherEvent, Option<Arc<dyn Socket>>),
    /// `error`, `disconnect` or `exit`.
    Closed,
}

pub type OnWorkerMessage = Arc<dyn Fn(WorkerMessage) + Send + Sync>;

/// How the launcher process is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub executable_path: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: HashMap<String, String>,
}

/// Node process primitives: starting the launcher, `process.kill`, and `process` state.
pub trait LauncherHost: Send + Sync {
    /// `None` when spawning throws.
    fn start(&self, command: LaunchCommand, on: OnWorkerMessage) -> Option<Arc<dyn Worker>>;
    /// `process.kill(pid, signal)`; a negative pid is a process group. `false` when it throws.
    fn kill(&self, pid: i64, signal: &str) -> bool;
    fn env(&self) -> HashMap<String, String>;
    fn cwd(&self) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChildPhase {
    Waiting,
    Started,
    Failed(LauncherError),
    Exited(Option<i64>, Option<String>),
}

struct ChildState {
    pid: Option<i64>,
    exit_code: Option<i64>,
    signal_code: Option<String>,
    stdio: Vec<Option<Arc<dyn Socket>>>,
    /// Output fds whose stream somebody has taken to read.
    read: Vec<usize>,
    referenced: bool,
    /// Its pipes are handed over and the native spawner owns it.
    started: bool,
    /// No longer awaited: its spawn failed, timed out or it exited.
    settled: bool,
}

/// A child of the launcher, presented to the native spawner as a child process.
pub struct HostedChild {
    launcher: Weak<Launcher>,
    /// The fds requested as pipes, each of which must arrive before the child counts as started.
    pipes: Vec<usize>,
    state: Mutex<ChildState>,
    phase: watch::Sender<ChildPhase>,
}

impl HostedChild {
    fn new(launcher: &Arc<Launcher>, stdio: &Stdio) -> Self {
        Self {
            launcher: Arc::downgrade(launcher),
            pipes: stdio_modes(stdio)
                .iter()
                .enumerate()
                .filter(|(_, mode)| is_pipe(mode.as_deref()))
                .map(|(fd, _)| fd)
                .collect(),
            state: Mutex::new(ChildState {
                pid: None,
                exit_code: None,
                signal_code: None,
                stdio: Vec::new(),
                read: Vec::new(),
                referenced: true,
                started: false,
                settled: false,
            }),
            phase: watch::Sender::new(ChildPhase::Waiting),
        }
    }

    pub fn pid(&self) -> Option<i64> {
        lock(&self.state).pid
    }

    /// The pipe for `fd`, also once the child has exited: what it printed waits there. Taking an
    /// output pipe means its owner reads it.
    pub fn stdio(&self, fd: usize) -> Option<Arc<dyn Socket>> {
        let mut state = lock(&self.state);
        let socket = state.stdio.get(fd).cloned().flatten();
        if socket.is_some() {
            state.read.push(fd);
        }
        socket
    }

    /// Resolves at the `spawn` event, or fails with the `error` event.
    pub async fn spawned(&self) -> Result<(), LauncherError> {
        let mut phase = self.phase.subscribe();
        let settled = phase
            .wait_for(|phase| *phase != ChildPhase::Waiting)
            .await
            .map(|phase| phase.clone());
        match settled {
            Ok(ChildPhase::Failed(error)) => Err(error),
            _ => Ok(()),
        }
    }

    /// Resolves with the code and signal of the `exit` event.
    pub async fn exited(&self) -> Result<(Option<i64>, Option<String>), LauncherError> {
        let mut phase = self.phase.subscribe();
        let settled = phase
            .wait_for(|phase| matches!(phase, ChildPhase::Failed(_) | ChildPhase::Exited(..)))
            .await
            .map(|phase| phase.clone());
        match settled {
            Ok(ChildPhase::Exited(code, signal)) => Ok((code, signal)),
            Ok(ChildPhase::Failed(error)) => Err(error),
            _ => Ok((None, None)),
        }
    }

    /// Sends `signal`; `SIGTERM` is Node's default.
    pub fn kill(&self, signal: &str) -> bool {
        let pid = {
            let state = lock(&self.state);
            if state.exit_code.is_some() || state.signal_code.is_some() {
                return false;
            }
            state.pid
        };
        match (pid, self.launcher.upgrade()) {
            (Some(pid), Some(launcher)) => launcher.host.kill(pid, signal),
            _ => false,
        }
    }

    pub fn set_ref(&self) {
        self.set_referenced(true);
    }

    pub fn unref(&self) {
        self.set_referenced(false);
    }

    fn set_referenced(&self, referenced: bool) {
        lock(&self.state).referenced = referenced;
        if let Some(launcher) = self.launcher.upgrade() {
            sync_ref(&launcher);
        }
    }

    fn fail(&self, error: LauncherError) {
        lock(&self.state).settled = true;
        self.phase.send_replace(ChildPhase::Failed(error));
    }

    fn exit(&self, code: Option<i64>, signal: Option<String>) {
        let stdin = {
            let mut state = lock(&self.state);
            state.settled = true;
            state.exit_code = code;
            state.signal_code.clone_from(&signal);
            state.stdio.first().cloned().flatten()
        };
        // Node destroys stdin at exit.
        if let Some(stdin) = stdin {
            stdin.destroy();
        }
        self.phase.send_replace(ChildPhase::Exited(code, signal));
    }

    fn destroy_stdio(&self) {
        let sockets = lock(&self.state).stdio.clone();
        for socket in sockets.into_iter().flatten() {
            socket.destroy();
        }
    }
}

/// Node drains output nobody reads at `exit`, so pipes never hold what the child left running.
/// Here `spawn` and `exit` can both arrive before the owner has run and could take its pipes, so
/// only an owner that is gone counts as nobody.
impl Drop for HostedChild {
    fn drop(&mut self) {
        let state = lock(&self.state);
        for fd in [1, 2] {
            if !state.read.contains(&fd)
                && let Some(Some(output)) = state.stdio.get(fd)
            {
                output.resume();
            }
        }
    }
}

fn stdio_modes(stdio: &Stdio) -> Vec<Option<String>> {
    match stdio {
        Stdio::All(mode) => vec![mode.clone(); 3],
        Stdio::Each(modes) => modes.clone(),
    }
}

fn is_pipe(mode: Option<&str>) -> bool {
    matches!(mode, None | Some("pipe" | "overlapped"))
}

// The launcher's own stdin and stdout are /dev/null, so only pipes and "ignore" mean the same there.
fn is_hostable(stdio: &Stdio) -> bool {
    stdio_modes(stdio)
        .iter()
        .all(|mode| is_pipe(mode.as_deref()) || mode.as_deref() == Some("ignore"))
}

struct Launcher {
    host: Arc<dyn LauncherHost>,
    worker: OnceLock<Arc<dyn Worker>>,
    children: Mutex<HashMap<u64, Arc<HostedChild>>>,
    ready: watch::Sender<Option<bool>>,
    closed: AtomicBool,
    /// Counts messages from the launcher, so a slow server is not mistaken for a hung launcher.
    heard: AtomicU64,
}

impl Launcher {
    fn is_ready_done(&self) -> bool {
        self.ready.borrow().is_some()
    }

    fn finish_ready(&self, ready: bool) {
        self.ready.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(ready);
            }
            first
        });
    }
}

fn sync_ref(launcher: &Launcher) {
    let referenced = lock(&launcher.children)
        .values()
        .any(|child| lock(&child.state).referenced);
    if let Some(worker) = launcher.worker.get() {
        worker.set_channel_referenced(referenced);
    }
}

fn kill_group(host: &dyn LauncherHost, pid: i64) {
    // `false` means the group is already gone.
    host.kill(-pid, "SIGKILL");
}

/// `module_file` is the running server module (`import.meta.url`).
pub fn launcher_arguments(is_executable: bool, module_file: &Path) -> Vec<String> {
    // A single executable has no sibling script, so it hosts the launcher as a hidden subcommand.
    if is_executable {
        return vec!["__process-launcher".to_string()];
    }
    let directory = module_file.parent().unwrap_or(Path::new(""));
    if module_file.extension().is_some_and(|ext| ext == "ts") {
        let source = directory.parent().unwrap_or(Path::new(""));
        vec![
            "--experimental-strip-types".to_string(),
            source
                .join("process-launcher.ts")
                .to_string_lossy()
                .into_owned(),
        ]
    } else {
        vec![
            directory
                .join("process-launcher.mjs")
                .to_string_lossy()
                .into_owned(),
        ]
    }
}

struct Current {
    launcher: Option<Arc<Launcher>>,
    // A launcher that never starts will not start next time either; stop forking for it.
    unavailable: bool,
    warned: bool,
    shut_down: bool,
    next_id: u64,
}

struct Shared {
    host: Arc<dyn LauncherHost>,
    executable_path: String,
    args: Vec<String>,
    reply_timeout: Duration,
    current: Mutex<Current>,
}

/// Who ran the command.
pub enum Spawned<Handle> {
    Hosted(Arc<HostedChild>),
    Fallback(Handle),
}

/// Launches commands through the helper on Linux, and exposes its PID so callers such as port
/// discovery can recognize direct children spawned through the helper instead of from the server.
pub struct ProcessLauncher {
    shared: Option<Arc<Shared>>,
    hosted: NonBlockingSpawner,
}

// On Linux, libuv forks the whole server for every spawn and blocks the event loop while the
// kernel copies its page tables, so commands are launched by a small long-lived helper instead.
// The helper passes each child's pipes back, so the native spawner keeps all of its semantics.
/// `hosted` keeps a hung cwd or PATH entry from stalling the launcher, and with it every command.
pub fn make(
    platform: &str,
    host: Arc<dyn LauncherHost>,
    executable_path: String,
    args: Vec<String>,
    hosted: NonBlockingSpawner,
    reply_timeout: Duration,
) -> ProcessLauncher {
    let shared = (platform == "linux").then(|| {
        Arc::new(Shared {
            host,
            executable_path,
            args,
            reply_timeout,
            current: Mutex::new(Current {
                launcher: None,
                unavailable: false,
                warned: false,
                shut_down: false,
                next_id: 0,
            }),
        })
    });
    // Start while the server is still small; the launcher's own fork is the last full-size one.
    if let Some(shared) = &shared {
        launch(shared);
    }
    ProcessLauncher { shared, hosted }
}

impl ProcessLauncher {
    pub fn current_pid(&self) -> Option<i64> {
        let shared = self.shared.as_ref()?;
        let launcher = lock(&shared.current).launcher.clone()?;
        launcher.worker.get()?.pid()
    }

    /// Hosts `command` when the launcher is ready, and otherwise runs `fallback` with it.
    #[allow(clippy::result_large_err)]
    pub async fn spawn<Handle, Fallback, Fut>(
        &self,
        command: &StandardCommand,
        stdio: Stdio,
        detached: Option<bool>,
        fallback: Fallback,
    ) -> Result<Spawned<Handle>, PlatformError>
    where
        Fallback: FnOnce(StandardCommand) -> Fut,
        Fut: Future<Output = Result<Handle, PlatformError>>,
    {
        let Some(shared) = &self.shared else {
            return fallback(command.clone()).await.map(Spawned::Fallback);
        };
        if !is_ready(shared).await {
            return fallback(command.clone()).await.map(Spawned::Fallback);
        }
        let prepared = if self.hosted.is_active() {
            self.hosted.prepare_standard(command).await?
        } else {
            command.clone()
        };
        if let Some(description) = find_nul_character(&prepared) {
            return Err(PlatformError {
                tag: "BadArgument".to_string(),
                module: "ChildProcess".to_string(),
                method: "spawn".to_string(),
                path_or_descriptor: String::new(),
                syscall: None,
                cause: Some(serde_json::Value::String(description)),
            });
        }
        let options = SpawnOptions {
            cwd: prepared.options.cwd.clone(),
            env: child_env(shared.host.as_ref(), &prepared),
            stdio,
            shell: prepared.options.shell.as_ref().map(|shell| {
                shell.path().map_or_else(
                    || serde_json::Value::Bool(shell.as_bool()),
                    |path| serde_json::Value::String(path.to_string()),
                )
            }),
            detached,
        };
        match spawn_process(shared, &prepared.command, &prepared.args, options) {
            Some(child) => Ok(Spawned::Hosted(child)),
            None => fallback(prepared).await.map(Spawned::Fallback),
        }
    }

    /// The scope finalizer.
    pub fn shut_down(&self) {
        let Some(shared) = &self.shared else { return };
        let launcher = {
            let mut current = lock(&shared.current);
            current.shut_down = true;
            current.launcher.clone()
        };
        if let Some(launcher) = launcher {
            close(shared, &launcher, false);
        }
    }
}

impl Drop for ProcessLauncher {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// `findNulCharacter` of Effect's spawner. Names the value and never quotes it.
fn find_nul_character(command: &StandardCommand) -> Option<String> {
    if command.command.contains('\0') {
        return Some("The command contains a NUL character".to_string());
    }
    if let Some(index) = command.args.iter().position(|arg| arg.contains('\0')) {
        return Some(format!("Argument {} contains a NUL character", index + 1));
    }
    let env = command.options.env.iter().flatten();
    env.filter(|(_, value)| value.as_ref().is_some_and(|value| value.contains('\0')))
        .map(|(name, _)| format!("The environment variable {name} contains a NUL character"))
        .next()
}

/// Effect's spawner merges `env` over the server's environment only with `extendEnv`.
fn child_env(
    host: &dyn LauncherHost,
    command: &StandardCommand,
) -> Option<HashMap<String, String>> {
    let given = command.options.env.as_ref()?;
    let mut env = if command.options.extend_env == Some(true) {
        host.env()
    } else {
        HashMap::new()
    };
    for (key, value) in given {
        match value {
            Some(value) => env.insert(key.clone(), value.clone()),
            None => env.remove(key),
        };
    }
    Some(env)
}

fn close(shared: &Shared, launcher: &Arc<Launcher>, hung: bool) {
    if launcher.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    let ready = launcher.is_ready_done();
    {
        let mut current = lock(&shared.current);
        if current
            .launcher
            .as_ref()
            .is_some_and(|candidate| Arc::ptr_eq(candidate, launcher))
        {
            current.launcher = None;
        }
        if !ready {
            current.unavailable = true;
        }
    }
    launcher.finish_ready(false);
    let error = LauncherError::new(if hung {
        "The process launcher did not respond."
    } else {
        "The process launcher exited."
    });
    let children: Vec<Arc<HostedChild>> = lock(&launcher.children)
        .drain()
        .map(|(_, child)| child)
        .collect();
    for child in children {
        let (settled, started, pid) = {
            let state = lock(&child.state);
            (state.settled, state.started, state.pid)
        };
        if settled {
            continue;
        }
        if let Some(pid) = pid {
            kill_group(launcher.host.as_ref(), pid);
        }
        if started {
            child.exit(None, Some("SIGKILL".to_string()));
        } else {
            child.destroy_stdio();
            child.fail(error.clone());
        }
    }
    let Some(worker) = launcher.worker.get() else {
        return;
    };
    if worker.connected() {
        worker.disconnect();
    }
    // A started launcher kills its children and exits once disconnected; a hung one never reads that.
    if hung || !ready {
        worker.kill("SIGKILL");
    }
}

fn on_event(launcher: &Launcher, event: LauncherEvent, socket: Option<Arc<dyn Socket>>) {
    launcher.heard.fetch_add(1, Ordering::SeqCst);
    let id = match &event {
        LauncherEvent::Ready => {
            launcher.finish_ready(true);
            return;
        }
        LauncherEvent::Pid { id, .. }
        | LauncherEvent::Stdio { id, .. }
        | LauncherEvent::Spawn { id }
        | LauncherEvent::Exit { id, .. }
        | LauncherEvent::Error { id, .. } => *id,
    };
    let child = lock(&launcher.children).get(&id).cloned();
    let Some(child) = child else {
        if let Some(socket) = socket {
            socket.destroy();
        }
        return;
    };
    match event {
        LauncherEvent::Ready => {}
        LauncherEvent::Stdio { fd, .. } => {
            let Some(socket) = socket else { return };
            // A child asks for a handful of fds; anything else is a corrupt message.
            let mut state = lock(&child.state);
            if state.settled || !child.pipes.contains(&fd) {
                drop(state);
                socket.destroy();
                return;
            }
            if state.stdio.len() <= fd {
                state.stdio.resize_with(fd + 1, || None);
            }
            state.stdio[fd] = Some(socket);
        }
        LauncherEvent::Pid { pid, .. } => lock(&child.state).pid = Some(pid),
        LauncherEvent::Spawn { .. } => {
            let (missing, pid) = {
                let mut state = lock(&child.state);
                let missing = child
                    .pipes
                    .iter()
                    .any(|fd| state.stdio.get(*fd).is_none_or(Option::is_none));
                state.started = !missing;
                (missing, state.pid)
            };
            // A lost handle would otherwise read as a command that printed nothing.
            if missing {
                if let Some(pid) = pid {
                    kill_group(launcher.host.as_ref(), pid);
                }
                child.destroy_stdio();
                child.fail(LauncherError::new(
                    "The process launcher did not hand over the command's pipes.",
                ));
                return;
            }
            child.phase.send_replace(ChildPhase::Started);
        }
        LauncherEvent::Exit { code, signal, .. } => {
            lock(&launcher.children).remove(&id);
            sync_ref(launcher);
            let settled = lock(&child.state).settled;
            if !settled {
                child.exit(code, signal);
            }
        }
        LauncherEvent::Error { error, .. } => {
            let ignored = {
                let state = lock(&child.state);
                state.pid.is_some() || state.settled
            };
            if ignored {
                return;
            }
            lock(&launcher.children).remove(&id);
            sync_ref(launcher);
            child.fail(error);
        }
    }
}

fn launch(shared: &Arc<Shared>) -> Option<Arc<Launcher>> {
    let launcher = {
        let mut current = lock(&shared.current);
        if current.unavailable || current.shut_down {
            return None;
        }
        if let Some(launcher) = &current.launcher {
            return Some(Arc::clone(launcher));
        }
        let launcher = Arc::new(Launcher {
            host: Arc::clone(&shared.host),
            worker: OnceLock::new(),
            children: Mutex::new(HashMap::new()),
            ready: watch::Sender::new(None),
            closed: AtomicBool::new(false),
            heard: AtomicU64::new(0),
        });
        current.launcher = Some(Arc::clone(&launcher));
        launcher
    };
    let mut env = shared.host.env();
    env.insert("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string());
    env.remove("NODE_OPTIONS");
    // `node --watch` children would report their imports over the launcher's IPC channel.
    env.remove("WATCH_REPORT_DEPENDENCIES");
    let on: OnWorkerMessage = {
        let shared = Arc::downgrade(shared);
        let launcher = Arc::downgrade(&launcher);
        Arc::new(move |message| {
            let (Some(shared), Some(launcher)) = (shared.upgrade(), launcher.upgrade()) else {
                return;
            };
            match message {
                WorkerMessage::Message(event, socket) => on_event(&launcher, event, socket),
                WorkerMessage::Closed => close(&shared, &launcher, false),
            }
        })
    };
    let command = LaunchCommand {
        executable_path: shared.executable_path.clone(),
        args: shared.args.clone(),
        cwd: "/".to_string(),
        env,
    };
    let Some(worker) = shared.host.start(command, on) else {
        // Node throws some errnos, such as ENOMEM, instead of emitting "error".
        close(shared, &launcher, false);
        lock(&shared.current).unavailable = true;
        return None;
    };
    worker.set_channel_referenced(false);
    // It may have closed while starting; `close` then found no worker to stop.
    if launcher.closed.load(Ordering::SeqCst) {
        if worker.connected() {
            worker.disconnect();
        }
        return None;
    }
    let _ = launcher.worker.set(worker);
    Some(launcher)
}

/// `None` when the caller has to fork the command itself.
fn spawn_process(
    shared: &Arc<Shared>,
    command: &str,
    command_args: &[String],
    options: SpawnOptions,
) -> Option<Arc<HostedChild>> {
    let (launcher, id) = {
        let mut current = lock(&shared.current);
        // Lost or replaced between the readiness check and the spawn; rare enough to fork for.
        let launcher = current.launcher.clone()?;
        if launcher.closed.load(Ordering::SeqCst)
            || !launcher.is_ready_done()
            || !is_hostable(&options.stdio)
        {
            return None;
        }
        current.next_id += 1;
        (launcher, current.next_id)
    };
    let worker = launcher.worker.get()?;
    let child = Arc::new(HostedChild::new(&launcher, &options.stdio));
    {
        let mut children = lock(&launcher.children);
        // `close` drains the children after setting this, so a late one would never settle.
        if launcher.closed.load(Ordering::SeqCst) {
            return None;
        }
        children.insert(id, Arc::clone(&child));
    }
    sync_ref(&launcher);
    let request = LauncherSpawnRequest {
        id,
        command: command.to_string(),
        args: command_args.to_vec(),
        // The launcher runs in `/` with its own environment; children inherit the server's.
        options: SpawnOptions {
            cwd: Some(options.cwd.unwrap_or_else(|| shared.host.cwd())),
            env: Some(options.env.unwrap_or_else(|| shared.host.env())),
            ..options
        },
    };
    if worker.send(request).is_err() {
        close(shared, &launcher, false);
        return Some(child);
    }
    // The native spawner waits for the reply uninterruptibly, so a hung launcher must not hold it.
    // Hung means silent for a whole window; replies queued behind a busy server count once read.
    let watched = Arc::clone(&child);
    let shared = Arc::downgrade(shared);
    let reply_timeout = shared
        .upgrade()
        .map_or(SPAWN_REPLY_TIMEOUT, |s| s.reply_timeout);
    let mut heard = launcher.heard.load(Ordering::SeqCst);
    tokio::spawn(async move {
        loop {
            if tokio::time::timeout(reply_timeout, watched.spawned())
                .await
                .is_ok()
            {
                return;
            }
            tokio::task::yield_now().await;
            {
                let state = lock(&watched.state);
                if state.started || state.settled {
                    return;
                }
            }
            let now = launcher.heard.load(Ordering::SeqCst);
            if now == heard {
                if let Some(shared) = shared.upgrade() {
                    close(&shared, &launcher, true);
                }
                return;
            }
            heard = now;
        }
    });
    Some(child)
}

fn warn_unavailable(shared: &Shared) {
    {
        let mut current = lock(&shared.current);
        if !current.unavailable || current.warned || current.shut_down {
            return;
        }
        current.warned = true;
    }
    tracing::warn!("The process launcher did not start; commands fork the server.");
}

async fn is_ready(shared: &Arc<Shared>) -> bool {
    let Some(launcher) = launch(shared) else {
        warn_unavailable(shared);
        return false;
    };
    let mut ready = launcher.ready.subscribe();
    let outcome = tokio::time::timeout(READY_TIMEOUT, ready.wait_for(Option::is_some)).await;
    if let Ok(Ok(value)) = outcome
        && *value == Some(true)
    {
        return true;
    }
    close(shared, &launcher, false);
    warn_unavailable(shared);
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::non_blocking_spawner::CommandOptions;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct FakeSocket {
        destroyed: AtomicUsize,
        resumed: AtomicUsize,
    }
    impl Socket for FakeSocket {
        fn read<'a>(&'a self, _: &'a mut [u8]) -> SocketIo<'a> {
            Box::pin(async { Ok(0) })
        }
        fn write<'a>(&'a self, bytes: &'a [u8]) -> SocketIo<'a> {
            Box::pin(async { Ok(bytes.len()) })
        }
        fn destroy(&self) {
            self.destroyed.fetch_add(1, Ordering::SeqCst);
        }
        fn resume(&self) {
            self.resumed.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct FakeWorker {
        requests: Mutex<Vec<LauncherSpawnRequest>>,
        killed: Mutex<Vec<String>>,
        disconnected: AtomicBool,
        referenced: AtomicBool,
        broken: AtomicBool,
    }
    impl Worker for FakeWorker {
        fn pid(&self) -> Option<i64> {
            Some(77)
        }
        fn send(&self, request: LauncherSpawnRequest) -> Result<(), String> {
            if self.broken.load(Ordering::SeqCst) {
                return Err("closed".to_string());
            }
            lock(&self.requests).push(request);
            Ok(())
        }
        fn connected(&self) -> bool {
            !self.disconnected.load(Ordering::SeqCst)
        }
        fn disconnect(&self) {
            self.disconnected.store(true, Ordering::SeqCst);
        }
        fn kill(&self, signal: &str) {
            lock(&self.killed).push(signal.to_string());
        }
        fn set_channel_referenced(&self, referenced: bool) {
            self.referenced.store(referenced, Ordering::SeqCst);
        }
    }

    struct FakeHost {
        startable: bool,
        ready_at_start: bool,
        worker: Arc<FakeWorker>,
        started: Mutex<Vec<LaunchCommand>>,
        on: Mutex<Option<OnWorkerMessage>>,
        kills: Mutex<Vec<(i64, String)>>,
    }
    impl FakeHost {
        fn new(startable: bool, ready_at_start: bool) -> Arc<Self> {
            Arc::new(Self {
                startable,
                ready_at_start,
                worker: Arc::default(),
                started: Mutex::default(),
                on: Mutex::default(),
                kills: Mutex::default(),
            })
        }
        fn emit(&self, event: LauncherEvent, socket: Option<Arc<dyn Socket>>) {
            let on = lock(&self.on).clone().expect("started");
            on(WorkerMessage::Message(event, socket));
        }
        fn emit_closed(&self) {
            let on = lock(&self.on).clone().expect("started");
            on(WorkerMessage::Closed);
        }
    }
    impl LauncherHost for FakeHost {
        fn start(&self, command: LaunchCommand, on: OnWorkerMessage) -> Option<Arc<dyn Worker>> {
            lock(&self.started).push(command);
            if !self.startable {
                return None;
            }
            *lock(&self.on) = Some(Arc::clone(&on));
            if self.ready_at_start {
                on(WorkerMessage::Message(LauncherEvent::Ready, None));
            }
            Some(self.worker.clone())
        }
        fn kill(&self, pid: i64, signal: &str) -> bool {
            lock(&self.kills).push((pid, signal.to_string()));
            true
        }
        fn env(&self) -> HashMap<String, String> {
            HashMap::from(
                [
                    ("PATH", "/bin"),
                    ("NODE_OPTIONS", "--inspect"),
                    ("WATCH_REPORT_DEPENDENCIES", "1"),
                ]
                .map(|(key, value)| (key.to_string(), value.to_string())),
            )
        }
        fn cwd(&self) -> String {
            "/srv".to_string()
        }
    }

    fn launcher(platform: &str, host: &Arc<FakeHost>, reply_timeout: Duration) -> ProcessLauncher {
        // Inactive, so commands reach the launcher as given.
        let hosted = NonBlockingSpawner::make(
            Arc::new(|_| Box::pin(async { Ok(String::new()) })),
            "win32",
            false,
            Arc::new(|_, _| Box::pin(async { Ok(()) })),
        );
        make(
            platform,
            host.clone(),
            "/usr/bin/node".to_string(),
            vec!["__process-launcher".to_string()],
            hosted,
            reply_timeout,
        )
    }

    fn pipes() -> Stdio {
        Stdio::All(Some("pipe".to_string()))
    }

    async fn run(launcher: &ProcessLauncher, stdio: Stdio) -> Spawned<&'static str> {
        let command = StandardCommand::new("git", vec!["status".into()], CommandOptions::default());
        launcher
            .spawn(&command, stdio, None, |_| async { Ok("forked") })
            .await
            .expect("spawn")
    }

    fn hosted(spawned: Spawned<&'static str>) -> Arc<HostedChild> {
        match spawned {
            Spawned::Hosted(child) => child,
            Spawned::Fallback(_) => panic!("expected a hosted child"),
        }
    }

    fn hand_over(host: &FakeHost, id: u64) -> Vec<Arc<FakeSocket>> {
        host.emit(LauncherEvent::Pid { id, pid: 500 }, None);
        (0..3)
            .map(|fd| {
                let socket = Arc::new(FakeSocket::default());
                host.emit(LauncherEvent::Stdio { id, fd }, Some(socket.clone()));
                socket
            })
            .collect()
    }

    #[test]
    fn stdio_modes_decide_what_is_hosted() {
        assert!(is_hostable(&Stdio::All(None)));
        assert!(is_hostable(&pipes()));
        assert!(is_hostable(&Stdio::Each(vec![
            Some("ignore".into()),
            Some("overlapped".into()),
            None
        ])));
        assert!(!is_hostable(&Stdio::All(Some("inherit".into()))));
        assert_eq!(stdio_modes(&pipes()).len(), 3);
    }

    #[test]
    fn launcher_arguments_follow_how_the_server_runs() {
        assert_eq!(
            launcher_arguments(true, Path::new("/app/dist/bin.mjs")),
            ["__process-launcher"]
        );
        let source = launcher_arguments(false, Path::new("/app/src/process/ProcessLauncher.ts"));
        assert_eq!(source[0], "--experimental-strip-types");
        assert_eq!(
            Path::new(&source[1]),
            Path::new("/app/src/process-launcher.ts")
        );
        let bundled = launcher_arguments(false, Path::new("/app/dist/bin.mjs"));
        assert_eq!(bundled.len(), 1);
        assert_eq!(
            Path::new(&bundled[0]),
            Path::new("/app/dist/process-launcher.mjs")
        );
    }

    #[tokio::test]
    async fn only_linux_starts_a_launcher() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("darwin", &host, SPAWN_REPLY_TIMEOUT);
        assert!(matches!(
            run(&launcher, pipes()).await,
            Spawned::Fallback("forked")
        ));
        assert_eq!(launcher.current_pid(), None);
        assert!(lock(&host.started).is_empty());
    }

    #[tokio::test]
    async fn starts_the_launcher_with_a_clean_environment() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        assert_eq!(launcher.current_pid(), Some(77));
        let started = lock(&host.started).clone();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].cwd, "/");
        assert_eq!(
            started[0].env,
            HashMap::from([
                ("PATH".to_string(), "/bin".to_string()),
                ("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string()),
            ])
        );
    }

    #[tokio::test]
    async fn a_launcher_that_cannot_start_is_not_retried() {
        let host = FakeHost::new(false, false);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        for _ in 0..2 {
            assert!(matches!(
                run(&launcher, pipes()).await,
                Spawned::Fallback("forked")
            ));
        }
        assert_eq!(lock(&host.started).len(), 1);
    }

    #[tokio::test]
    async fn hosts_a_child_from_spawn_to_exit() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let child = hosted(run(&launcher, pipes()).await);
        let request = lock(&host.worker.requests)[0].clone();
        // The inactive `hosted` adds no trampoline.
        assert_eq!(request.command, "git");
        assert_eq!(request.args, ["status"]);
        assert_eq!(request.options.cwd.as_deref(), Some("/srv"));
        assert_eq!(
            request.options.env.as_ref().unwrap()["NODE_OPTIONS"],
            "--inspect"
        );
        assert_eq!(serde_json::to_value(&request).unwrap()["type"], "spawn");
        assert!(host.worker.referenced.load(Ordering::SeqCst));
        child.unref();
        assert!(!host.worker.referenced.load(Ordering::SeqCst));

        let sockets = hand_over(&host, request.id);
        host.emit(LauncherEvent::Spawn { id: request.id }, None);
        child.spawned().await.expect("spawned");
        assert!(child.kill("SIGTERM"));
        assert_eq!(*lock(&host.kills), [(500, "SIGTERM".to_string())]);
        assert!(child.stdio(1).is_some());
        host.emit(
            LauncherEvent::Exit {
                id: request.id,
                code: Some(3),
                signal: None,
            },
            None,
        );
        assert_eq!(child.exited().await, Ok((Some(3), None)));
        assert!(!child.kill("SIGTERM"));
        assert_eq!(sockets[0].destroyed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_exit_leaves_the_output_to_an_owner_that_has_not_run_yet() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let child = hosted(run(&launcher, pipes()).await);
        let sockets = hand_over(&host, 1);
        let resumed = |fd: usize| sockets[fd].resumed.load(Ordering::SeqCst);
        host.emit(LauncherEvent::Spawn { id: 1 }, None);
        let exit = LauncherEvent::Exit {
            id: 1,
            code: Some(0),
            signal: None,
        };
        host.emit(exit, None);

        child.spawned().await.expect("spawned");
        assert_eq!((resumed(1), resumed(2)), (0, 0));
        assert!(child.stdio(1).is_some());
        assert_eq!(child.exited().await, Ok((Some(0), None)));
        drop(child);
        // The task that watches for a reply can still hold the child.
        while resumed(2) == 0 {
            tokio::task::yield_now().await;
        }
        // Only output nobody reads is drained.
        assert_eq!((resumed(1), resumed(2)), (0, 1));
    }

    #[tokio::test]
    async fn a_lost_pipe_fails_the_spawn() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let child = hosted(run(&launcher, pipes()).await);
        host.emit(LauncherEvent::Pid { id: 1, pid: 500 }, None);
        host.emit(LauncherEvent::Spawn { id: 1 }, None);
        assert_eq!(
            child.spawned().await.unwrap_err().message,
            "The process launcher did not hand over the command's pipes."
        );
        assert_eq!(*lock(&host.kills), [(-500, "SIGKILL".to_string())]);
        // A pipe that arrives late has no owner.
        let late = Arc::new(FakeSocket::default());
        host.emit(LauncherEvent::Stdio { id: 1, fd: 1 }, Some(late.clone()));
        assert_eq!(late.destroyed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn reports_the_launchers_spawn_error() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let child = hosted(run(&launcher, pipes()).await);
        let event: LauncherEvent = serde_json::from_value(serde_json::json!({
            "type": "error", "id": 1,
            "error": { "message": "spawn git ENOENT", "code": "ENOENT", "errno": -2 }
        }))
        .unwrap();
        host.emit(event, None);
        let error = child.spawned().await.unwrap_err();
        assert_eq!(error.message, "spawn git ENOENT");
        assert_eq!(error.code.as_deref(), Some("ENOENT"));
    }

    // TS: "rejects a NUL byte in an environment value without echoing the value"
    #[tokio::test]
    async fn rejects_a_nul_byte_without_echoing_the_value() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let spawn = async |args: Vec<String>, env: Option<&str>| {
            let options = CommandOptions {
                env: env.map(|value| {
                    HashMap::from([("T3_TOKEN".to_string(), Some(value.to_string()))])
                }),
                ..CommandOptions::default()
            };
            let command = StandardCommand::new("true", args, options);
            let spawned = launcher
                .spawn(&command, pipes(), None, |_| async { Ok("forked") })
                .await;
            match spawned {
                Ok(_) => panic!("expected a refusal"),
                Err(error) => error,
            }
        };
        let error = spawn(Vec::new(), Some("secret\0value")).await;
        assert_eq!(error.reason_tag(), "BadArgument");
        assert_eq!(
            error.cause,
            Some("The environment variable T3_TOKEN contains a NUL character".into())
        );
        let error = spawn(vec!["a".into(), "secret\0".into()], None).await;
        assert_eq!(
            error.cause,
            Some("Argument 2 contains a NUL character".into())
        );
        assert!(lock(&host.worker.requests).is_empty());
    }

    #[tokio::test]
    async fn unhostable_stdio_forks() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let spawned = run(&launcher, Stdio::All(Some("inherit".into()))).await;
        assert!(matches!(spawned, Spawned::Fallback("forked")));
    }

    #[tokio::test]
    async fn losing_the_launcher_ends_its_children_and_starts_another() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        let running = hosted(run(&launcher, pipes()).await);
        hand_over(&host, 1);
        host.emit(LauncherEvent::Spawn { id: 1 }, None);
        let waiting = hosted(run(&launcher, pipes()).await);
        host.emit_closed();
        assert_eq!(
            running.exited().await,
            Ok((None, Some("SIGKILL".to_string())))
        );
        assert_eq!(
            waiting.spawned().await.unwrap_err().message,
            "The process launcher exited."
        );
        assert_eq!(*lock(&host.kills), [(-500, "SIGKILL".to_string())]);
        assert!(lock(&host.worker.killed).is_empty());
        hosted(run(&launcher, pipes()).await);
        assert_eq!(lock(&host.started).len(), 2);
    }

    #[tokio::test]
    async fn a_failed_send_closes_the_launcher() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        host.worker.broken.store(true, Ordering::SeqCst);
        let child = hosted(run(&launcher, pipes()).await);
        assert_eq!(
            child.spawned().await.unwrap_err().message,
            "The process launcher exited."
        );
    }

    #[tokio::test]
    async fn a_silent_launcher_is_killed() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, Duration::from_millis(1));
        let child = hosted(run(&launcher, pipes()).await);
        assert_eq!(
            child.spawned().await.unwrap_err().message,
            "The process launcher did not respond."
        );
        while lock(&host.worker.killed).is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(*lock(&host.worker.killed), ["SIGKILL"]);
    }

    #[tokio::test]
    async fn shutting_down_disconnects_and_forks_from_then_on() {
        let host = FakeHost::new(true, true);
        let launcher = launcher("linux", &host, SPAWN_REPLY_TIMEOUT);
        launcher.shut_down();
        assert!(host.worker.disconnected.load(Ordering::SeqCst));
        assert_eq!(launcher.current_pid(), None);
        assert!(matches!(
            run(&launcher, pipes()).await,
            Spawned::Fallback("forked")
        ));
        assert_eq!(lock(&host.started).len(), 1);
    }
}

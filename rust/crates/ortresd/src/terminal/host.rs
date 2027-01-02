//! The one owner of every terminal session and history file (`terminal/Manager.ts`).
//!
//! Everything the sessions, viewers and listeners share is behind one lock, under which each
//! event is made and delivered: a viewer therefore sees a snapshot and then exactly the events
//! after it. Operations on one thread also take turns, as in Node.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use ortres_provider::provider_acp_registry::server_acp_registry_support as registry;
use ortres_provider::provider_acp_registry::server_acp_registry_support::package_command_candidates::{
    ManagedBinaryDirsDeps, acp_registry_managed_binary_directories,
};
use ortres_shared::agent_scope::{AgentScope, AgentScopeShape};
use ortres_shared::keyed_coalescing_worker::{
    KeyedCoalescingWorker, make_keyed_coalescing_worker,
};
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::shell::{merge_path_entries, resolve_command_path_on};

use crate::terminal_history::{
    BoundedHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    neutralize_inherited_history,
};
use crate::terminal_process::{poll_delay_ms, spawn_env};
use crate::terminal_processes::InspectorSource;
use crate::terminal_pty::{PtyAdapter, PtyEvent, PtyProcess, PtySignal, PtySpawn, Utf8Stream};
use crate::terminal_sequence::{
    DEFAULT_MAX_TERMINAL_BUFFER_BYTES, GROUND, sequence_end, state_after,
};
use crate::terminal_session::{
    AttachInput, History, OpenInput, Session, Status, TerminalError, Viewers, WriteInput,
    normalized_runtime_env,
};
use crate::terminal_shell::{ShellCandidate, is_retryable_spawn_error, shell_candidates};
use crate::terminal_wire::{
    MAX_HISTORY_FILENAME_BYTES, history_file_names, is_duplicate_attach_snapshot,
    is_history_of_thread, session_key, should_publish_metadata_event, to_attach_event,
};

const PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);
const SUBPROCESS_POLL_INTERVAL: Duration = Duration::from_millis(1_000);
const PROCESS_TABLE_QUERY_TIMEOUT: Duration = Duration::from_secs(15);
/// How long settling a thread may wait for one look at the processes.
const CLOSE_IDLE_QUERY_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSE_IDLE_QUERY_TIMEOUT_WINDOWS: Duration = Duration::from_millis(1_500);
/// The poll ticks between snapshots while every terminal stays quiet, for one that runs nothing
/// and one whose subprocess does not change.
const QUIET_SNAPSHOT_EVERY_TICKS: u32 = 30;
const STEADY_SNAPSHOT_EVERY_TICKS: u32 = 5;
const PROCESS_KILL_GRACE: Duration = Duration::from_millis(1_000);
/// Windows itself ends a program that ignores its console closing, after 5 seconds.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(8);
const STOP_NOW_LIMIT: Duration = Duration::from_secs(1);
const MAX_RETAINED_INACTIVE_SESSIONS: usize = 128;
const SKIPPED_CHUNK: usize = 64 * 1024;

/// Gets the wire form of an event. It runs under the host's lock: it may only queue.
pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;

pub trait LaunchHooks: Send + Sync {
    /// `withWorkspaceLease`: the guard is held while a terminal opens in `path`.
    /// It may wait as long as the workspace is busy; the host drops it when nobody wants the
    /// terminal any more.
    fn lease<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Box<dyn Send>, String>>;
    /// `TerminalCwdRecovery`: whether the missing folder of a `restorable` launch was restored.
    /// It takes the workspace lease itself.
    fn restore<'a>(&'a self, input: &'a OpenInput) -> BoxFuture<'a, bool>;
    /// `resolveProviderInstanceTerminalEnvironment`.
    fn provider_env<'a>(
        &'a self,
        provider_instance_id: &'a str,
        env: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, TerminalError>>;
}

/// The port scanner's view of which processes belong to which terminal. Its methods may not call
/// the host.
pub trait TerminalPorts: Send + Sync {
    fn register(&self, thread_id: &str, terminal_id: &str, process_ids: &[u64]);
    fn unregister(&self, thread_id: &str, terminal_id: &str);
}

pub type Environment = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

fn server_environment() -> Vec<(String, String)> {
    let env = ortres_shared::host_process::environment().into_iter();
    env.filter_map(|(name, value)| Some((name, value?)))
        .collect()
}

/// Which program a shell candidate runs: platform, working directory, candidate, environment.
pub type ResolveShell =
    Arc<dyn Fn(&str, &str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>;

/// POSIX can give a PTY before exec fails, so a candidate is checked first. Windows reports a
/// missing program itself.
fn resolve_shell(
    platform: &str,
    cwd: &str,
    shell: &str,
    env: &HashMap<String, String>,
) -> Option<String> {
    if platform == "win32" {
        return Some(shell.to_owned());
    }
    // PATH lookup must use the child's working directory, not the server's.
    let path = (["PATH", "Path", "path"].iter())
        .find_map(|name| env.get(*name))
        .map_or("", String::as_str);
    // An empty entry means the working directory.
    let resolved: Vec<String> = (path.split(':'))
        .map(|entry| resolve_against(cwd, entry.trim_matches('"')))
        .collect();
    let mut lookup_env = env.clone();
    lookup_env.insert("PATH".to_owned(), resolved.join(":"));
    let command = if shell.contains('/') {
        resolve_against(cwd, shell)
    } else {
        shell.to_owned()
    };
    resolve_command_path_on(platform, &command, &lookup_env)
}

pub struct HostOptions {
    pub logs_dir: PathBuf,
    pub pty: Arc<dyn PtyAdapter>,
    pub launch: Arc<dyn LaunchHooks>,
    pub ports: Arc<dyn TerminalPorts>,
    pub processes: Arc<dyn InspectorSource>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    /// Node's `process.platform`.
    pub platform: String,
    pub architecture: String,
    pub home: String,
    /// The environment terminals inherit, before the blocklist. Read at every start: the server's
    /// `PATH` is repaired after it starts.
    pub env: Environment,
    /// The shell to prefer over the fallbacks; by default the user's.
    pub shell: Option<String>,
    pub resolve_shell: ResolveShell,
    /// The provider status cache and tools folders, whose managed programs terminals can run.
    pub managed_binaries: Option<(String, String)>,
    pub history_line_limit: usize,
    pub history_byte_limit: usize,
    pub poll_interval: Duration,
    pub kill_grace: Duration,
    pub max_inactive_sessions: usize,
    /// The time of an event, as `DateTime.formatIso` writes it.
    pub now: Arc<dyn Fn() -> String + Send + Sync>,
}

impl HostOptions {
    pub fn new(
        logs_dir: PathBuf,
        pty: Arc<dyn PtyAdapter>,
        launch: Arc<dyn LaunchHooks>,
        ports: Arc<dyn TerminalPorts>,
        processes: Arc<dyn InspectorSource>,
    ) -> Self {
        Self {
            logs_dir,
            pty,
            launch,
            ports,
            processes,
            agent_scope: Arc::new(AgentScope),
            platform: ortres_shared::host_process::platform().to_owned(),
            architecture: ortres_shared::host_process::architecture().to_owned(),
            home: ortres_shared::host_process::home_directory(),
            env: Arc::new(server_environment),
            shell: None,
            resolve_shell: Arc::new(resolve_shell),
            managed_binaries: None,
            history_line_limit: DEFAULT_HISTORY_LINE_LIMIT,
            history_byte_limit: DEFAULT_HISTORY_BYTE_LIMIT,
            poll_interval: SUBPROCESS_POLL_INTERVAL,
            kill_grace: PROCESS_KILL_GRACE,
            max_inactive_sessions: MAX_RETAINED_INACTIVE_SESSIONS,
            now: Arc::new(|| {
                let now = jiff::Timestamp::now();
                now.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
            }),
        }
    }
}

/// The spawned process of a session. Its identity tells a restarted session's process from the
/// one before.
struct Process {
    pty: Arc<dyn PtyProcess>,
    exited: watch::Sender<bool>,
}

type Running = Session<Arc<Process>>;

enum Subscriber {
    Events(Listener),
    /// A stream of one session, which holds events back until its snapshot is delivered.
    Stream {
        key: String,
        listener: Listener,
        buffered: Option<Vec<Value>>,
        /// The sequence the snapshot included: older events are not repeated.
        floor: Option<u64>,
    },
    Metadata(Listener),
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Running>,
    viewers: Viewers,
    /// Kept in memory, so that unknown ids recover after a restart of the server.
    closed: HashSet<String>,
    /// Sessions an operation is starting, which eviction leaves alone.
    pinned: HashSet<String>,
    subscribers: BTreeMap<u64, Subscriber>,
    next_subscriber: u64,
    anonymous_viewers: u64,
    shut_down: bool,
}

/// What ends a launch that waits for Node.
#[derive(Default)]
struct Ending {
    stopping: bool,
    /// The closes that wait for their thread's turn: a terminal, or all of a thread.
    closes: BTreeMap<u64, (String, Option<String>)>,
    next_close: u64,
}

impl Ending {
    fn ends(&self, thread_id: &str, terminal_id: &str) -> bool {
        self.stopping
            || self.closes.values().any(|(thread, terminal)| {
                thread == thread_id && terminal.as_deref().is_none_or(|id| id == terminal_id)
            })
    }
}

/// Announces a close until its turn comes.
struct WaitingClose {
    host: Arc<TerminalHost>,
    id: u64,
}

impl Drop for WaitingClose {
    fn drop(&mut self) {
        self.host.ending.send_modify(|ending| {
            ending.closes.remove(&self.id);
        });
    }
}

#[derive(Clone)]
struct Persist {
    history: Arc<History>,
    immediate: bool,
    thread_id: String,
    terminal_id: String,
}

pub struct TerminalHost {
    options: HostOptions,
    state: Mutex<State>,
    /// Viewers whose output stream fell behind and that missed queries.
    viewers_behind: Mutex<HashSet<(String, String)>>,
    /// Operations on one thread take turns.
    threads: KeyedLock<String>,
    ending: watch::Sender<Ending>,
    persist: KeyedCoalescingWorker<String, Persist>,
    kills: Mutex<Vec<JoinHandle<()>>>,
    /// The processes being ended.
    live: Mutex<Vec<Arc<Process>>>,
    /// The sessions whose history was ever queued for writing.
    queued: Mutex<HashSet<String>>,
    poll: Mutex<Option<JoinHandle<()>>>,
    runtime: tokio::runtime::Handle,
    manager_id: String,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends a subscription, and releases the viewer of an attach, when dropped.
pub struct Subscription {
    host: Weak<TerminalHost>,
    id: u64,
    _viewer: Option<ViewerGuard>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(host) = self.host.upgrade() {
            let removed = locked(&host.state).subscribers.remove(&self.id);
            drop(removed);
        }
    }
}

/// Keeps one viewer of a terminal attached.
pub struct ViewerGuard {
    host: Weak<TerminalHost>,
    thread_id: String,
    terminal_id: String,
    viewer: String,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        let Some(host) = self.host.upgrade() else {
            return;
        };
        let key = session_key(&self.thread_id, &self.terminal_id);
        if !locked(&host.state).viewers.release(&key, &self.viewer) {
            return;
        }
        locked(&host.viewers_behind).retain(|(of, viewer)| of != &key || viewer != &self.viewer);
        // The viewers that stay may now have a larger grid.
        let thread_id = std::mem::take(&mut self.thread_id);
        let runtime = host.runtime.clone();
        runtime.spawn(async move {
            let turn = async { host.apply_shared_grid(&key) };
            host.threads.with_lock(thread_id, turn).await;
        });
    }
}

impl TerminalHost {
    pub fn start(options: HostOptions) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(&options.logs_dir)?;
        let logs_dir = options.logs_dir.clone();
        let persist = make_keyed_coalescing_worker(
            |current: Persist, next: Persist| Persist {
                immediate: current.immediate || next.immediate,
                ..next
            },
            move |_key: String, request: Persist| persist_history(logs_dir.clone(), request),
        );
        let host = Arc::new(Self {
            options,
            state: Mutex::default(),
            viewers_behind: Mutex::default(),
            threads: keyed_lock::make(),
            ending: watch::Sender::default(),
            persist,
            kills: Mutex::default(),
            live: Mutex::default(),
            queued: Mutex::default(),
            poll: Mutex::default(),
            runtime: tokio::runtime::Handle::current(),
            manager_id: uuid::Uuid::new_v4().to_string(),
        });
        let poll = tokio::spawn(poll_subprocesses(Arc::downgrade(&host)));
        *locked(&host.poll) = Some(poll);
        Ok(host)
    }

    fn now(&self) -> String {
        (self.options.now)()
    }

    fn windows(&self) -> bool {
        self.options.platform == "win32"
    }

    /// `publishEvent`, and what the streams and metadata subscribers make of the event.
    fn publish(&self, state: &mut State, event: &Value) {
        let event_type = event["type"].as_str().unwrap_or_default();
        let thread_id = event["threadId"].as_str().unwrap_or_default();
        let terminal_id = event["terminalId"].as_str().unwrap_or_default();
        let key = session_key(thread_id, terminal_id);
        let mut metadata = None;
        for subscriber in state.subscribers.values_mut() {
            match subscriber {
                Subscriber::Events(listener) => listener(event),
                Subscriber::Stream {
                    key: of,
                    listener,
                    buffered,
                    floor,
                } => {
                    if *of != key {
                        continue;
                    }
                    if let Some(buffered) = buffered {
                        buffered.push(event.clone());
                        continue;
                    }
                    if matches!(event_type, "started" | "restarted" | "error" | "closed") {
                        *floor = None;
                    } else if let (Some(floor), Some(sequence)) =
                        (*floor, event["sequence"].as_u64())
                        && sequence <= floor
                    {
                        continue;
                    }
                    deliver(listener, event);
                }
                Subscriber::Metadata(listener) => {
                    if !should_publish_metadata_event(event_type) {
                        continue;
                    }
                    let metadata = metadata.get_or_insert_with(|| {
                        if event_type == "closed" {
                            let kind = "remove";
                            let (thread, terminal) = (thread_id, terminal_id);
                            return Some(
                                json!({ "type": kind, "threadId": thread, "terminalId": terminal }),
                            );
                        }
                        let session = state.sessions.get(&key)?;
                        Some(json!({ "type": "upsert", "terminal": session.summary() }))
                    });
                    if let Some(metadata) = metadata {
                        listener(metadata);
                    }
                }
            }
        }
    }

    fn add_subscriber(self: &Arc<Self>, state: &mut State, subscriber: Subscriber) -> Subscription {
        state.next_subscriber += 1;
        let id = state.next_subscriber;
        state.subscribers.insert(id, subscriber);
        Subscription {
            host: Arc::downgrade(self),
            id,
            _viewer: None,
        }
    }

    /// Every event of every session.
    pub fn subscribe(self: &Arc<Self>, listener: Listener) -> Subscription {
        self.add_subscriber(&mut locked(&self.state), Subscriber::Events(listener))
    }

    /// The summaries of all sessions, then what changes of them.
    pub fn subscribe_metadata(self: &Arc<Self>, listener: Listener) -> Subscription {
        let mut state = locked(&self.state);
        let mut sessions: Vec<&Running> = state.sessions.values().collect();
        sessions.sort_by(|left, right| {
            (right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.thread_id.cmp(&right.thread_id))
                .then_with(|| left.terminal_id.cmp(&right.terminal_id))
        });
        let terminals: Vec<Value> = sessions.iter().map(|session| session.summary()).collect();
        let snapshot =
            json!({ "type": "snapshot", "terminals": terminals, "managerId": self.manager_id });
        listener(&snapshot);
        self.add_subscriber(&mut state, Subscriber::Metadata(listener))
    }

    fn history_paths(&self, thread_id: &str, terminal_id: &str) -> Vec<PathBuf> {
        let names = history_file_names(thread_id, terminal_id).into_iter();
        names.map(|name| self.options.logs_dir.join(name)).collect()
    }

    fn persist_request(&self, session: &Running, immediate: bool) -> Persist {
        Persist {
            history: Arc::clone(&session.history),
            immediate,
            thread_id: session.thread_id.clone(),
            terminal_id: session.terminal_id.clone(),
        }
    }

    fn queue_persist(&self, key: &str, session: &Running, immediate: bool) {
        self.enqueue_persist(key.to_owned(), self.persist_request(session, immediate));
    }

    fn enqueue_persist(&self, key: String, request: Persist) {
        locked(&self.queued).insert(key.clone());
        self.persist.enqueue(key, request);
    }

    /// Writes the session's history as it is now and waits for the file.
    async fn persist_now(&self, key: &str) {
        if let Some(session) = locked(&self.state).sessions.get(key) {
            self.queue_persist(key, session, true);
        }
        self.persist.drain_key(key.to_owned()).await;
    }

    fn evict_inactive(&self, state: &mut State) {
        let mut inactive: Vec<(&String, &Running)> = (state.sessions.iter())
            .filter(|(key, session)| {
                session.status != Status::Running && !state.pinned.contains(*key)
            })
            .collect();
        let Some(excess) = inactive
            .len()
            .checked_sub(self.options.max_inactive_sessions)
        else {
            return;
        };
        inactive.sort_by(|(_, left), (_, right)| {
            (left.updated_at.cmp(&right.updated_at))
                .then_with(|| left.thread_id.cmp(&right.thread_id))
                .then_with(|| left.terminal_id.cmp(&right.terminal_id))
        });
        let evicted: Vec<String> = (inactive.into_iter().take(excess))
            .map(|(key, _)| key.clone())
            .collect();
        let mut closed = Vec::new();
        for key in evicted {
            let Some(session) = state.sessions.remove(&key) else {
                continue;
            };
            state.closed.insert(key);
            closed.push(json!({
                "type": "closed",
                "threadId": session.thread_id,
                "terminalId": session.terminal_id,
                "sequence": session.event_sequence + 1,
            }));
        }
        for event in &closed {
            self.publish(state, event);
        }
    }

    /// Ends a process: hangs up, asks it to end, and kills it after the grace.
    fn kill(self: &Arc<Self>, process: Arc<Process>, thread_id: &str, terminal_id: &str) {
        self.note_live(&process);
        let windows = self.windows();
        let grace = self.options.kill_grace;
        let (thread_id, terminal_id) = (thread_id.to_owned(), terminal_id.to_owned());
        let escalation = self.runtime.spawn(async move {
            let mut exited = process.exited.subscribe();
            // Interactive shells ignore SIGTERM but pass SIGHUP to their background jobs,
            // skipping nohup'd and disowned ones. Windows ends the whole tree at once.
            if !windows {
                let _ = process.pty.kill(PtySignal::Hangup);
            }
            if let Err(error) = process.pty.kill(PtySignal::Terminate) {
                tracing::warn!(%thread_id, %terminal_id, %error, "failed to kill terminal process");
                // A shell that became another user's refuses signals, but not a hangup.
                process.pty.close();
                return;
            }
            let ended = exited.wait_for(|exited| *exited);
            if tokio::time::timeout(grace, ended).await.is_ok() {
                return;
            }
            if let Err(error) = process.pty.kill(PtySignal::Kill) {
                tracing::warn!(%thread_id, %terminal_id, %error, "failed to force-kill terminal process");
                process.pty.close();
            }
        });
        let mut kills = locked(&self.kills);
        kills.retain(|kill| !kill.is_finished());
        kills.push(escalation);
    }

    /// Starts delivering what the process writes to the session that owns it.
    fn listen(self: &Arc<Self>, key: String, process: Arc<Process>) {
        let host = Arc::downgrade(self);
        let pty = Arc::clone(&process.pty);
        pty.listen(Box::new(move |event| {
            if matches!(event, PtyEvent::Exit { .. }) {
                process.exited.send_replace(true);
            }
            if let Some(host) = host.upgrade() {
                host.process_event(&key, &process, event);
            }
        }));
    }

    fn process_event(&self, key: &str, process: &Arc<Process>, event: PtyEvent) {
        let now = self.now();
        let mut state = locked(&self.state);
        // A process its session has let go of has nothing more to say.
        let Some(session) = state.sessions.get_mut(key).filter(|session| {
            session.status == Status::Running
                && (session.process.as_ref()).is_some_and(|own| Arc::ptr_eq(own, process))
        }) else {
            return;
        };
        match event {
            PtyEvent::Data(data) => {
                let (event, grew) = session.output(data, now);
                if grew {
                    self.queue_persist(key, session, false);
                }
                self.publish(&mut state, &event);
            }
            PtyEvent::Exit { exit_code, signal } => {
                let (_, event) = session.exited(exit_code, signal, now);
                self.options
                    .ports
                    .unregister(&session.thread_id, &session.terminal_id);
                self.publish(&mut state, &event);
                self.evict_inactive(&mut state);
            }
        }
    }

    /// Ends the session's process, if it has one, without an event.
    fn stop_process(self: &Arc<Self>, key: &str) {
        let now = self.now();
        let mut state = locked(&self.state);
        let Some(session) = state.sessions.get_mut(key) else {
            return;
        };
        let Some(process) = session.detach_process() else {
            return;
        };
        session.held.clear();
        session.status = Status::Exited;
        session.updated_at = now;
        let (thread_id, terminal_id) = (session.thread_id.clone(), session.terminal_id.clone());
        self.options.ports.unregister(&thread_id, &terminal_id);
        self.kill(process, &thread_id, &terminal_id);
        self.evict_inactive(&mut state);
    }

    fn resize_session(
        &self,
        state: &mut State,
        key: &str,
        grid: (u16, u16),
    ) -> Result<(), TerminalError> {
        let now = self.now();
        let Some(session) = state.sessions.get_mut(key) else {
            return Ok(());
        };
        let Some(process) = session.process.as_ref() else {
            return Ok(());
        };
        let (cols, rows) = grid;
        process
            .pty
            .resize(cols, rows)
            .map_err(|error| TerminalError::Resize {
                thread_id: session.thread_id.clone(),
                terminal_id: session.terminal_id.clone(),
                pid: process.pty.pid(),
                cols,
                rows,
                cause: error.to_string(),
            })?;
        session.cols = cols;
        session.rows = rows;
        let mut event = session.event("activity", now);
        event.insert(
            "hasRunningSubprocess".to_owned(),
            session.has_running_subprocess.into(),
        );
        event.insert("label".to_owned(), session.label().into());
        // Renderers draw the PTY grid, so every size change reaches them. It rides on activity
        // because older clients reject unknown event types.
        event.insert("cols".to_owned(), cols.into());
        event.insert("rows".to_owned(), rows.into());
        self.publish(state, &Value::Object(event));
        Ok(())
    }

    /// Whether the session runs a process with another size than `grid`.
    fn needs_resize(state: &State, key: &str, grid: (u16, u16)) -> bool {
        state.sessions.get(key).is_some_and(|session| {
            session.process.is_some()
                && session.status == Status::Running
                && (session.cols, session.rows) != grid
        })
    }

    fn apply_shared_grid(&self, key: &str) {
        let mut state = locked(&self.state);
        let Some(grid) = state.viewers.shared_grid(key) else {
            return;
        };
        if Self::needs_resize(&state, key, grid)
            && let Err(error) = self.resize_session(&mut state, key, grid)
        {
            tracing::warn!(?error, "failed to resize a terminal for its viewers");
        }
    }

    async fn managed_path(&self) -> Vec<String> {
        let Some((cache_dir, tools_dir)) = &self.options.managed_binaries else {
            return Vec::new();
        };
        acp_registry_managed_binary_directories(
            &managed_binary_files(),
            cache_dir,
            tools_dir,
            &self.options.platform,
            &self.options.architecture,
        )
        .await
    }

    /// The first shell that starts, and how it is named in messages.
    async fn try_spawn(
        &self,
        candidates: &[ShellCandidate],
        env: Vec<(String, String)>,
        cwd: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(Arc<dyn PtyProcess>, String), String> {
        let platform = self.options.platform.as_str();
        let env_map: HashMap<String, String> = env.iter().cloned().collect();
        let adapter = self.options.pty.name();
        for candidate in candidates {
            let resolve = &self.options.resolve_shell;
            let Some(executable) = resolve(platform, cwd, &candidate.shell, &env_map) else {
                continue;
            };
            let launch = (self.options.agent_scope)
                .wrap(
                    executable,
                    candidate.args.clone(),
                    "terminal".to_owned(),
                    None,
                    Some(env_map.clone()),
                    Some(true),
                    None,
                )
                .await;
            let spawn = PtySpawn {
                shell: launch.command,
                args: launch.args,
                cwd: cwd.to_owned(),
                cols,
                rows,
                env: env.clone(),
            };
            match self.options.pty.spawn(&spawn) {
                Ok(process) => return Ok((process, candidate.display())),
                Err(cause) if is_retryable_spawn_error(&cause) => {}
                Err(_) => {
                    return Err(format!(
                        "Failed to spawn PTY process '{}' with {adapter}.",
                        spawn.shell
                    ));
                }
            }
        }
        let tried: Vec<String> = candidates.iter().map(ShellCandidate::display).collect();
        let tried = if tried.is_empty() {
            String::new()
        } else {
            format!(" Tried shells: {}.", tried.join(", "))
        };
        Err(format!(
            "Failed to spawn PTY process with terminal-manager.{tried}"
        ))
    }

    /// Starts a shell in the session, whose thread the caller holds, and returns its snapshot.
    async fn start_session(
        self: &Arc<Self>,
        key: &str,
        cwd: String,
        worktree_path: Option<String>,
        (cols, rows): (u16, u16),
    ) -> Result<Value, TerminalError> {
        locked(&self.state).pinned.insert(key.to_owned());
        let started = self
            .spawn_session(key, cwd, worktree_path, cols, rows)
            .await;
        locked(&self.state).pinned.remove(key);
        started
    }

    async fn spawn_session(
        self: &Arc<Self>,
        key: &str,
        cwd: String,
        worktree_path: Option<String>,
        cols: u16,
        rows: u16,
    ) -> Result<Value, TerminalError> {
        self.stop_process(key);
        let now = self.now();
        let (thread_id, terminal_id, runtime_env) = {
            let mut state = locked(&self.state);
            let Some(session) = state.sessions.get_mut(key) else {
                return Err(TerminalError::Unavailable(
                    "The terminal is gone.".to_owned(),
                ));
            };
            session.status = Status::Starting;
            session.startup_error = None;
            session.shell = None;
            session.cwd.clone_from(&cwd);
            session.worktree_path = worktree_path;
            session.cols = cols;
            session.rows = rows;
            session.exit_code = None;
            session.exit_signal = None;
            session.has_running_subprocess = false;
            session.child_command_label = None;
            session.updated_at = now;
            let runtime_env = session.runtime_env.clone();
            (
                session.thread_id.clone(),
                session.terminal_id.clone(),
                runtime_env,
            )
        };

        let options = &self.options;
        let base = (options.env)();
        let requested_shell = (runtime_env.iter().flatten())
            .chain(&base)
            .find(|(name, _)| name == "ORTRES_TERMINAL_SHELL")
            .map(|(_, value)| value.as_str());
        let candidates = shell_candidates(
            &options.platform,
            &base,
            options.shell.as_deref(),
            requested_shell,
        );
        let mut env = spawn_env(
            &base,
            runtime_env.as_deref(),
            self.windows(),
            &options.home,
            &thread_id,
            server_version(),
        );
        // Managed install folders come last, so that agent commands resolve without shadowing
        // the user's or the system's tools.
        let managed = self.managed_path().await;
        if !managed.is_empty() {
            let delimiter = if self.windows() { ";" } else { ":" };
            let existing = (env.iter()).position(|(name, _)| {
                self.windows() && name.eq_ignore_ascii_case("path") || name == "PATH"
            });
            let merged = merge_path_entries(
                existing
                    .and_then(|index| env.get(index))
                    .map(|(_, value)| value.as_str()),
                Some(&managed.join(delimiter)),
                &options.platform,
            );
            if let Some(merged) = merged {
                match existing.and_then(|index| env.get_mut(index)) {
                    Some(path) => path.1 = merged,
                    None => env.push(("PATH".to_owned(), merged)),
                }
            }
        }
        let spawned = self.try_spawn(&candidates, env, &cwd, cols, rows).await;

        let now = self.now();
        let mut listen = None;
        let snapshot = {
            let mut state = locked(&self.state);
            let shut_down = state.shut_down;
            let Some(session) = state.sessions.get_mut(key) else {
                if let Ok((pty, _)) = spawned {
                    kill_unowned(pty.as_ref());
                }
                return Err(TerminalError::Unavailable(
                    "The terminal is gone.".to_owned(),
                ));
            };
            match spawned {
                Ok((pty, _)) if shut_down => {
                    kill_unowned(pty.as_ref());
                    return Err(TerminalError::Unavailable(
                        "The server is stopping.".to_owned(),
                    ));
                }
                Ok((pty, shell)) => {
                    let pid = pty.pid();
                    let process = Arc::new(Process {
                        pty,
                        exited: watch::Sender::new(false),
                    });
                    session.process = Some(Arc::clone(&process));
                    session.shell = Some(shell);
                    session.pid = Some(pid);
                    session.status = Status::Running;
                    let mut event = session.event("started", now);
                    let snapshot = session.snapshot();
                    event.insert("snapshot".to_owned(), snapshot);
                    let event = Value::Object(event);
                    self.publish(&mut state, &event);
                    listen = Some(process);
                    event["snapshot"].clone()
                }
                Err(message) => {
                    tracing::error!(%thread_id, %terminal_id, error = %message, "failed to start terminal");
                    session.status = Status::Error;
                    session.startup_error = Some(message.clone());
                    let mut event = session.event("error", now);
                    event.insert("message".to_owned(), message.into());
                    let snapshot = session.snapshot();
                    self.options.ports.unregister(&thread_id, &terminal_id);
                    state.pinned.remove(key);
                    self.evict_inactive(&mut state);
                    self.publish(&mut state, &Value::Object(event));
                    snapshot
                }
            }
        };
        // Startup is published before anything the process already wrote.
        if let Some(process) = listen {
            self.listen(key.to_owned(), process);
        }
        Ok(snapshot)
    }

    /// `openWithWorkspaceLease`; the caller holds the thread.
    async fn open_in_lease(self: &Arc<Self>, input: OpenInput) -> Result<Value, TerminalError> {
        assert_directory(&input.cwd).await?;
        let key = session_key(&input.thread_id, &input.terminal_id);
        let exists = {
            let state = locked(&self.state);
            if state.shut_down {
                return Err(TerminalError::Unavailable(
                    "The server is stopping.".to_owned(),
                ));
            }
            state.sessions.contains_key(&key)
        };
        let mut input = input;
        if let Some((cols, rows)) = locked(&self.state).viewers.shared_grid(&key) {
            input.cols = Some(cols);
            input.rows = Some(rows);
        }
        if !exists {
            self.persist.drain_key(key.clone()).await;
            let inherited = self
                .read_history(&input.thread_id, &input.terminal_id)
                .await?;
            let options = &self.options;
            let history = BoundedHistory::new(
                options.history_line_limit,
                &neutralize_inherited_history(
                    inherited.value(),
                    options.history_line_limit,
                    options
                        .history_byte_limit
                        .min(DEFAULT_MAX_TERMINAL_BUFFER_BYTES),
                ),
                options.history_byte_limit,
            );
            let session = Session::new(&input, History::new(history), self.now());
            let (grid, cwd, worktree_path) = (
                (session.cols, session.rows),
                session.cwd.clone(),
                session.worktree_path.clone(),
            );
            {
                let mut state = locked(&self.state);
                state.closed.remove(&key);
                state.pinned.insert(key.clone());
                state.sessions.insert(key.clone(), session);
                self.evict_inactive(&mut state);
            }
            return self.start_session(&key, cwd, worktree_path, grid).await;
        }

        locked(&self.state).pinned.insert(key.clone());
        let reopened = self.reopen(&key, input).await;
        locked(&self.state).pinned.remove(&key);
        reopened
    }

    async fn reopen(self: &Arc<Self>, key: &str, input: OpenInput) -> Result<Value, TerminalError> {
        let gone = || TerminalError::Unavailable("The terminal is gone.".to_owned());
        let env = normalized_runtime_env(input.env.as_deref());
        let (restart, grid, worktree_path) = {
            let mut state = locked(&self.state);
            let session = state.sessions.get_mut(key).ok_or_else(gone)?;
            if let Some(stop_on_settle) = input.stop_on_settle {
                session.stop_on_settle = stop_on_settle;
            }
            let grid = (
                input.cols.unwrap_or(session.cols),
                input.rows.unwrap_or(session.rows),
            );
            let worktree_path = match &input.worktree_path {
                Some(path) => path.clone(),
                None => session.worktree_path.clone(),
            };
            let changed = session.cwd != input.cwd
                || session.runtime_env != env
                || session.worktree_path != worktree_path;
            let ended = matches!(session.status, Status::Exited | Status::Error);
            (
                changed.then_some(true).or(ended.then_some(false)),
                grid,
                worktree_path,
            )
        };
        if let Some(changed) = restart {
            if changed {
                self.stop_process(key);
            }
            {
                let mut state = locked(&self.state);
                let session = state.sessions.get_mut(key).ok_or_else(gone)?;
                if changed {
                    session.cwd.clone_from(&input.cwd);
                }
                session.worktree_path.clone_from(&worktree_path);
                session.runtime_env = env;
                session.clear_history();
            }
            self.persist_now(key).await;
        }
        let running = {
            let mut state = locked(&self.state);
            let session = state.sessions.get(key).ok_or_else(gone)?;
            let running = session.process.is_some();
            if running && (session.cols, session.rows) != grid {
                self.resize_session(&mut state, key, grid)?;
            }
            running
        };
        if !running {
            return self
                .start_session(key, input.cwd, worktree_path, grid)
                .await;
        }
        let state = locked(&self.state);
        state
            .sessions
            .get(key)
            .map(Session::snapshot)
            .ok_or_else(gone)
    }

    /// `resolveLaunchInputEnvironment` and `openLocked`; the caller holds the thread.
    async fn open_leased(self: &Arc<Self>, mut input: OpenInput) -> Result<Value, TerminalError> {
        if let Some(provider_instance_id) = &input.provider_instance_id {
            let env = input.env.as_deref().unwrap_or_default();
            let env = self
                .options
                .launch
                .provider_env(provider_instance_id, env)
                .await?;
            input.env = Some(env);
        }
        let path = input.worktree_path.clone().flatten();
        let path = path.unwrap_or_else(|| input.cwd.clone());
        let lease = self.lease(&input, &path).await?;
        if !input.restorable {
            return self.open_in_lease(input).await;
        }
        let opened = self.open_in_lease(input.clone()).await;
        if !matches!(opened, Err(TerminalError::CwdNotFound { .. })) {
            return opened;
        }
        drop(lease);
        if !self
            .while_wanted(&input, self.options.launch.restore(&input))
            .await?
        {
            return opened;
        }
        let _lease = self.lease(&input, &path).await?;
        self.open_in_lease(input).await
    }

    async fn lease(&self, input: &OpenInput, path: &str) -> Result<Box<dyn Send>, TerminalError> {
        let lease = self.while_wanted(input, self.options.launch.lease(path));
        lease.await?.map_err(TerminalError::Unavailable)
    }

    /// Waits for `work`, until the terminal is closed or the server stops. The launch has the
    /// thread's turn, so a close that waits came after it, and would wait for it.
    async fn while_wanted<T>(
        &self,
        input: &OpenInput,
        work: impl Future<Output = T>,
    ) -> Result<T, TerminalError> {
        let mut ending = self.ending.subscribe();
        let ended = async {
            let ended = ending.wait_for(|ending| ending.ends(&input.thread_id, &input.terminal_id));
            ended.await.is_ok_and(|ending| ending.stopping)
        };
        tokio::select! {
            biased;
            result = work => Ok(result),
            stopping = ended => Err(if stopping {
                TerminalError::Unavailable("The server is stopping.".to_owned())
            } else {
                lookup(&input.thread_id, &input.terminal_id)
            }),
        }
    }

    fn announce_close(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: Option<&str>,
    ) -> WaitingClose {
        let mut id = 0;
        self.ending.send_modify(|ending| {
            id = ending.next_close;
            ending.next_close += 1;
            let of = (thread_id.to_owned(), terminal_id.map(str::to_owned));
            ending.closes.insert(id, of);
        });
        WaitingClose {
            host: Arc::clone(self),
            id,
        }
    }

    /// Runs `work` in a task of its own, so that a caller that goes away cannot leave a session
    /// half changed.
    async fn finish<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, TerminalError>> + Send + 'static,
    ) -> Result<T, TerminalError> {
        match self.runtime.spawn(work).await {
            Ok(result) => result,
            Err(error) => Err(TerminalError::Unavailable(error.to_string())),
        }
    }

    pub async fn open(self: &Arc<Self>, input: OpenInput) -> Result<Value, TerminalError> {
        let host = Arc::clone(self);
        self.finish(async move {
            let thread_id = input.thread_id.clone();
            let turn = host.open_leased(input);
            host.threads.with_lock(thread_id, turn).await
        })
        .await
    }

    /// The shell of a running terminal.
    pub fn shell(&self, thread_id: &str, terminal_id: &str) -> Result<String, TerminalError> {
        let state = locked(&self.state);
        let session = require(&state, thread_id, terminal_id)?;
        let running = session.status == Status::Running;
        let shell = session.shell.clone().filter(|_| running);
        shell.ok_or_else(|| not_running(thread_id, terminal_id))
    }

    /// Subscribes, gets the initial snapshot, and delivers it before what happened meanwhile.
    /// The caller holds the thread.
    async fn stream(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        listener: Listener,
        initial: impl Future<Output = Result<Option<Value>, TerminalError>>,
    ) -> Result<Subscription, TerminalError> {
        let subscriber = Subscriber::Stream {
            key: session_key(thread_id, terminal_id),
            listener,
            buffered: Some(Vec::new()),
            floor: None,
        };
        let subscription = self.add_subscriber(&mut locked(&self.state), subscriber);
        let snapshot = initial.await?;
        let mut state = locked(&self.state);
        if let Some(Subscriber::Stream {
            listener,
            buffered,
            floor,
            ..
        }) = state.subscribers.get_mut(&subscription.id)
        {
            let events = buffered.take().unwrap_or_default();
            match &snapshot {
                Some(snapshot) => {
                    *floor = snapshot["sequence"].as_u64();
                    listener(&json!({ "type": "snapshot", "snapshot": snapshot }));
                }
                None => listener(
                    &json!({ "type": "closed", "threadId": thread_id, "terminalId": terminal_id }),
                ),
            }
            for event in events {
                let duplicate = snapshot
                    .as_ref()
                    .is_some_and(|snapshot| is_duplicate_attach_snapshot(&event, snapshot));
                if !duplicate {
                    deliver(listener, &event);
                }
            }
        }
        drop(state);
        Ok(subscription)
    }

    /// The snapshot an attach starts from, or `None` for a terminal that was closed.
    async fn open_or_attach(
        self: &Arc<Self>,
        mut input: AttachInput,
    ) -> Result<Option<Value>, TerminalError> {
        let key = session_key(&input.thread_id, &input.terminal_id);
        let existing = {
            let state = locked(&self.state);
            if let Some((cols, rows)) = state.viewers.shared_grid(&key) {
                input.cols = Some(cols);
                input.rows = Some(rows);
            }
            let existing = state.sessions.get(&key);
            if existing.is_none() && input.resume && state.closed.contains(&key) {
                return Ok(None);
            }
            existing.map(|session| (session.process.is_some(), (session.cols, session.rows)))
        };
        let Some((running, grid)) = existing else {
            let Some(cwd) = input.cwd.clone() else {
                return Err(lookup(&input.thread_id, &input.terminal_id));
            };
            return self.open_leased(input.into_open(cwd)).await.map(Some);
        };
        if !input.resume
            && !running
            && input.restart_if_not_running
            && let Some(cwd) = input.cwd.clone()
        {
            return self.open_leased(input.into_open(cwd)).await.map(Some);
        }
        let target = (input.cols.unwrap_or(grid.0), input.rows.unwrap_or(grid.1));
        let mut state = locked(&self.state);
        if Self::needs_resize(&state, &key, target) {
            self.resize_session(&mut state, &key, target)?;
        }
        Ok(state.sessions.get(&key).map(Session::snapshot))
    }

    fn retain(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        viewer: &str,
        grid: Option<(u16, u16)>,
    ) -> ViewerGuard {
        let key = session_key(thread_id, terminal_id);
        locked(&self.state).viewers.retain(&key, viewer, grid);
        ViewerGuard {
            host: Arc::downgrade(self),
            thread_id: thread_id.to_owned(),
            terminal_id: terminal_id.to_owned(),
            viewer: viewer.to_owned(),
        }
    }

    /// Keeps a viewer, and the size it reports, attached while its streams are swapped.
    pub fn retain_viewer(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        viewer: &str,
    ) -> ViewerGuard {
        self.retain(thread_id, terminal_id, viewer, None)
    }

    /// `attachStream`: opens the terminal if need be. Attached viewers share one PTY sized to the
    /// smallest of them; attaches without a `viewer` are each a viewer of their own.
    pub async fn attach(
        self: &Arc<Self>,
        input: AttachInput,
        viewer: Option<&str>,
        listener: Listener,
    ) -> Result<Subscription, TerminalError> {
        let viewer = match viewer {
            Some(viewer) => viewer.to_owned(),
            None => {
                let mut state = locked(&self.state);
                state.anonymous_viewers += 1;
                format!("stream:{}", state.anonymous_viewers)
            }
        };
        let host = Arc::clone(self);
        self.finish(async move {
            let (thread_id, terminal_id) = (input.thread_id.clone(), input.terminal_id.clone());
            let grid = input.cols.zip(input.rows);
            let turn = async {
                let guard = host.retain(&thread_id, &terminal_id, &viewer, grid);
                let initial = host.open_or_attach(input);
                let mut subscription = host
                    .stream(&thread_id, &terminal_id, listener, initial)
                    .await?;
                subscription._viewer = Some(guard);
                Ok(subscription)
            };
            host.threads.with_lock(thread_id.clone(), turn).await
        })
        .await
    }

    /// `observeStream`: the events of a terminal that exists, without sizing it.
    pub async fn observe(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        listener: Listener,
    ) -> Result<Subscription, TerminalError> {
        let turn = async {
            let initial = async {
                let state = locked(&self.state);
                require(&state, thread_id, terminal_id).map(|session| Some(session.snapshot()))
            };
            self.stream(thread_id, terminal_id, listener, initial).await
        };
        self.threads.with_lock(thread_id.to_owned(), turn).await
    }

    /// `resyncStream`: starts a stream over after a viewer fell behind.
    pub async fn resync(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        listener: Listener,
    ) -> Result<Subscription, TerminalError> {
        let turn = async {
            let initial = async {
                let state = locked(&self.state);
                let key = session_key(thread_id, terminal_id);
                Ok(state.sessions.get(&key).map(Session::snapshot))
            };
            self.stream(thread_id, terminal_id, listener, initial).await
        };
        self.threads.with_lock(thread_id.to_owned(), turn).await
    }

    /// Marks a viewer as behind (or caught up), so another viewer may answer terminal queries.
    pub fn set_viewer_behind(
        &self,
        thread_id: &str,
        terminal_id: &str,
        viewer: &str,
        behind: bool,
    ) {
        let key = session_key(thread_id, terminal_id);
        let mut behind_viewers = locked(&self.viewers_behind);
        if behind {
            behind_viewers.insert((key, viewer.to_owned()));
        } else {
            behind_viewers.remove(&(key, viewer.to_owned()));
        }
    }

    /// The first attached viewer to answer a terminal query answers until it detaches or falls
    /// behind; a caught-up viewer that answers shifts the role to it, and marked replies of others
    /// are dropped.
    pub fn write(&self, input: &WriteInput, viewer: Option<&str>) -> Result<(), TerminalError> {
        let (thread_id, terminal_id) = (&input.thread_id, &input.terminal_id);
        let process = {
            let mut state = locked(&self.state);
            let session = require(&state, thread_id, terminal_id)?;
            let running = session.status == Status::Running;
            let Some(process) = session.process.clone().filter(|_| running) else {
                if session.status == Status::Exited {
                    return Ok(());
                }
                return Err(not_running(thread_id, terminal_id));
            };
            let key = session_key(thread_id, terminal_id);
            if input.reply {
                let behind = locked(&self.viewers_behind);
                let accepts = state.viewers.accepts_reply_while(&key, viewer, |id| {
                    behind.contains(&(key.clone(), id.to_owned()))
                });
                if !accepts {
                    return Ok(());
                }
            }
            if let Some(session) = state.sessions.get_mut(&key) {
                session.input_count += 1;
            }
            process
        };
        // Binary input holds one byte per UTF-16 code unit.
        let bytes: Vec<u8> = if input.binary {
            input.data.encode_utf16().map(|unit| unit as u8).collect()
        } else {
            input.data.as_bytes().to_vec()
        };
        process
            .pty
            .write(&bytes)
            .map_err(|error| TerminalError::Write {
                thread_id: thread_id.clone(),
                terminal_id: terminal_id.clone(),
                pid: process.pty.pid(),
                cause: error.to_string(),
            })
    }

    pub async fn resize(
        &self,
        thread_id: &str,
        terminal_id: &str,
        cols: u16,
        rows: u16,
        viewer: Option<&str>,
    ) -> Result<(), TerminalError> {
        let key = session_key(thread_id, terminal_id);
        let turn = async {
            let mut state = locked(&self.state);
            let grid = (cols, rows);
            if viewer.is_some_and(|viewer| state.viewers.resize(&key, viewer, grid)) {
                drop(state);
                self.apply_shared_grid(&key);
                return Ok(());
            }
            // A caller that is not attached cannot override the viewers that are.
            if state.viewers.shared_grid(&key).is_none() && Self::needs_resize(&state, &key, grid) {
                self.resize_session(&mut state, &key, grid)?;
            }
            Ok(())
        };
        self.threads.with_lock(thread_id.to_owned(), turn).await
    }

    pub async fn clear(&self, thread_id: &str, terminal_id: &str) -> Result<(), TerminalError> {
        let key = session_key(thread_id, terminal_id);
        let turn = async {
            let now = self.now();
            let mut state = locked(&self.state);
            let session =
                (state.sessions.get_mut(&key)).ok_or_else(|| lookup(thread_id, terminal_id))?;
            session.clear_history();
            let event = Value::Object(session.event("cleared", now));
            // A drain waits for the key to go idle, which never happens while the shell keeps
            // printing; every reader of the file flushes it first.
            self.queue_persist(&key, session, true);
            self.publish(&mut state, &event);
            Ok(())
        };
        self.threads.with_lock(thread_id.to_owned(), turn).await
    }

    /// The caller holds the thread.
    async fn close_session(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: &str,
        delete_history: bool,
    ) {
        let key = session_key(thread_id, terminal_id);
        let existing = {
            let state = locked(&self.state);
            (state.sessions.get(&key)).map(|session| {
                (
                    session.event_sequence + 1,
                    self.persist_request(session, true),
                )
            })
        };
        let closed_sequence = existing.as_ref().map_or(0, |(sequence, _)| *sequence);
        if let Some((_, request)) = existing {
            self.stop_process(&key);
            self.options.ports.unregister(thread_id, terminal_id);
            self.enqueue_persist(key.clone(), request);
        }
        self.persist.drain_key(key.clone()).await;
        {
            let mut state = locked(&self.state);
            state.closed.insert(key.clone());
            if state.sessions.remove(&key).is_some() {
                let event = json!({
                    "type": "closed", "threadId": thread_id, "terminalId": terminal_id,
                    "sequence": closed_sequence,
                });
                self.publish(&mut state, &event);
            }
        }
        if delete_history {
            let paths = self.history_paths(thread_id, terminal_id);
            let logs_dir = self.options.logs_dir.clone();
            let _ = tokio::task::spawn_blocking(move || delete_files(&logs_dir, &paths)).await;
        }
    }

    fn sessions_of(&self, thread_id: &str, keep: impl Fn(&Running) -> bool) -> Vec<String> {
        let state = locked(&self.state);
        (state.sessions.values())
            .filter(|session| session.thread_id == thread_id && keep(session))
            .map(|session| session.terminal_id.clone())
            .collect()
    }

    /// Without a `terminal_id`, closes all terminals of the thread.
    pub async fn close(
        self: &Arc<Self>,
        thread_id: &str,
        terminal_id: Option<&str>,
        delete_history: bool,
    ) -> Result<(), TerminalError> {
        let host = Arc::clone(self);
        let waiting = self.announce_close(thread_id, terminal_id);
        let (thread_id, terminal_id) = (thread_id.to_owned(), terminal_id.map(str::to_owned));
        self.finish(async move {
            let turn = async {
                drop(waiting);
                if let Some(terminal_id) = &terminal_id {
                    host.close_session(&thread_id, terminal_id, delete_history)
                        .await;
                    return Ok(());
                }
                for terminal_id in host.sessions_of(&thread_id, |_| true) {
                    host.close_session(&thread_id, &terminal_id, false).await;
                }
                if delete_history {
                    let logs_dir = host.options.logs_dir.clone();
                    let thread_id = thread_id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        delete_thread_files(&logs_dir, &thread_id);
                    })
                    .await;
                }
                Ok(())
            };
            host.threads.with_lock(thread_id.clone(), turn).await
        })
        .await
    }

    fn close_idle_timeout(&self) -> Duration {
        if self.windows() {
            CLOSE_IDLE_QUERY_TIMEOUT_WINDOWS
        } else {
            CLOSE_IDLE_QUERY_TIMEOUT
        }
    }

    /// Closes the thread's terminals that run nothing. The caller holds the thread.
    async fn close_idle_sessions(
        self: &Arc<Self>,
        thread_id: &str,
        only: Option<&str>,
    ) -> Result<(), String> {
        let running: Vec<(String, u32, Option<String>, u64)> = {
            let state = locked(&self.state);
            (state.sessions.values())
                .filter(|session| {
                    session.thread_id == thread_id
                        && session.status == Status::Running
                        && only.is_none_or(|only| session.terminal_id == only)
                })
                .filter_map(|session| {
                    let shell = session.shell.clone();
                    let mark = session.activity_mark();
                    Some((session.terminal_id.clone(), session.pid?, shell, mark))
                })
                .collect()
        };
        if running.is_empty() {
            return Ok(());
        }
        // Looked at now, so that commands started after the last poll protect their terminals.
        let inspection = self
            .options
            .processes
            .acquire(self.close_idle_timeout())
            .await;
        let inspector = inspection.inspector?;
        for (terminal_id, pid, shell, mark) in running {
            let result = inspector.inspect(pid, shell.as_deref()).await?;
            let key = session_key(thread_id, &terminal_id);
            let used = (locked(&self.state).sessions.get(&key))
                .is_some_and(|session| session.activity_mark() != mark);
            if !result.has_running_subprocess && !used {
                self.close_session(thread_id, &terminal_id, false).await;
            }
        }
        Ok(())
    }

    pub async fn close_idle(self: &Arc<Self>, thread_id: &str, terminal_id: Option<&str>) {
        let host = Arc::clone(self);
        let (thread_id, terminal_id) = (thread_id.to_owned(), terminal_id.map(str::to_owned));
        let closed = self
            .finish(async move {
                let turn = host.close_idle_sessions(&thread_id, terminal_id.as_deref());
                let closed = host.threads.with_lock(thread_id.clone(), turn).await;
                if let Err(error) = closed {
                    tracing::warn!(%thread_id, %error, "failed to close idle terminals");
                }
                Ok(())
            })
            .await;
        if let Err(error) = closed {
            tracing::warn!(?error, "failed to close idle terminals");
        }
    }

    pub async fn close_on_settle(self: &Arc<Self>, thread_id: &str) {
        let host = Arc::clone(self);
        let id = thread_id.to_owned();
        let closed = self
            .finish(async move {
                let turn = async {
                    for terminal_id in host.sessions_of(&id, |session| session.stop_on_settle) {
                        host.close_session(&id, &terminal_id, false).await;
                    }
                };
                host.threads.with_lock(id.clone(), turn).await;
                Ok(())
            })
            .await;
        if let Err(error) = closed {
            tracing::warn!(?error, "failed to close the terminals of a settled thread");
        }
        self.close_idle(thread_id, None).await;
    }

    pub async fn has_active_subprocess(&self, thread_id: &str) -> bool {
        // Settling closes stopOnSettle sessions, so their work must not hold settlement back.
        let running: Vec<(u32, Option<String>, bool)> = {
            let state = locked(&self.state);
            (state.sessions.values())
                .filter(|session| {
                    session.thread_id == thread_id
                        && session.status == Status::Running
                        && !session.stop_on_settle
                })
                .filter_map(|session| {
                    let shell = session.shell.clone();
                    Some((session.pid?, shell, session.has_running_subprocess))
                })
                .collect()
        };
        if running.is_empty() {
            return false;
        }
        let inspection = self
            .options
            .processes
            .acquire(self.close_idle_timeout())
            .await;
        for (pid, shell, last_seen) in running {
            // A failed query falls back to the last poll's answer.
            let active = match &inspection.inspector {
                Ok(inspector) => (inspector.inspect(pid, shell.as_deref()).await)
                    .map_or(last_seen, |result| result.has_running_subprocess),
                Err(_) => last_seen,
            };
            if active {
                return true;
            }
        }
        false
    }

    /// Ends every process and saves every history.
    pub async fn shutdown(self: &Arc<Self>) {
        // The whole of it: ortresd gives everything it closes ten seconds.
        let deadline = tokio::time::Instant::now() + SHUTDOWN_LIMIT;
        for (process, (thread_id, terminal_id)) in self.take_sessions() {
            self.kill(process, &thread_id, &terminal_id);
        }
        let kills = std::mem::take(&mut *locked(&self.kills));
        futures::future::join_all(kills).await;
        // A disk that does not answer must not keep the server from ending.
        self.save_histories(Duration::from_secs(5)).await;
        let pty = Arc::clone(&self.options.pty);
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let closed = tokio::task::spawn_blocking(move || pty.wait_closed(left));
        if !matches!(closed.await, Ok(true)) {
            tracing::warn!("programs of terminals were still running when the server stopped");
        }
    }

    /// For a second request to stop: kills every process at once and saves the histories, within
    /// a second, whether `shutdown` is running or not.
    pub async fn stop_now(self: &Arc<Self>) {
        for (process, (thread_id, terminal_id)) in self.take_sessions() {
            tracing::debug!(%thread_id, %terminal_id, pid = process.pty.pid(), "stopping at once");
        }
        let mut processes = locked(&self.live).clone();
        processes.retain(|process| !*process.exited.borrow());
        // A shell passes a hangup on to its background jobs; saving gives it the time to.
        if !self.windows() {
            for process in &processes {
                // The kill below reports a shell that cannot be signalled.
                let _ = process.pty.kill(PtySignal::Hangup);
            }
        }
        self.save_histories(STOP_NOW_LIMIT).await;
        for process in processes {
            if !*process.exited.borrow()
                && let Err(error) = process.pty.kill(PtySignal::Kill)
            {
                tracing::warn!(%error, "failed to kill a terminal process");
                process.pty.close();
            }
        }
    }

    /// Takes every session out, has its history written without delay, and returns the running
    /// processes.
    fn take_sessions(&self) -> Vec<(Arc<Process>, (String, String))> {
        if let Some(poll) = locked(&self.poll).take() {
            poll.abort();
        }
        self.ending.send_modify(|ending| ending.stopping = true);
        let mut state = locked(&self.state);
        state.shut_down = true;
        let mut processes = Vec::new();
        for (key, session) in &mut state.sessions {
            self.queue_persist(key, session, true);
            if let Some(process) = session.detach_process() {
                // Noted under the lock, so that a second caller finds it.
                self.note_live(&process);
                let ids = (session.thread_id.clone(), session.terminal_id.clone());
                processes.push((process, ids));
            }
        }
        state.sessions.clear();
        processes
    }

    /// Remembers a process that is being ended until it has exited.
    fn note_live(&self, process: &Arc<Process>) {
        let mut live = locked(&self.live);
        live.retain(|process| !*process.exited.borrow());
        if !live.iter().any(|known| Arc::ptr_eq(known, process)) {
            live.push(Arc::clone(process));
        }
    }

    /// Waits for every history that was queued to be in its file.
    async fn save_histories(&self, limit: Duration) {
        let keys: Vec<String> = locked(&self.queued).iter().cloned().collect();
        let saved = keys.into_iter().map(|key| self.persist.drain_key(key));
        if tokio::time::timeout(limit, futures::future::join_all(saved))
            .await
            .is_err()
        {
            tracing::warn!("terminal histories were not saved when the server stopped");
        }
    }

    /// Reads the saved history, moving one with an older name to the current one.
    async fn read_history(
        &self,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<BoundedHistory, TerminalError> {
        let paths = self.history_paths(thread_id, terminal_id);
        let logs_dir = self.options.logs_dir.clone();
        let limits = (
            self.options.history_line_limit,
            self.options.history_byte_limit,
        );
        let ids = (thread_id.to_owned(), terminal_id.to_owned());
        let read = tokio::task::spawn_blocking(move || {
            read_history_files(&logs_dir, &paths, limits, &ids.0, &ids.1)
        });
        read.await
            .map_err(|error| TerminalError::Unavailable(error.to_string()))?
    }
}

/// Ends a process no session took. It has done nothing yet, and the server may be ending, so it
/// is killed at once.
fn kill_unowned(pty: &dyn PtyProcess) {
    if let Err(error) = pty.kill(PtySignal::Kill) {
        tracing::warn!(%error, "failed to kill a terminal process that no session took");
    }
}

/// A `started` event reaches a stream as the snapshot it is.
fn deliver(listener: &Listener, event: &Value) {
    if event["type"] == "started" {
        listener(&to_attach_event(event.clone()));
    } else {
        listener(event);
    }
}

fn lookup(thread_id: &str, terminal_id: &str) -> TerminalError {
    TerminalError::SessionLookup {
        thread_id: thread_id.to_owned(),
        terminal_id: terminal_id.to_owned(),
    }
}

fn not_running(thread_id: &str, terminal_id: &str) -> TerminalError {
    TerminalError::NotRunning {
        thread_id: thread_id.to_owned(),
        terminal_id: terminal_id.to_owned(),
    }
}

fn require<'a>(
    state: &'a State,
    thread_id: &str,
    terminal_id: &str,
) -> Result<&'a Running, TerminalError> {
    let key = session_key(thread_id, terminal_id);
    (state.sessions.get(&key)).ok_or_else(|| lookup(thread_id, terminal_id))
}

fn server_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let package = include_str!("../../../../../apps/server/package.json");
        let package: Value = serde_json::from_str(package).unwrap_or_default();
        package["version"].as_str().unwrap_or_default().to_owned()
    })
}

/// `entry` resolved against `cwd`, as `path.resolve` does.
fn resolve_against(cwd: &str, entry: &str) -> String {
    let mut resolved = PathBuf::new();
    for component in Path::new(cwd).join(entry).components() {
        match component {
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::CurDir => {}
            component => resolved.push(component),
        }
    }
    resolved.to_string_lossy().into_owned()
}

async fn assert_directory(cwd: &str) -> Result<(), TerminalError> {
    let named = cwd.to_owned();
    match tokio::fs::metadata(&named).await {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(TerminalError::CwdNotDirectory { cwd: named }),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Err(TerminalError::CwdNotFound { cwd: named })
        }
        Err(error) => Err(TerminalError::CwdStat {
            cwd: named,
            cause: error.to_string(),
        }),
    }
}

/// `persistHistoryWorker`.
async fn persist_history(logs_dir: PathBuf, request: Persist) -> Result<(), ()> {
    if !request.immediate {
        tokio::time::sleep(PERSIST_DEBOUNCE).await;
    }
    let update = request.history.take_update(request.immediate);
    if update.append && update.data.is_empty() {
        request.history.written(update.cursor);
        return Ok(());
    }
    let name = history_file_names(&request.thread_id, &request.terminal_id);
    let Some(name) = name.first() else {
        return Ok(());
    };
    let path = logs_dir.join(name);
    let written = tokio::task::spawn_blocking(move || {
        let written = if update.append {
            (std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&path))
            .and_then(|mut file| file.write_all(update.data.as_bytes()))
        } else {
            std::fs::write(&path, &update.data)
        };
        written.map(|()| update.cursor)
    });
    match written.await {
        Ok(Ok(cursor)) => request.history.written(cursor),
        Ok(Err(error)) => {
            tracing::warn!(thread_id = %request.thread_id, terminal_id = %request.terminal_id, %error, "failed to persist terminal history");
        }
        Err(error) => tracing::warn!(%error, "failed to persist terminal history"),
    }
    Ok(())
}

/// Whether the file is there. A name too long to ask for can still be listed, on a filesystem that
/// allows longer ones than it lets this process ask about.
fn history_exists(logs_dir: &Path, path: &Path) -> std::io::Result<bool> {
    let name = path.file_name().unwrap_or_default();
    if name.len() <= MAX_HISTORY_FILENAME_BYTES {
        return path.try_exists();
    }
    for entry in std::fs::read_dir(logs_dir)? {
        if entry?.file_name() == name {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The last `limit` bytes of the history file, and whether it had more.
fn read_tail(path: &Path, limit: usize) -> std::io::Result<(String, bool)> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(limit as u64);
    // The tail can start inside a control sequence; only the bytes before it say which.
    let mut decoder = Utf8Stream::default();
    let mut state = GROUND;
    let mut chunk = vec![0; SKIPPED_CHUNK];
    let mut remaining = offset;
    while remaining > 0 {
        let wanted = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(chunk.len());
        let Some(wanted) = chunk.get_mut(..wanted) else {
            break;
        };
        let read = file.read(wanted)?;
        if read == 0 {
            break;
        }
        remaining -= read as u64;
        state = state_after(
            state,
            &decoder.decode(wanted.get(..read).unwrap_or_default()),
        );
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(size - offset).read_to_end(&mut bytes)?;
    // A tail can start inside a code point, whose remaining bytes are skipped.
    let start = if offset > 0 {
        bytes.iter().take_while(|byte| *byte & 0xc0 == 0x80).count()
    } else {
        0
    };
    let (skipped, kept) = bytes.split_at(start);
    state = state_after(state, &decoder.decode(skipped));
    let history = String::from_utf8_lossy(kept);
    let history = history
        .get(sequence_end(state, &history)..)
        .unwrap_or_default();
    Ok((history.to_owned(), offset > 0))
}

fn replace_history(logs_dir: &Path, path: &Path, history: &str) -> std::io::Result<()> {
    let mut temporary = tempfile::Builder::new()
        .prefix(".history-")
        .tempfile_in(logs_dir)?;
    temporary.write_all(history.as_bytes())?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// `readHistory`: `paths` are the names the history may have, the current one first.
fn read_history_files(
    logs_dir: &Path,
    paths: &[PathBuf],
    (line_limit, byte_limit): (usize, usize),
    thread_id: &str,
    terminal_id: &str,
) -> Result<BoundedHistory, TerminalError> {
    let failed = |operation, error: std::io::Error| TerminalError::History {
        operation,
        thread_id: thread_id.to_owned(),
        terminal_id: terminal_id.to_owned(),
        cause: error.to_string(),
    };
    let Some(current) = paths.first() else {
        return Ok(BoundedHistory::new(line_limit, "", byte_limit));
    };
    for source in paths {
        let migrating = source != current;
        let operation = if migrating { "migrate" } else { "read" };
        if !history_exists(logs_dir, source).map_err(|error| failed(operation, error))? {
            continue;
        }
        let (raw, truncated) =
            read_tail(source, byte_limit).map_err(|error| failed(operation, error))?;
        let history = BoundedHistory::new(line_limit, &raw, byte_limit);
        if migrating || truncated || history.value() != raw {
            match replace_history(logs_dir, current, history.value()) {
                Ok(()) => {}
                Err(error) if migrating => return Err(failed("migrate", error)),
                Err(error) => {
                    tracing::warn!(%thread_id, %terminal_id, %error, "failed to compact terminal history");
                }
            }
        }
        if migrating {
            remove_history(logs_dir, source);
        }
        return Ok(history);
    }
    Ok(BoundedHistory::new(line_limit, "", byte_limit))
}

fn remove_history(logs_dir: &Path, path: &Path) {
    if !history_exists(logs_dir, path).unwrap_or(true) {
        return;
    }
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(%error, "failed to delete terminal history");
    }
}

fn delete_files(logs_dir: &Path, paths: &[PathBuf]) {
    for path in paths {
        remove_history(logs_dir, path);
    }
}

/// `deleteAllHistoryForThread`.
fn delete_thread_files(logs_dir: &Path, thread_id: &str) {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if is_history_of_thread(name, thread_id) {
            remove_history(logs_dir, &entry.path());
        }
    }
}

fn managed_binary_files() -> ManagedBinaryDirsDeps {
    ManagedBinaryDirsDeps {
        read_directory: Arc::new(|path| {
            Box::pin(async move {
                let failed = |error: std::io::Error| error.to_string();
                let mut entries = tokio::fs::read_dir(path).await.map_err(failed)?;
                let mut names = Vec::new();
                while let Some(entry) = entries.next_entry().await.map_err(failed)? {
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
                Ok(names)
            })
        }),
        read_file: Arc::new(|path| {
            Box::pin(async move {
                (tokio::fs::read_to_string(path).await).map_err(|error| error.to_string())
            })
        }),
        file_exists: Arc::new(|path| {
            let path = path.to_owned();
            Box::pin(async move { tokio::fs::try_exists(path).await.unwrap_or(false) })
        }),
        decode_cached_agents: Arc::new(|path| {
            Box::pin(async move {
                let raw = tokio::fs::read_to_string(path).await.ok();
                let index = raw.and_then(|raw| registry::decode_json(&raw));
                let index =
                    index.and_then(|value| registry::decode_registry_index_envelope(&value));
                let agents = index.map(|index| index.agents).unwrap_or_default();
                agents
                    .iter()
                    .filter_map(registry::decode_registry_agent)
                    .collect()
            })
        }),
    }
}

/// What the last snapshot saw of a session that did nothing since.
struct Quiet {
    process: Weak<Process>,
    mark: u64,
    process_key: Option<String>,
    idle_snapshots: u8,
}

#[derive(Default)]
struct Poll {
    quiet: HashMap<String, Quiet>,
    skipped_ticks: u32,
}

struct Candidate {
    key: String,
    pid: u32,
    shell: Option<String>,
    process: Arc<Process>,
    mark: u64,
}

impl TerminalHost {
    /// `pollSubprocessActivity`: whether the snapshot came from its preferred source, and how
    /// long the other one took.
    async fn poll_once(&self, poll: &mut Poll, running: Vec<Candidate>) -> (bool, u64) {
        let ticks = running.iter().map(|candidate| {
            let quiet = poll.quiet.get(&candidate.key).filter(|quiet| {
                quiet.idle_snapshots >= 2
                    && quiet.mark == candidate.mark
                    && quiet.process.as_ptr() == Arc::as_ptr(&candidate.process)
            });
            quiet.map_or(1, |quiet| match quiet.process_key {
                None => QUIET_SNAPSHOT_EVERY_TICKS,
                Some(_) => STEADY_SNAPSHOT_EVERY_TICKS,
            })
        });
        if poll.skipped_ticks + 1 < ticks.min().unwrap_or(1) {
            poll.skipped_ticks += 1;
            return (true, 0);
        }
        poll.skipped_ticks = 0;
        let inspection = self
            .options
            .processes
            .acquire(PROCESS_TABLE_QUERY_TIMEOUT)
            .await;
        let (succeeded, elapsed) = (inspection.snapshot_succeeded, inspection.query_elapsed_ms);
        let inspector = match inspection.inspector {
            Ok(inspector) => inspector,
            Err(error) => {
                tracing::warn!(%error, "failed to snapshot processes for terminal subprocess polling");
                poll.quiet.clear();
                return (false, elapsed);
            }
        };
        let inspected = running
            .iter()
            .map(|candidate| inspector.inspect(candidate.pid, candidate.shell.as_deref()));
        let inspected = futures::future::join_all(inspected).await;
        let mut quiet = HashMap::new();
        for (candidate, result) in running.into_iter().zip(inspected) {
            let previous = poll.quiet.remove(&candidate.key);
            let result = match result {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(pid = candidate.pid, %error, "failed to check terminal subprocess activity");
                    continue;
                }
            };
            let mut mark = candidate.mark;
            let label = result
                .child_command
                .filter(|_| result.has_running_subprocess);
            let now = self.now();
            let mut state = locked(&self.state);
            let Some(session) = state.sessions.get_mut(&candidate.key).filter(|session| {
                session.status == Status::Running
                    && (session.process.as_ref())
                        .is_some_and(|own| Arc::ptr_eq(own, &candidate.process))
            }) else {
                continue;
            };
            (self.options.ports).register(
                &session.thread_id,
                &session.terminal_id,
                &result.process_ids,
            );
            let changed = session.has_running_subprocess != result.has_running_subprocess
                || session.child_command_label != label;
            if changed {
                session.has_running_subprocess = result.has_running_subprocess;
                session.child_command_label.clone_from(&label);
                let mut event = session.event("activity", now);
                event.insert(
                    "hasRunningSubprocess".to_owned(),
                    result.has_running_subprocess.into(),
                );
                event.insert("label".to_owned(), session.label().into());
                // Only this poll's own event may advance the mark without waking it.
                mark += 1;
                self.publish(&mut state, &Value::Object(event));
            }
            let unused = (state.sessions.get(&candidate.key))
                .is_some_and(|session| session.activity_mark() == mark);
            let process_key = result.has_running_subprocess.then(|| {
                let mut ids = result.process_ids.clone();
                ids.sort_unstable();
                format!("{label:?}:{ids:?}")
            });
            if succeeded && unused {
                let process = Arc::downgrade(&candidate.process);
                let same = previous.is_some_and(|previous| {
                    previous.process.ptr_eq(&process)
                        && previous.mark == mark
                        && previous.process_key == process_key
                });
                quiet.insert(
                    candidate.key,
                    Quiet {
                        process,
                        mark,
                        process_key,
                        idle_snapshots: if same { 2 } else { 1 },
                    },
                );
            }
        }
        poll.quiet = quiet;
        (succeeded, elapsed)
    }
}

/// Looks at what runs in the terminals, while any does.
async fn poll_subprocesses(host: Weak<TerminalHost>) {
    let mut poll = Poll::default();
    let mut failures: u32 = 0;
    loop {
        let Some(host) = host.upgrade() else {
            return;
        };
        let running: Vec<Candidate> = {
            let state = locked(&host.state);
            (state.sessions.iter())
                .filter(|(_, session)| session.status == Status::Running)
                .filter_map(|(key, session)| {
                    Some(Candidate {
                        key: key.clone(),
                        pid: session.pid?,
                        shell: session.shell.clone(),
                        process: Arc::clone(session.process.as_ref()?),
                        mark: session.activity_mark(),
                    })
                })
                .collect()
        };
        let interval = u64::try_from(host.options.poll_interval.as_millis()).unwrap_or(u64::MAX);
        let delay = if running.is_empty() {
            failures = 0;
            interval
        } else {
            let (succeeded, elapsed) = host.poll_once(&mut poll, running).await;
            failures = if succeeded { 0 } else { (failures + 1).min(30) };
            poll_delay_ms(interval, failures, elapsed)
        };
        drop(host);
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]
#[path = "host_tests.rs"]
mod tests;

//! `PortDiscovery`: which local servers listen, whose they are, and how one is stopped.
//!
//! One scanner serves this process and Node. Node still starts terminals and most agents, so it
//! sends what it registered (`set_node_registrations`), and is asked for its process ids and told
//! of stops through [`OtherServer`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{StreamExt as _, stream};
use indexmap::{IndexMap, IndexSet};
use ortres_shared::windows_system::windows_system32_path;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use super::parse::{
    self, AgentListener, Owners, ProcListener, ProcessTable, ProcessTableRow, Server, ServerOwner,
    TerminalOwner, Variables, WebProbeSnapshot,
};
use super::{ProcNetTcpListener, parse_proc_net_tcp};
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput, ProcessRunner};
use crate::windows_tcp_listeners::query_windows_tcp_listeners;

const POLL_INTERVAL: Duration = Duration::from_secs(3);
const LSOF_TIMEOUT: &str = "5 seconds";
/// Partial output could hide another app's listener on an owned port.
const LSOF_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const PROC_FD_WALK_LIMIT: usize = 50_000;
const SOCKET_OWNER_ATTEMPTS: u32 = 3;
const WINDOWS_LISTENER_TIMEOUT: &str = "5 seconds";
const WEB_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const WEB_PROBE_CACHE_TTL: Duration = Duration::from_secs(15);
/// Bounds how long a cached Windows image name can outlive its process if its id is reused.
const WINDOWS_PROCESS_NAME_TTL: Duration = Duration::from_secs(60);
const WINDOWS_PROCESS_NAME_CONCURRENCY: usize = 4;
const WEB_PROBE_CONCURRENCY: usize = 16;
const PS_TIMEOUT: &str = "5 seconds";
const PS_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const STOP_GRACE: Duration = Duration::from_secs(3);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// `BackgroundPolicy.shouldRunOpportunisticWork`, asked before every scheduled poll.
pub type ShouldRunOpportunisticWork = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// The files `/proc` is read through. Calls block, so the scanner makes them on a blocking thread.
pub trait PortFiles: Send + Sync {
    /// The text, with invalid UTF-8 replaced.
    fn read(&self, path: &str) -> std::io::Result<String>;
    fn read_dir(&self, path: &str) -> std::io::Result<Vec<String>>;
    fn read_link(&self, path: &str) -> std::io::Result<String>;
}

/// The head of a web server's answer to a GET that follows no redirect.
#[derive(Debug, Clone, Default)]
pub struct WebAnswer {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: Option<String>,
}

/// `None` when nothing answered.
pub type GetWebPage = Arc<dyn Fn(String) -> BoxFuture<'static, Option<WebAnswer>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupSignal {
    Terminate,
    Kill,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SignalError {
    /// `ESRCH`: the whole group already exited.
    NoSuchProcess,
    /// The cause, as `Schema.Defect` writes it.
    Failed(Value),
}

/// `signalProcessGroup`.
pub type SignalGroup = Arc<dyn Fn(i64, GroupSignal) -> Result<(), SignalError> + Send + Sync>;

/// A command of an agent, named by the variable its CLI sets on each command it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    pub variable: String,
    pub command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandStop {
    /// The command is about to be signaled.
    Stopping,
    /// The signal never reached the command, so it is still running or ended by itself.
    Abandoned,
}

/// What Node's processes are at this moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtherServerState {
    /// Node and its process launcher, whose children are agent CLIs and terminal shells.
    pub pids: Vec<i64>,
    /// The variables Node's agent CLIs name their commands with.
    pub command_variables: Vec<String>,
}

/// The Node server beside this one.
pub trait OtherServer: Send + Sync {
    /// `None` when Node did not answer. Nothing is stopped then: an unknown agent CLI could be hit.
    fn state(&self) -> BoxFuture<'static, Option<OtherServerState>>;
    /// Tells Node's watchers. `false` when Node did not take it.
    fn command_stop(
        &self,
        event: CommandStop,
        commands: Vec<AgentCommand>,
    ) -> BoxFuture<'static, bool>;
}

/// `AgentCommandStopWatcher`, for agents this process runs.
pub struct AgentCommandStopWatcher {
    pub variable: String,
    pub on_event: Arc<dyn Fn(CommandStop, String) -> BoxFuture<'static, ()> + Send + Sync>,
}

pub struct PortDiscoveryServices {
    /// `process.platform`.
    pub platform: String,
    pub environment: HashMap<String, String>,
    pub runner: Arc<ProcessRunner>,
    pub files: Arc<dyn PortFiles>,
    pub get_web_page: GetWebPage,
    pub should_run_opportunistic_work: ShouldRunOpportunisticWork,
    /// This process and its process launcher.
    pub own_pids: Arc<dyn Fn() -> Vec<i64> + Send + Sync>,
    pub other_server: Arc<dyn OtherServer>,
    pub signal_group: SignalGroup,
}

/// `PreviewStopLocalServerError.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopFailure {
    NotFound,
    SharedGroup,
    Unsupported,
    SignalFailed,
}

impl StopFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::SharedGroup => "shared-group",
            Self::Unsupported => "unsupported",
            Self::SignalFailed => "signal-failed",
        }
    }
}

/// `PreviewStopLocalServerError`.
#[derive(Debug, Clone, PartialEq)]
pub struct StopError {
    pub failure: StopFailure,
    pub cause: Option<Value>,
}

impl StopError {
    fn new(failure: StopFailure) -> Self {
        Self {
            failure,
            cause: None,
        }
    }

    fn signal_failed(cause: Value) -> Self {
        Self {
            failure: StopFailure::SignalFailed,
            cause: Some(cause),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "_tag": "PreviewStopLocalServerError",
            "reason": self.failure.reason(),
        });
        if let Some(cause) = &self.cause {
            error["cause"] = cause.clone();
        }
        error
    }
}

/// A `ProcessRunError` as `Schema.Defect` writes it.
fn run_error_json(error: &ProcessRunError) -> Value {
    let (name, cause) = match error {
        ProcessRunError::ProcessSpawnError(error) => ("ProcessSpawnError", Some(&error.cause)),
        ProcessRunError::ProcessStdinError(error) => ("ProcessStdinError", Some(&error.cause)),
        ProcessRunError::ProcessOutputLimitError(_) => ("ProcessOutputLimitError", None),
        ProcessRunError::ProcessReadError(error) => ("ProcessReadError", Some(&error.cause)),
        ProcessRunError::ProcessTimeoutError(_) => ("ProcessTimeoutError", None),
    };
    let mut json = json!({ "name": name, "message": error.to_string() });
    if let Some(cause) = cause {
        json["cause"] = match (cause["_tag"].as_str(), cause["message"].as_str()) {
            (Some(name), Some(message)) => json!({ "name": name, "message": message }),
            _ => cause.clone(),
        };
    }
    json
}

type Listener = Arc<dyn Fn(Vec<Server>) + Send + Sync>;

struct Subscriber {
    id: u64,
    configured_urls: Vec<String>,
    last_snapshot: Vec<Server>,
    listener: Listener,
}

/// `ScannerState.terminalProcesses`' values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalProcesses {
    pub owner: TerminalOwner,
    pub process_ids: Vec<i64>,
}

/// Everything Node registered, which replaces what it sent before.
#[derive(Debug, Clone, Default)]
pub struct NodeRegistrations {
    pub terminals: Vec<TerminalProcesses>,
    pub running_agents: u64,
    /// How many agents have ended since Node started, so one that ran between two sends counts.
    pub ended_agents: u64,
}

struct State {
    subscribers: Vec<Subscriber>,
    watchers: Vec<(u64, Arc<AgentCommandStopWatcher>)>,
    next_id: u64,
    terminals: IndexMap<(String, String), Vec<i64>>,
    node: NodeRegistrations,
    running_agents: u64,
    /// An agent that exited, or a cache cleared with a marked listener, owes one listener read:
    /// the servers it left may still run. So does startup, for agents that ran before a restart.
    agent_scan_pending: bool,
    retain_count: u64,
    /// Dropping it ends the poll loop.
    poll: Option<oneshot::Sender<()>>,
    /// The last client left, so the next holder of the caches clears what a reused id would spoil.
    clear_caches: bool,
}

struct WebProbe {
    pid: Option<i64>,
    is_web: bool,
    expires_at: Instant,
}

struct WindowsProcessName {
    name: Option<String>,
    expires_at: Instant,
}

/// What scans remember. Its lock lets one scan run at a time.
#[derive(Default)]
struct Caches {
    web_probes: HashMap<String, WebProbe>,
    windows_process_names: HashMap<i64, WindowsProcessName>,
    socket_owners: IndexMap<String, SocketOwner>,
    socket_owner_misses: HashMap<String, u32>,
    /// Each current listener's agent thread, or `None` without one. A process keeps its launch
    /// environment, so it is read once while it listens.
    agent_threads: HashMap<i64, Option<AgentListener>>,
    lsof_missing: bool,
}

/// The process that holds a socket, and its name.
type SocketOwner = (i64, Option<String>);

pub struct PortDiscovery {
    services: PortDiscoveryServices,
    listener_discovery: bool,
    state: Mutex<State>,
    caches: tokio::sync::Mutex<Caches>,
}

/// Runs `undo` when dropped.
#[must_use]
pub struct Registration(Option<Box<dyn FnOnce() + Send + Sync>>);

impl Registration {
    pub fn new(undo: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(undo)))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(undo) = self.0.take() {
            undo();
        }
    }
}

/// Marks the agent scan as owed again when a scan is dropped before it read the listeners.
struct OwedScan<'a> {
    discovery: &'a PortDiscovery,
    done: bool,
}

impl Drop for OwedScan<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.discovery.state().agent_scan_pending = true;
        }
    }
}

fn exited_with_error(output: &ProcessRunOutput) -> bool {
    output.code.is_some_and(|code| code != 0)
}

fn is_command_not_found(error: &ProcessRunError) -> bool {
    matches!(error, ProcessRunError::ProcessSpawnError(error)
        if error.cause["_tag"] == "PlatformError" && error.cause["reason"]["_tag"] == "NotFound")
}

fn command(
    command: &str,
    args: &[&str],
    timeout: &str,
    max_output_bytes: usize,
) -> ProcessRunInput {
    ProcessRunInput {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: None,
        spawn_cwd: None,
        timeout: Some(timeout.to_owned()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: Some(max_output_bytes),
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

fn join(pids: &[i64]) -> String {
    let pids: Vec<String> = pids.iter().map(i64::to_string).collect();
    pids.join(",")
}

/// `probeWebUrl`: whether the answer is a page a browser can open.
fn is_web_page(answer: &WebAnswer) -> bool {
    let has_location = answer
        .location
        .as_deref()
        .is_some_and(|location| !location.trim().is_empty());
    if matches!(answer.status, 301 | 302 | 303 | 307 | 308) && has_location {
        return true;
    }
    if !(200..300).contains(&answer.status) || matches!(answer.status, 204 | 205) {
        return false;
    }
    let content_type = answer.content_type.as_deref().unwrap_or_default();
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("text/html")
        || essence.eq_ignore_ascii_case("application/xhtml+xml")
}

/// `findSocketOwners`; `None` when `/proc` cannot tell.
fn find_socket_owners(
    files: &dyn PortFiles,
    inodes: &IndexSet<String>,
    lsof_missing: bool,
) -> Option<IndexMap<String, SocketOwner>> {
    let mut owners: IndexMap<String, SocketOwner> = IndexMap::new();
    let mut budget = PROC_FD_WALK_LIMIT;
    for entry in files.read_dir("/proc").ok()? {
        let Some(pid) = Some(&entry)
            .filter(|entry| entry.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|entry| entry.parse::<i64>().ok())
        else {
            continue;
        };
        if owners.len() == inodes.len() || budget == 0 {
            break;
        }
        let fds = files
            .read_dir(&format!("/proc/{entry}/fd"))
            .unwrap_or_default();
        let walked = &fds[..fds.len().min(budget)];
        budget -= walked.len();
        let held: Vec<String> = walked
            .iter()
            .filter_map(|fd| {
                let link = files.read_link(&format!("/proc/{entry}/fd/{fd}")).ok()?;
                let inode = link.strip_prefix("socket:[")?.strip_suffix(']')?;
                (inodes.contains(inode) && !owners.contains_key(inode)).then(|| inode.to_owned())
            })
            .collect();
        if held.is_empty() {
            continue;
        }
        let name = files
            .read(&format!("/proc/{entry}/comm"))
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        for inode in held {
            owners.insert(inode, (pid, name.clone()));
        }
    }
    let gave_up = budget == 0 && owners.len() < inodes.len() && !lsof_missing;
    (!gave_up).then_some(owners)
}

/// The listeners of Linux's own tables; `None` when they cannot be read or relied on.
fn read_proc_listeners(files: &dyn PortFiles) -> Option<Vec<ProcNetTcpListener>> {
    let mut tables = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        match files.read(path) {
            Ok(table) => tables.push(table),
            // Kernels without IPv6 omit tcp6; a denied table can hide listeners on a shared port.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    let usable = !tables.is_empty()
        && tables
            .iter()
            .all(|table| parse::is_proc_net_tcp_table(table));
    usable.then(|| {
        tables
            .iter()
            .flat_map(|table| parse_proc_net_tcp(table))
            .collect()
    })
}

/// The agent thread in a process's environment. Its parent is compared with `server_pids`.
fn read_proc_listener(
    files: &dyn PortFiles,
    pid: i64,
    server_pids: &[i64],
) -> Option<AgentListener> {
    let environ = files.read(&format!("/proc/{pid}/environ")).ok()?;
    let thread_id = parse::parse_proc_environ_thread(&environ)?;
    let is_devtools = files
        .read(&format!("/proc/{pid}/cmdline"))
        .is_ok_and(|command| parse::has_devtools_port(&command));
    if is_devtools {
        return None;
    }
    let parent = files
        .read(&format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| parse::parse_proc_stat_parent(&stat));
    Some(AgentListener {
        thread_id,
        is_agent_cli: parent.is_some_and(|parent| server_pids.contains(&parent)),
    })
}

impl PortDiscovery {
    pub fn new(services: PortDiscoveryServices) -> Self {
        Self {
            // `0` turns off listener discovery; configured URLs are still probed.
            listener_discovery: services
                .environment
                .get("ORTRES_PORT_DISCOVERY")
                .is_none_or(|value| value != "0"),
            services,
            state: Mutex::new(State {
                subscribers: Vec::new(),
                watchers: Vec::new(),
                next_id: 0,
                terminals: IndexMap::new(),
                node: NodeRegistrations::default(),
                running_agents: 0,
                agent_scan_pending: true,
                retain_count: 0,
                poll: None,
                clear_caches: false,
            }),
            caches: tokio::sync::Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn caches(&self) -> tokio::sync::MutexGuard<'_, Caches> {
        let mut caches = self.caches.lock().await;
        self.clear_left_caches(&mut caches);
        caches
    }

    /// Ids of processes nobody watched can be reused, so what the last client left is not kept.
    fn clear_left_caches(&self, caches: &mut Caches) {
        let mut state = self.state();
        if !std::mem::take(&mut state.clear_caches) {
            return;
        }
        caches.socket_owners.clear();
        caches.socket_owner_misses.clear();
        if caches.agent_threads.values().any(Option::is_some) {
            state.agent_scan_pending = true;
        }
        caches.agent_threads.clear();
    }

    async fn blocking<T: Send + 'static>(
        &self,
        read: impl FnOnce(&dyn PortFiles) -> T + Send + 'static,
    ) -> Option<T> {
        let files = Arc::clone(&self.services.files);
        tokio::task::spawn_blocking(move || read(files.as_ref()))
            .await
            .ok()
    }

    /// The processes whose direct children are agent CLIs and terminal shells.
    async fn servers(&self) -> Option<OtherServerState> {
        let mut servers = self.services.other_server.state().await?;
        servers.pids.extend((self.services.own_pids)());
        Some(servers)
    }

    async fn read_agent_threads(&self, caches: &mut Caches, pids: &[i64]) {
        let unread: Vec<i64> = pids
            .iter()
            .copied()
            .filter(|pid| !caches.agent_threads.contains_key(pid))
            .collect();
        let read = if unread.is_empty() {
            Some(HashMap::new())
        } else {
            self.read_listeners(unread).await
        };
        if read.is_none() {
            self.state().agent_scan_pending = true;
        }
        let mut read = read.unwrap_or_default();
        let mut cached = std::mem::take(&mut caches.agent_threads);
        caches.agent_threads = pids
            .iter()
            .filter_map(|pid| Some((*pid, cached.remove(pid).or_else(|| read.remove(pid))?)))
            .collect();
    }

    async fn read_listeners(&self, pids: Vec<i64>) -> Option<HashMap<i64, Option<AgentListener>>> {
        let servers = self.servers().await?.pids;
        if self.services.platform == "linux" {
            return self
                .blocking(move |files| {
                    pids.into_iter()
                        .map(|pid| (pid, read_proc_listener(files, pid, &servers)))
                        .collect()
                })
                .await;
        }
        let pids = join(&pids);
        let args = ["-E", "-ww", "-o", "pid=,ppid=,command=", "-p", &pids];
        let input = command("ps", &args, PS_TIMEOUT, PS_MAX_OUTPUT_BYTES);
        let output = self.services.runner.run(input).await.ok()?;
        Some(parse::parse_ps_environment_threads(
            &output.stdout,
            &servers,
        ))
    }

    /// `withAgentOwners`. Runs only once a listener snapshot exists, so a failed one leaves the
    /// scan pending.
    async fn with_agent_owners(
        &self,
        caches: &mut Caches,
        mut owners: Owners,
        pids: &[i64],
    ) -> Owners {
        self.state().agent_scan_pending = false;
        let mut owed = OwedScan {
            discovery: self,
            done: false,
        };
        let unowned: Vec<i64> = pids
            .iter()
            .copied()
            .filter(|pid| !owners.contains_key(pid))
            .collect();
        self.read_agent_threads(caches, &unowned).await;
        owed.done = true;
        for (pid, listener) in &caches.agent_threads {
            if let Some(listener) = listener.as_ref().filter(|listener| !listener.is_agent_cli) {
                owners.insert(*pid, ServerOwner::Agent(listener.thread_id.clone()));
            }
        }
        owners
    }

    async fn resolve_owners(
        &self,
        caches: &mut Caches,
        terminal_owners: &Owners,
        agents_possible: bool,
        pids: &[i64],
    ) -> Owners {
        let owners = terminal_owners.clone();
        if agents_possible {
            self.with_agent_owners(caches, owners, pids).await
        } else {
            owners
        }
    }

    /// `scanProcListeners`.
    async fn scan_proc_listeners(
        &self,
        caches: &mut Caches,
        terminal_owners: &Owners,
        agents_possible: bool,
    ) -> Option<Vec<Server>> {
        if self.services.platform != "linux" {
            return None;
        }
        let listeners = self.blocking(read_proc_listeners).await??;
        let inodes: IndexSet<String> = listeners
            .iter()
            .map(|listener| listener.inode.clone())
            .collect();
        // Walk fds only for sockets without a known owner; stop after repeated misses for
        // inaccessible or exited processes.
        let unseen: IndexSet<String> = inodes
            .iter()
            .filter(|inode| {
                let misses = caches.socket_owner_misses.get(*inode).copied();
                !caches.socket_owners.contains_key(*inode)
                    && misses.unwrap_or(0) < SOCKET_OWNER_ATTEMPTS
            })
            .cloned()
            .collect();
        let mut found = IndexMap::new();
        if !unseen.is_empty() {
            let lsof_missing = caches.lsof_missing;
            let wanted = unseen.clone();
            found = self
                .blocking(move |files| find_socket_owners(files, &wanted, lsof_missing))
                .await??;
        }
        caches
            .socket_owner_misses
            .retain(|inode, _| inodes.contains(inode));
        for inode in unseen {
            if !found.contains_key(&inode) {
                *caches.socket_owner_misses.entry(inode).or_insert(0) += 1;
            }
        }
        caches.socket_owners.extend(found);
        caches
            .socket_owners
            .retain(|inode, _| inodes.contains(inode));
        let pids: IndexSet<i64> = caches.socket_owners.values().map(|(pid, _)| *pid).collect();
        let pids: Vec<i64> = pids.into_iter().collect();
        let owners = self
            .resolve_owners(caches, terminal_owners, agents_possible, &pids)
            .await;
        let listeners = listeners
            .into_iter()
            .map(|listener| ProcListener {
                port: listener.port,
                holder: caches.socket_owners.get(&listener.inode).cloned(),
            })
            .collect();
        Some(parse::discovered_proc_listeners(listeners, &owners))
    }

    /// `probeWebServers`. Only configured URLs are requested. Owned listeners are listed as plain
    /// HTTP without a request: owning a process says nothing about its protocol, and HTTP or TLS
    /// bytes break binary ones such as Unity's test runner or Steam's IPC.
    async fn probe_web_servers(
        &self,
        caches: &mut Caches,
        servers: Vec<Server>,
        configured_urls: &[String],
    ) -> WebProbeSnapshot {
        let now = Instant::now();
        let groups = parse::make_web_probe_groups(&servers, configured_urls);
        let cached = &caches.web_probes;
        let probed: Vec<_> = stream::iter(groups)
            .map(|group| async move {
                let known = cached
                    .get(&group.configured_key)
                    .filter(|probe| probe.pid == group.server.pid && probe.expires_at > now);
                match known {
                    Some(probe) => (probe.is_web, Some(probe.expires_at), group),
                    None => {
                        let page = (self.services.get_web_page)(group.url.clone());
                        let answer = timeout(WEB_PROBE_TIMEOUT, page).await.ok().flatten();
                        (answer.as_ref().is_some_and(is_web_page), None, group)
                    }
                }
            })
            .buffered(WEB_PROBE_CONCURRENCY)
            .collect()
            .await;
        let completed = Instant::now();
        caches
            .web_probes
            .retain(|_, probe| probe.expires_at > completed);
        let mut configured = HashMap::new();
        for (is_web, expires_at, group) in probed {
            let probe = WebProbe {
                pid: group.server.pid,
                is_web,
                expires_at: expires_at.unwrap_or(completed + WEB_PROBE_CACHE_TTL),
            };
            caches
                .web_probes
                .insert(group.configured_key.clone(), probe);
            if is_web {
                let server = Server {
                    url: group.url,
                    ..group.server
                };
                configured.insert(group.configured_key, server);
            }
        }
        WebProbeSnapshot {
            discovered: servers.into_iter().filter(Server::is_owned).collect(),
            configured,
        }
    }

    /// `withWindowsProcessNames`: tasklist takes 200-300 ms for each id, so names are cached.
    async fn with_windows_process_names(
        &self,
        caches: &mut Caches,
        mut snapshot: WebProbeSnapshot,
    ) -> WebProbeSnapshot {
        let pids: IndexSet<i64> = snapshot
            .discovered
            .iter()
            .chain(snapshot.configured.values())
            .filter_map(|server| server.pid)
            .collect();
        let now = Instant::now();
        let names = &mut caches.windows_process_names;
        names.retain(|pid, name| pids.contains(pid) && name.expires_at > now);
        let environment = &self.services.environment;
        let tasklist =
            windows_system32_path(&|name| environment.get(name).cloned(), "tasklist.exe");
        let missing: Vec<i64> = pids
            .into_iter()
            .filter(|pid| !names.contains_key(pid))
            .collect();
        let fetched: Vec<_> = stream::iter(missing)
            .map(|pid| {
                let filter = format!("PID eq {pid}");
                let args = ["/FO", "CSV", "/NH", "/FI", &filter];
                let run = self.services.runner.run(command(
                    &tasklist,
                    &args,
                    WINDOWS_LISTENER_TIMEOUT,
                    64 * 1024,
                ));
                async move {
                    let output = run.await.ok().filter(|output| !exited_with_error(output))?;
                    let name = parse::parse_tasklist_process_name(&output.stdout, pid);
                    Some((pid, name))
                }
            })
            .buffered(WINDOWS_PROCESS_NAME_CONCURRENCY)
            .collect()
            .await;
        for (pid, name) in fetched.into_iter().flatten() {
            let expires_at = now + WINDOWS_PROCESS_NAME_TTL;
            names.insert(pid, WindowsProcessName { name, expires_at });
        }
        let servers = snapshot
            .discovered
            .iter_mut()
            .chain(snapshot.configured.values_mut());
        for server in servers.filter(|server| server.process_name.is_none()) {
            let name = server.pid.and_then(|pid| names.get(&pid));
            server.process_name = name.and_then(|name| name.name.clone());
        }
        snapshot
    }

    fn log_failed_probe(&self, probe: &str, error: &ProcessRunError) {
        tracing::debug!(
            %error,
            probe,
            platform = %self.services.platform,
            "preview port process probe failed; probing configured URLs only"
        );
    }

    /// `scanUnlocked`; the caller holds the lock.
    async fn scan_locked(
        &self,
        caches: &mut Caches,
        configured_urls: &[String],
    ) -> WebProbeSnapshot {
        let listeners = if self.listener_discovery {
            match self.read_listener_servers(caches, configured_urls).await {
                Some(listeners) => listeners,
                None => return WebProbeSnapshot::default(),
            }
        } else {
            Vec::new()
        };
        let snapshot = self
            .probe_web_servers(caches, listeners, configured_urls)
            .await;
        if self.listener_discovery && self.services.platform == "win32" {
            return self.with_windows_process_names(caches, snapshot).await;
        }
        snapshot
    }

    /// The listeners of this machine; `None` when no listener could be shown.
    async fn read_listener_servers(
        &self,
        caches: &mut Caches,
        configured_urls: &[String],
    ) -> Option<Vec<Server>> {
        let is_windows = self.services.platform == "win32";
        let mut terminal_owners = Owners::new();
        // A server an agent started can outlive the agent, so listeners are read while the last
        // scan still found one.
        let agents_possible = {
            let state = self.state();
            let own = state
                .terminals
                .iter()
                .map(|((thread_id, terminal_id), ids)| {
                    let owner = TerminalOwner {
                        thread_id: thread_id.clone(),
                        terminal_id: terminal_id.clone(),
                    };
                    (owner, ids)
                });
            let node = state.node.terminals.iter();
            let node = node.map(|terminal| (terminal.owner.clone(), &terminal.process_ids));
            for (owner, process_ids) in own.chain(node) {
                for pid in process_ids {
                    terminal_owners.insert(*pid, ServerOwner::Terminal(owner.clone()));
                }
            }
            !is_windows
                && (state.running_agents + state.node.running_agents > 0
                    || state.agent_scan_pending
                    || caches.agent_threads.values().any(Option::is_some))
        };
        if terminal_owners.is_empty() && configured_urls.is_empty() && !agents_possible {
            return None;
        }
        if is_windows {
            let runner = &self.services.runner;
            let listeners = match query_windows_tcp_listeners(runner, "netstat.exe").await {
                Ok(listeners) => listeners.unwrap_or_default(),
                Err(error) => {
                    self.log_failed_probe("windows-listeners", &error);
                    Vec::new()
                }
            };
            let servers = parse::discovered_windows_listeners(&listeners, &terminal_owners);
            return Some(servers);
        }
        let from_proc = self
            .scan_proc_listeners(caches, &terminal_owners, agents_possible)
            .await;
        if from_proc.is_some() {
            return from_proc;
        }
        if caches.lsof_missing {
            return Some(Vec::new());
        }
        let args = ["-iTCP", "-sTCP:LISTEN", "-P", "-n", "-F", "pcn"];
        let input = command("lsof", &args, LSOF_TIMEOUT, LSOF_MAX_OUTPUT_BYTES);
        let error = match self.services.runner.run(input).await {
            Ok(output) => {
                let pids = parse::lsof_process_ids(&output.stdout);
                let owners = self
                    .resolve_owners(caches, &terminal_owners, agents_possible, &pids)
                    .await;
                return Some(parse::parse_lsof_output(&output.stdout, &owners));
            }
            Err(error) => error,
        };
        self.log_failed_probe("lsof", &error);
        if !is_command_not_found(&error) {
            return Some(Vec::new());
        }
        caches.lsof_missing = true;
        // Without lsof, a bounded and partial walk of /proc is the only discovery there is.
        let partial = self
            .scan_proc_listeners(caches, &terminal_owners, agents_possible)
            .await;
        Some(partial.unwrap_or_default())
    }

    /// `scan`.
    pub async fn scan(&self, configured_urls: &[String]) -> Vec<Server> {
        let normalized = parse::normalize_configured_urls(configured_urls);
        let snapshot = {
            let mut caches = self.caches().await;
            self.scan_locked(&mut caches, &normalized).await
        };
        parse::project_web_probe_snapshot(&snapshot, &normalized)
    }

    async fn poll_tick(&self) {
        let configured_urls: IndexSet<String> = self
            .state()
            .subscribers
            .iter()
            .flat_map(|subscriber| subscriber.configured_urls.iter().cloned())
            .collect();
        let configured_urls: Vec<String> = configured_urls.into_iter().collect();
        let snapshot = {
            let mut caches = self.caches().await;
            self.scan_locked(&mut caches, &configured_urls).await
        };
        let mut changed = Vec::new();
        for subscriber in &mut self.state().subscribers {
            let next = parse::project_web_probe_snapshot(&snapshot, &subscriber.configured_urls);
            if !parse::servers_equal(&subscriber.last_snapshot, &next) {
                subscriber.last_snapshot.clone_from(&next);
                changed.push((Arc::clone(&subscriber.listener), next));
            }
        }
        for (listener, servers) in changed {
            listener(servers);
        }
    }

    async fn poll_if_retained(&self) {
        if self.state().retain_count > 0 {
            self.poll_tick().await;
        }
    }

    /// `retain`: keeps the scanner polling until the registration is dropped. The first one has
    /// polled once when this returns. Nothing polls while nobody retains it.
    pub async fn retain(self: &Arc<Self>) -> Registration {
        let polling = {
            let mut state = self.state();
            state.retain_count += 1;
            (state.retain_count == 1).then(|| {
                let (stop, stopped) = oneshot::channel();
                state.poll = Some(stop);
                stopped
            })
        };
        let discovery = Arc::clone(self);
        let registration = Registration::new(move || discovery.release());
        if let Some(stopped) = polling {
            tokio::spawn(Arc::clone(self).poll_while_retained(stopped));
            self.poll_tick().await;
        }
        registration
    }

    /// A poll that has started is finished, as other callers wait for its lock.
    async fn poll_while_retained(self: Arc<Self>, mut stopped: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                () = sleep(POLL_INTERVAL) => {}
            }
            if (self.services.should_run_opportunistic_work)().await {
                self.poll_if_retained().await;
            }
        }
    }

    fn release(&self) {
        {
            let mut state = self.state();
            state.retain_count = state.retain_count.saturating_sub(1);
            if state.retain_count > 0 {
                return;
            }
            state.poll = None;
            state.clear_caches = true;
        }
        // A running scan holds the lock; whoever takes it next clears them.
        if let Ok(mut caches) = self.caches.try_lock() {
            self.clear_left_caches(&mut caches);
        }
    }

    /// `subscribe`: `listener` gets each list that differs from the one before.
    pub fn subscribe(
        self: &Arc<Self>,
        configured_urls: &[String],
        initial_snapshot: Vec<Server>,
        listener: impl Fn(Vec<Server>) + Send + Sync + 'static,
    ) -> Registration {
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            state.subscribers.push(Subscriber {
                id,
                configured_urls: parse::normalize_configured_urls(configured_urls),
                last_snapshot: initial_snapshot,
                listener: Arc::new(listener),
            });
            id
        };
        let discovery = Arc::clone(self);
        Registration::new(move || {
            let mut state = discovery.state();
            state.subscribers.retain(|subscriber| subscriber.id != id);
        })
    }

    /// `registerTerminalProcesses`.
    pub fn register_terminal_processes(
        &self,
        thread_id: &str,
        terminal_id: &str,
        process_ids: &[u64],
    ) {
        let process_ids: Vec<i64> = process_ids
            .iter()
            .filter_map(|pid| i64::try_from(*pid).ok())
            .filter(|pid| *pid > 0)
            .collect();
        if process_ids.is_empty() {
            return self.unregister_terminal(thread_id, terminal_id);
        }
        let key = (thread_id.to_owned(), terminal_id.to_owned());
        self.state().terminals.insert(key, process_ids);
    }

    /// `unregisterTerminal`.
    pub fn unregister_terminal(&self, thread_id: &str, terminal_id: &str) {
        let key = (thread_id.to_owned(), terminal_id.to_owned());
        self.state().terminals.shift_remove(&key);
    }

    pub fn set_node_registrations(&self, registrations: NodeRegistrations) {
        let mut state = self.state();
        if registrations.ended_agents != state.node.ended_agents {
            state.agent_scan_pending = true;
        }
        state.node = registrations;
    }

    /// `trackAgent`: counts a running agent until the registration is dropped. While one runs, any
    /// listener may be a server it started.
    pub fn track_agent(self: &Arc<Self>) -> Registration {
        self.state().running_agents += 1;
        let discovery = Arc::clone(self);
        Registration::new(move || {
            let mut state = discovery.state();
            state.running_agents -= 1;
            state.agent_scan_pending = true;
        })
    }

    /// `watchAgentCommandStops`.
    pub fn watch_agent_command_stops(
        self: &Arc<Self>,
        watcher: AgentCommandStopWatcher,
    ) -> Registration {
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            state.watchers.push((id, Arc::new(watcher)));
            id
        };
        let discovery = Arc::clone(self);
        Registration::new(move || discovery.state().watchers.retain(|(known, _)| *known != id))
    }

    /// `readEnvironmentVariables`: each process's launch values for `names`. One that cannot be
    /// read is left out.
    async fn read_environment_variables(
        &self,
        pids: [i64; 2],
        names: Vec<String>,
    ) -> HashMap<i64, Variables> {
        if self.services.platform == "linux" {
            let read = move |files: &dyn PortFiles| {
                pids.into_iter()
                    .filter_map(|pid| {
                        let raw = files.read(&format!("/proc/{pid}/environ")).ok()?;
                        let entries = raw.split('\0');
                        Some((pid, parse::parse_environment_variables(entries, &names)))
                    })
                    .collect()
            };
            return self.blocking(read).await.unwrap_or_default();
        }
        let ids = join(&pids);
        let args = ["-E", "-ww", "-o", "pid=,command=", "-p", &ids];
        let lines = |args: &[&str]| {
            let input = command("ps", args, PS_TIMEOUT, PS_MAX_OUTPUT_BYTES);
            let run = self.services.runner.run(input);
            async move {
                let output = run.await.ok();
                output.map_or_else(IndexMap::new, |output| {
                    parse::parse_ps_command_lines(&output.stdout)
                })
            }
        };
        // `ps -E` prints the environment after the arguments, so the arguments alone are read
        // separately and only what follows them counts as environment.
        let (with_environment, arguments_only) = tokio::join!(lines(&args), lines(&args[1..]));
        with_environment
            .iter()
            .filter_map(|(pid, line)| {
                let environment = line.strip_prefix(arguments_only.get(pid)?.as_str())?;
                let entries = environment.split(ortres_shared::js_text::is_js_space);
                Some((*pid, parse::parse_environment_variables(entries, &names)))
            })
            .collect()
    }

    /// Fails when `ps` does, so an empty table never reads as every process having exited.
    async fn read_process_table(&self) -> Result<ProcessTable, StopError> {
        let args = ["-A", "-o", "pid=,ppid=,pgid="];
        let input = command("ps", &args, PS_TIMEOUT, PS_MAX_OUTPUT_BYTES);
        let output = self.services.runner.run(input).await;
        let output = output.map_err(|error| StopError::signal_failed(run_error_json(&error)))?;
        if exited_with_error(&output) {
            return Err(StopError::new(StopFailure::SignalFailed));
        }
        Ok(parse::parse_process_table(&output.stdout))
    }

    /// `false` when the whole group already exited.
    fn signal_group(&self, group: i64, signal: GroupSignal) -> Result<bool, StopError> {
        match (self.services.signal_group)(group, signal) {
            Ok(()) => Ok(true),
            Err(SignalError::NoSuchProcess) => Ok(false),
            Err(SignalError::Failed(cause)) => Err(StopError::signal_failed(cause)),
        }
    }

    /// `agentCommandStops`: who hears that signaling the group stops an agent's command.
    async fn agent_command_stops(
        &self,
        leader: Option<ProcessTableRow>,
        node_variables: Vec<String>,
    ) -> CommandStops {
        let own: Vec<_> = {
            let state = self.state();
            let watchers = state.watchers.iter();
            watchers.map(|(_, watcher)| Arc::clone(watcher)).collect()
        };
        let names: IndexSet<String> = own
            .iter()
            .map(|watcher| watcher.variable.clone())
            .chain(node_variables.iter().cloned())
            .collect();
        let Some(leader) = leader.filter(|_| !names.is_empty()) else {
            return CommandStops::default();
        };
        let pids = [leader.pid, leader.ppid];
        let names = names.into_iter().collect();
        let variables = self.read_environment_variables(pids, names).await;
        let commands = parse::agent_commands_in_group(&variables, leader);
        let own = own
            .into_iter()
            .filter_map(|watcher| {
                let command = commands.get(&watcher.variable)?.clone();
                Some((watcher, command))
            })
            .collect();
        let node = commands
            .iter()
            .filter(|(variable, _)| node_variables.contains(*variable))
            .map(|(variable, command)| AgentCommand {
                variable: variable.clone(),
                command: command.clone(),
            })
            .collect();
        CommandStops { own, node }
    }

    /// `false` when Node did not take it.
    async fn tell_command_stops(&self, stops: &CommandStops, event: CommandStop) -> bool {
        for (watcher, command) in &stops.own {
            (watcher.on_event)(event, command.clone()).await;
        }
        if stops.node.is_empty() {
            return true;
        }
        let node = &self.services.other_server;
        node.command_stop(event, stops.node.clone()).await
    }

    /// `signalUntilStopped`.
    async fn signal_until_stopped(&self, pid: i64, port: u16) -> Result<(), StopError> {
        if self.services.platform == "win32" {
            return Err(StopError::new(StopFailure::Unsupported));
        }
        {
            // A socket can outlive its cached owner. The lock waits for a running scan, so the
            // next one confirms who holds the socket before a signal is sent.
            let mut caches = self.caches().await;
            caches.socket_owners.retain(|_, (owner, _)| *owner != pid);
            // The pid comes from a client, so only a server this scan attributes to a thread is
            // signaled, from its environment as read now.
            caches.agent_threads.remove(&pid);
            self.state().agent_scan_pending = true;
        }
        let listed = self
            .scan(&[])
            .await
            .iter()
            .any(|server| server.pid == Some(pid) && server.port == port && server.is_owned());
        if !listed {
            return Err(StopError::new(StopFailure::NotFound));
        }
        let table = self.read_process_table().await?;
        // It exited after the scan, so there is nothing left to stop.
        if !table.contains_key(&pid) {
            return Ok(());
        }
        let Some(servers) = self.servers().await else {
            let cause = "Node did not answer which processes are its own";
            return Err(StopError::signal_failed(json!(cause)));
        };
        let Some(group) = parse::stoppable_process_group(&table, pid, &servers.pids) else {
            return Err(StopError::new(StopFailure::SharedGroup));
        };
        // Told before the signal, since the CLI can report the exit before a later step runs.
        let stops = self
            .agent_command_stops(table.get(&group).copied(), servers.command_variables)
            .await;
        if !self.tell_command_stops(&stops, CommandStop::Stopping).await {
            self.tell_command_stops(&stops, CommandStop::Abandoned)
                .await;
            let cause = "Node did not answer that an agent's command is being stopped";
            return Err(StopError::signal_failed(json!(cause)));
        }
        let signaled = self.signal_group(group, GroupSignal::Terminate);
        if signaled != Ok(true) {
            self.tell_command_stops(&stops, CommandStop::Abandoned)
                .await;
            return signaled.map(|_| ());
        }
        // While one of the group's original members is still in it, the group has not been reused,
        // so SIGKILL goes only to the job that ignored SIGTERM.
        let members: Vec<i64> = table
            .values()
            .filter(|row| row.pgid == group)
            .map(|row| row.pid)
            .collect();
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            sleep(STOP_POLL_INTERVAL).await;
            let running = self.read_process_table().await.is_ok_and(|current| {
                let mut members = members.iter().filter_map(|pid| current.get(pid));
                members.any(|row| row.pgid == group)
            });
            if !running {
                return Ok(());
            }
        }
        self.signal_group(group, GroupSignal::Kill).map(|_| ())
    }

    /// `stopServer`: stops a listed server's process group, never a server of ours, an agent CLI,
    /// or a shell.
    pub async fn stop_server(&self, pid: i64, port: u16) -> Result<(), StopError> {
        self.signal_until_stopped(pid, port).await?;
        // Subscribers see the server leave now rather than on the next poll.
        self.poll_if_retained().await;
        Ok(())
    }
}

#[derive(Default)]
struct CommandStops {
    own: Vec<(Arc<AgentCommandStopWatcher>, String)>,
    node: Vec<AgentCommand>,
}

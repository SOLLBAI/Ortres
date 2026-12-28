//! Port of `apps/server/src/process/agentScope.ts` for the agents that ortresd starts: on Linux
//! each runs in its own systemd scope, with less claim on memory and CPU than the server.
//!
//! Node ends what a killed server left in the slice before it starts ortresd. ortresd must not do
//! that again: the slice then holds Node's own agents too.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use ortres_shared::agent_scope::{
    AgentScope, AgentScopeCommand, AgentScopeShape, AgentSystemdScope, agent_scope_command,
};
use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path_on;
use sha2::{Digest as _, Sha256};
use tokio::sync::OnceCell;

use crate::resource_monitor::host_resources::node_os;

const AGENT_SLICE: &str = "app-t3code-agents.slice";
/// Owns every agent slice and competes with the server's unit or scope under app.slice.
const AGENTS_PARENT_SLICE: &str = "app-t3code.slice";
/// Low weights yield CPU and disk to the server under contention. TasksMax keeps agents below
/// logind's 33% per-user task limit, leaving forks for the server.
const AGENTS_PARENT_PROPERTIES: [&str; 3] = ["CPUWeight=10", "IOWeight=10", "TasksMax=25%"];
/// systemd's default 90 s stop timeout would outlast the wait for leftover agents. Delegation
/// lets rootless containers manage their own cgroups.
const SCOPE_OPTIONS: [&str; 2] = ["--property=TimeoutStopSec=10s", "--property=Delegate=yes"];
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const STOPPING_POLL_INTERVAL: Duration = Duration::from_millis(100);
const STOPPING_POLL_ATTEMPTS: usize = 20;
const CLEAR_FAILED_INTERVAL: Duration = Duration::from_secs(1);
const CLEAR_FAILED_ATTEMPTS: usize = 120;
const MAX_TRACKED_THREADS: usize = 500;
const GIB: u64 = 1024 * 1024 * 1024;

/// `ownedAgentSlice`.
fn owned_agent_slice(state_dir: &str) -> String {
    let hash = format!("{:x}", Sha256::digest(state_dir.as_bytes()));
    format!("app-t3code-agents-{}.slice", &hash[..12])
}

/// `agentSliceMemoryLimits`: agents leave about 6 GB free before throttling and 4 GB before an
/// OOM kill. Without swap, MemoryHigh stalls every agent and never reaches the kill.
fn memory_limits(total: u64, has_swap: bool) -> [String; 2] {
    let high = if has_swap {
        total.saturating_sub(6 * GIB).max(total / 2).to_string()
    } else {
        "infinity".to_owned()
    };
    let max = total.saturating_sub(4 * GIB).max(total - total.div_ceil(4));
    [format!("MemoryHigh={high}"), format!("MemoryMax={max}")]
}

/// `ScopeState`.
#[derive(Debug, Clone, Default)]
struct ScopeState {
    load_state: String,
    active_state: String,
    result: String,
    oom_kills: Option<u64>,
    populated: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeStatus {
    OomKilled,
    Gone,
    Running,
    Stopping,
}

/// `classifyScope`: pipes can close before systemd records oom-kill; stopping, empty or
/// OOM-counted scopes remain pending.
fn classify_scope(state: &ScopeState) -> ScopeStatus {
    if state.result == "oom-kill" {
        return ScopeStatus::OomKilled;
    }
    if state.load_state != "loaded" || matches!(&*state.active_state, "inactive" | "failed") {
        return ScopeStatus::Gone;
    }
    if state.active_state == "deactivating"
        || state.oom_kills.unwrap_or(0) > 0
        || state.populated == Some(false)
    {
        return ScopeStatus::Stopping;
    }
    ScopeStatus::Running
}

fn parse_key_values(text: &str) -> HashMap<&str, &str> {
    let lines = text.lines().filter_map(|line| line.split_once('='));
    lines.map(|(key, value)| (key, value.trim())).collect()
}

fn parse_cgroup_counter(text: &str, key: &str) -> Option<u64> {
    let mut lines = text.lines().filter_map(|line| line.split_once(' '));
    lines.find(|(name, _)| *name == key)?.1.parse().ok()
}

#[derive(Debug, Clone, Default)]
struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// `None` when the command could not run or took too long.
type Run = Arc<dyn Fn(String, Vec<String>) -> BoxFuture<'static, Option<Ran>> + Send + Sync>;

fn run_command() -> Run {
    Arc::new(|command, args| {
        async move {
            let output = tokio::process::Command::new(command)
                .args(args)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output();
            let output = tokio::time::timeout(RUN_TIMEOUT, output).await.ok()?.ok()?;
            Some(Ran {
                code: output.status.code()?,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }
        .boxed()
    })
}

struct Host {
    run: Run,
    environment: HashMap<String, String>,
    cgroup_root: PathBuf,
    meminfo: PathBuf,
    total_memory: Arc<dyn Fn() -> u64 + Send + Sync>,
}

/// The user's systemd, once a probe found that it makes scopes.
#[derive(Clone)]
struct Systemd {
    systemd_run: String,
    systemctl: String,
    runtime_dir: String,
    supports_oom_policy: bool,
}

struct Tracked {
    thread_id: String,
    unit: String,
    oom_killed: bool,
    /// It serves other threads too: tracked only for OOM diagnosis on old systemd.
    shared: bool,
}

struct Scopes {
    host: Host,
    owned_slice: String,
    systemd: OnceCell<Option<Systemd>>,
    /// The memory and swap that the limits now in force came from.
    applied: tokio::sync::Mutex<Option<(u64, bool)>>,
    /// The oldest first.
    tracked: Mutex<VecDeque<Tracked>>,
}

fn user(args: &[&str]) -> Vec<String> {
    let args = std::iter::once("--user").chain(args.iter().copied());
    args.map(str::to_owned).collect()
}

impl Scopes {
    fn new(host: Host, state_dir: &str) -> Self {
        Self {
            host,
            owned_slice: owned_agent_slice(state_dir),
            systemd: OnceCell::new(),
            applied: tokio::sync::Mutex::default(),
            tracked: Mutex::default(),
        }
    }

    fn tracked(&self) -> MutexGuard<'_, VecDeque<Tracked>> {
        self.tracked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run(&self, command: &str, args: Vec<String>) -> Option<Ran> {
        (self.host.run)(command.to_owned(), args).await
    }

    fn cgroup_file(&self, control_group: &str, file: &str) -> PathBuf {
        let group = control_group.trim_start_matches('/');
        self.host.cgroup_root.join(group).join(file)
    }

    async fn read_cgroup_file(&self, control_group: &str, file: &str) -> String {
        if control_group.is_empty() {
            return String::new();
        }
        let read = tokio::fs::read_to_string(self.cgroup_file(control_group, file)).await;
        read.unwrap_or_default()
    }

    async fn systemd(&self) -> Option<&Systemd> {
        self.systemd.get_or_init(|| self.probe()).await.as_ref()
    }

    async fn probe(&self) -> Option<Systemd> {
        let environment = &self.host.environment;
        let runtime_dir = environment
            .get("XDG_RUNTIME_DIR")
            .filter(|it| !it.is_empty())?;
        let systemd_run = resolve_command_path_on("linux", "systemd-run", environment)?;
        let systemctl = resolve_command_path_on("linux", "systemctl", environment)?;
        // Scopes take OOMPolicy from systemd 253; older managers still get scopes.
        let supports_oom_policy = self
            .makes_scopes(&systemd_run, &["--property=OOMPolicy=stop"])
            .await;
        if !supports_oom_policy && !self.makes_scopes(&systemd_run, &[]).await {
            tracing::info!("Agent scopes are off: no systemd user manager");
            return None;
        }
        let systemd = Systemd {
            systemd_run,
            systemctl,
            runtime_dir: runtime_dir.clone(),
            supports_oom_policy,
        };
        self.apply_memory_limits(&systemd).await;
        self.set_properties(&systemd, AGENTS_PARENT_SLICE, &AGENTS_PARENT_PROPERTIES)
            .await;
        tracing::info!(
            slice = AGENT_SLICE,
            supports_oom_policy,
            "Agent scopes are on"
        );
        Some(systemd)
    }

    async fn makes_scopes(&self, systemd_run: &str, options: &[&str]) -> bool {
        let slice = format!("--slice={AGENT_SLICE}");
        let mut args = vec!["--scope", "--quiet", "--collect", &slice];
        args.extend(SCOPE_OPTIONS);
        args.extend(options);
        args.extend(["--", "true"]);
        let ran = self.run(systemd_run, user(&args)).await;
        ran.is_some_and(|ran| ran.code == 0)
    }

    async fn set_properties(&self, systemd: &Systemd, slice: &str, properties: &[&str]) -> bool {
        let mut args = vec!["set-property", "--runtime", slice];
        args.extend(properties);
        let ran = self.run(&systemd.systemctl, user(&args)).await;
        if ran.as_ref().is_some_and(|ran| ran.code == 0) {
            return true;
        }
        let stderr = ran.map(|ran| ran.stderr).unwrap_or_default();
        tracing::warn!(
            slice,
            ?properties,
            stderr = stderr.trim(),
            "Could not set resource limits on an agents slice"
        );
        false
    }

    /// VMs and containers can resize RAM live, so each launch checks the total again. The next
    /// launch retries a failed update.
    async fn apply_memory_limits(&self, systemd: &Systemd) {
        let mut applied = self.applied.lock().await;
        let total = (self.host.total_memory)();
        // An unreadable meminfo keeps the throttle.
        let meminfo = tokio::fs::read_to_string(&self.host.meminfo).await;
        let has_swap = !meminfo.unwrap_or_default().lines().any(|line| {
            let swap = line.strip_prefix("SwapTotal:");
            swap.is_some_and(|swap| swap.trim_start() == "0 kB")
        });
        if *applied == Some((total, has_swap)) {
            return;
        }
        let [high, max] = memory_limits(total, has_swap);
        if self
            .set_properties(systemd, AGENT_SLICE, &[&high, &max])
            .await
        {
            *applied = Some((total, has_swap));
        }
    }

    async fn read_scope(&self, systemctl: &str, unit: &str) -> Option<ScopeState> {
        let properties = "--property=LoadState,ActiveState,Result,ControlGroup";
        let shown = self.run(systemctl, user(&["show", unit, properties])).await;
        let shown = shown.filter(|shown| shown.code == 0)?;
        let values = parse_key_values(&shown.stdout);
        let value = |key: &str| values.get(key).copied().unwrap_or_default();
        let control_group = value("ControlGroup");
        let memory_events = self.read_cgroup_file(control_group, "memory.events").await;
        let cgroup_events = self.read_cgroup_file(control_group, "cgroup.events").await;
        Some(ScopeState {
            load_state: value("LoadState").to_owned(),
            active_state: value("ActiveState").to_owned(),
            result: value("Result").to_owned(),
            oom_kills: parse_cgroup_counter(&memory_events, "oom_kill"),
            populated: parse_cgroup_counter(&cgroup_events, "populated").map(|it| it == 1),
        })
    }

    async fn clear_failed(&self, systemctl: &str, unit: &str) {
        for _ in 0..CLEAR_FAILED_ATTEMPTS {
            let Some(state) = self.read_scope(systemctl, unit).await else {
                return;
            };
            match &*state.active_state {
                "failed" => {
                    self.run(systemctl, user(&["reset-failed", unit])).await;
                    return;
                }
                "deactivating" => tokio::time::sleep(CLEAR_FAILED_INTERVAL).await,
                _ => return,
            }
        }
    }

    fn forget(self: &Arc<Self>, systemd: &Systemd, unit: String) {
        let (scopes, systemctl) = (Arc::clone(self), systemd.systemctl.clone());
        tokio::spawn(async move { scopes.clear_failed(&systemctl, &unit).await });
    }

    async fn evict_oldest(self: &Arc<Self>, systemd: &Systemd) {
        let Some(unit) = self.tracked().front().map(|oldest| oldest.unit.clone()) else {
            return;
        };
        let state = self.read_scope(&systemd.systemctl, &unit).await;
        let status = state.map_or(ScopeStatus::Running, |state| classify_scope(&state));
        {
            let mut tracked = self.tracked();
            let Some(at) = tracked.iter().position(|it| it.unit == unit) else {
                return;
            };
            let oldest = tracked.remove(at);
            if matches!(status, ScopeStatus::Running | ScopeStatus::Stopping) {
                tracked.extend(oldest);
                return;
            }
        }
        self.forget(systemd, unit);
    }

    /// Replaces the thread's scope by `scope`: its unit, and whether it is shared.
    async fn track(
        self: &Arc<Self>,
        systemd: &Systemd,
        thread_id: &str,
        scope: Option<(String, bool)>,
    ) {
        let (previous, full) = {
            let mut tracked = self.tracked();
            let at = tracked.iter().position(|it| it.thread_id == thread_id);
            let previous = at.and_then(|at| tracked.remove(at));
            tracked.extend(scope.map(|(unit, shared)| Tracked {
                thread_id: thread_id.to_owned(),
                unit,
                oom_killed: false,
                shared,
            }));
            (previous, tracked.len() > MAX_TRACKED_THREADS)
        };
        if let Some(previous) = previous {
            self.forget(systemd, previous.unit);
        }
        if full {
            self.evict_oldest(systemd).await;
        }
    }

    /// The thread's unit, whether it is shared and whether it was found killed for memory.
    fn scope_of(&self, thread_id: &str) -> Option<(String, bool, bool)> {
        let tracked = self.tracked();
        let found = tracked.iter().find(|it| it.thread_id == thread_id)?;
        Some((found.unit.clone(), found.shared, found.oom_killed))
    }

    async fn oom_killed(self: Arc<Self>, thread_id: String) -> bool {
        let Some((unit, _, known)) = self.scope_of(&thread_id) else {
            return false;
        };
        if known {
            return true;
        }
        let Some(systemd) = self.systemd().await else {
            return false;
        };
        for _ in 0..STOPPING_POLL_ATTEMPTS {
            let Some(state) = self.read_scope(&systemd.systemctl, &unit).await else {
                return false;
            };
            match classify_scope(&state) {
                ScopeStatus::Running => return false,
                ScopeStatus::Stopping => tokio::time::sleep(STOPPING_POLL_INTERVAL).await,
                ScopeStatus::Gone => {
                    self.forget(systemd, unit);
                    return false;
                }
                ScopeStatus::OomKilled => {
                    self.forget(systemd, unit.clone());
                    tracing::warn!(thread_id, unit, "Agent scope was killed: out of memory");
                    let mut tracked = self.tracked();
                    if let Some(found) = tracked.iter_mut().find(|it| it.unit == unit) {
                        found.oom_killed = true;
                    }
                    return true;
                }
            }
        }
        false
    }

    async fn stop(self: Arc<Self>, unit: String) {
        if !unit.starts_with("t3code-") || !unit.ends_with(".scope") {
            return;
        }
        let Some(systemd) = self.systemd().await else {
            return;
        };
        let Some(state) = self.read_scope(&systemd.systemctl, &unit).await else {
            return;
        };
        if state.load_state != "loaded"
            || state.active_state != "active"
            || state.result == "oom-kill"
            || state.populated == Some(false)
        {
            return;
        }
        // The kernel counts OOM kills before it signals the victim. Let OOMPolicy record the
        // result before a stop can overwrite it; an unreadable counter cannot rule out that race.
        // Older managers need us to stop it.
        if systemd.supports_oom_policy && state.oom_kills != Some(0) {
            return;
        }
        let args = user(&["stop", "--no-block", &unit]);
        let stopped = self.run(&systemd.systemctl, args).await;
        let exit_code = stopped.map(|stopped| stopped.code);
        if exit_code != Some(0) {
            tracing::warn!(unit, ?exit_code, "Could not stop an exited agent's scope");
        }
    }

    async fn kill(self: Arc<Self>, thread_id: String) -> bool {
        let Some((unit, false, _)) = self.scope_of(&thread_id) else {
            return false;
        };
        let Some(systemd) = self.systemd().await else {
            return false;
        };
        let args = user(&["show", &unit, "--property=ActiveState,ControlGroup"]);
        let shown = self.run(&systemd.systemctl, args).await;
        let Some(shown) = shown.filter(|shown| shown.code == 0) else {
            return false;
        };
        let values = parse_key_values(&shown.stdout);
        if values.get("ActiveState") != Some(&"active") {
            return false;
        }
        // cgroup.kill (Linux 5.14+) kills the whole tree at once; systemd's kill is the fallback.
        if let Some(group) = values.get("ControlGroup").filter(|it| !it.is_empty()) {
            let file = self.cgroup_file(group, "cgroup.kill");
            if tokio::fs::write(file, "1").await.is_ok() {
                return true;
            }
        }
        let args = user(&["kill", "--signal=SIGKILL", &unit]);
        let killed = self.run(&systemd.systemctl, args).await;
        killed.is_some_and(|killed| killed.code == 0)
    }

    async fn clear(self: Arc<Self>, thread_id: String) {
        if self.scope_of(&thread_id).is_none() {
            return;
        }
        if let Some(systemd) = self.systemd().await {
            self.track(systemd, &thread_id, None).await;
        }
    }

    async fn wrap(self: Arc<Self>, launch: Launch) -> AgentScopeCommand {
        let environment = launch.env.as_ref().unwrap_or(&self.host.environment);
        let Some(resolved) = resolve_command_path_on("linux", &launch.command, environment) else {
            return AgentScopeCommand {
                command: launch.command,
                args: launch.args,
                unit: None,
            };
        };
        let Some(systemd) = self.systemd().await else {
            return agent_scope_command(&resolved, &launch.args, None);
        };
        self.apply_memory_limits(systemd).await;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let unit = format!("t3code-{}-{}.scope", launch.name, &id[..8]);
        // A continuing shared scope cannot attribute a tool's OOM to one thread. Clear the launch
        // thread's previous scope instead.
        let continuing = launch.shared && systemd.supports_oom_policy;
        let owned = launch.thread_id.is_some() && !continuing;
        if let Some(thread_id) = &launch.thread_id {
            let scope = owned.then(|| (unit.clone(), launch.shared));
            self.track(systemd, thread_id, scope).await;
        }
        let mut options = SCOPE_OPTIONS.map(str::to_owned).to_vec();
        if systemd.supports_oom_policy {
            let policy = if continuing { "continue" } else { "stop" };
            options.push(format!("--property=OOMPolicy={policy}"));
        }
        // Without an owning thread nothing reads the result, so let systemd unload the unit even
        // when it fails.
        if !owned {
            options.push("--collect".to_owned());
        }
        let scope = AgentSystemdScope {
            systemd_run: systemd.systemd_run.clone(),
            runtime_dir: systemd.runtime_dir.clone(),
            slice: if launch.survives_restart {
                AGENT_SLICE.to_owned()
            } else {
                self.owned_slice.clone()
            },
            unit: unit.clone(),
            options,
        };
        // systemd-run does not search the caller's cwd, so anchor a relative path to it. Keep ".."
        // as spelled: collapsing it would skip a symlinked parent directory.
        let executable = match std::env::current_dir() {
            Ok(cwd) if !resolved.starts_with('/') => format!("{}/{resolved}", cwd.display()),
            _ => resolved,
        };
        AgentScopeCommand {
            unit: Some(unit),
            ..agent_scope_command(&executable, &launch.args, Some(&scope))
        }
    }
}

struct Launch {
    command: String,
    args: Vec<String>,
    name: String,
    thread_id: Option<String>,
    env: Option<HashMap<String, String>>,
    survives_restart: bool,
    shared: bool,
}

type Answer<T> = Pin<Box<dyn Future<Output = T> + Send>>;

struct AgentScopes(Arc<Scopes>);

impl AgentScopeShape for AgentScopes {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        name: String,
        thread_id: Option<String>,
        env: Option<HashMap<String, String>>,
        survives_restart: Option<bool>,
        shared: Option<bool>,
    ) -> Answer<AgentScopeCommand> {
        Arc::clone(&self.0)
            .wrap(Launch {
                command,
                args,
                name,
                thread_id,
                env,
                survives_restart: survives_restart == Some(true),
                shared: shared == Some(true),
            })
            .boxed()
    }

    fn oom_killed(&self, thread_id: String) -> Answer<bool> {
        Arc::clone(&self.0).oom_killed(thread_id).boxed()
    }

    fn stop(&self, unit: String) -> Answer<()> {
        Arc::clone(&self.0).stop(unit).boxed()
    }

    fn kill(&self, thread_id: String) -> Answer<bool> {
        Arc::clone(&self.0).kill(thread_id).boxed()
    }

    fn clear(&self, thread_id: String) -> Answer<()> {
        Arc::clone(&self.0).clear(thread_id).boxed()
    }
}

/// The scopes of the server whose state is in `state_dir`. Off Linux there are none.
pub fn layer(state_dir: &str) -> Arc<dyn AgentScopeShape> {
    if host_process::platform() != "linux" {
        return Arc::new(AgentScope);
    }
    let environment = host_process::environment().into_iter();
    let os = node_os();
    let host = Host {
        run: run_command(),
        environment: environment
            .filter_map(|(name, value)| Some((name, value?)))
            .collect(),
        cgroup_root: PathBuf::from("/sys/fs/cgroup"),
        meminfo: PathBuf::from("/proc/meminfo"),
        total_memory: Arc::new(move || os.totalmem()),
    };
    Arc::new(AgentScopes(Arc::new(Scopes::new(host, state_dir))))
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "agent_scope_tests.rs"]
mod tests;

#![allow(clippy::result_large_err)]

//! `spawnAcpConnection` of `packages/provider-acp/src/server/AcpSessionRuntime.ts`, up to the
//! pipes: the agent process, what contains it, its stderr and how it is stopped.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{Mutex, OnceCell, watch};
use tokio::task::JoinHandle;

use crate::acp_stderr::{append_acp_stderr_tail, sanitize_acp_stderr_excerpt};
use crate::node_child_process::{
    ChildCommand, ChildScope, SpawnedChild, spawn_child_in_group, spawn_error_message,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeOptions, AcpStderrFn,
};
use crate::server_acp_session_router::AcpError;
use crate::server_acp_session_runtime::linux_cgroup::{
    AcpLinuxCgroupController, AcpLinuxCgroupLease, resolve_linux_cgroup_target_command,
    terminate_linux_cgroup_lease, wrap_command_for_linux_cgroup,
};
use crate::server_acp_session_runtime::options::MAX_STDERR_CHUNK_LENGTH;
use crate::server_acp_session_runtime::process_tree::{
    AcpPosixOwnershipState, AcpPosixProcessTreeController, make_posix_process_tree_controller,
    observe_posix_ownership_ledger, observe_posix_ownership_ledger_continuously,
};
use crate::server_acp_session_runtime::terminate::{
    AcpOwnedProcess, AcpProcessGroupStop, AcpProcessTreeTerminatorFn, acp_process_group_signaler,
    acp_taskkill_terminator,
};
use crate::server_harness_memory_limit::{
    harness_memory_limit_bytes, wrap_command_for_harness_memory_limit,
};

/// How long an exit waits for the rest of stderr before it is reported.
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const CHILD_FORCE_KILL_AFTER: Duration = Duration::from_secs(1);

/// What starts a command as the leader of a new session: `ortresd __new-session`. The command
/// and its arguments follow `args`.
#[derive(Debug, Clone)]
pub struct AcpNewSessionLauncher {
    pub program: String,
    pub args: Vec<String>,
}

/// The services `spawnAcpConnection` reads.
#[derive(Clone)]
pub struct AcpProcessHost {
    /// Told of each agent's pid. What it returns is dropped when that agent has ended.
    pub process_watch: Option<AcpProcessWatch>,
    /// `HostProcess.Platform`, as Node names platforms.
    pub platform: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// `HostProcess.Environment`.
    pub environment: HashMap<String, String>,
    pub new_session: AcpNewSessionLauncher,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    /// `linuxCgroupController`; `None` contains nothing in a cgroup.
    pub linux_cgroup_controller: Option<Arc<dyn AcpLinuxCgroupController + Send + Sync>>,
    /// `posixProcessTreeController`; the platform's own when absent.
    pub posix_process_tree_controller: Option<Arc<dyn AcpPosixProcessTreeController>>,
    /// `windowsProcessTreeTerminator`; taskkill when absent.
    pub windows_process_tree_terminator: Option<AcpProcessTreeTerminatorFn>,
}

/// `hooks.onStderrFailure`.
pub type AcpProcessWatch = Arc<dyn Fn(u32) -> Box<dyn Send + Sync> + Send + Sync>;
pub type AcpStderrFailureFn = Arc<dyn Fn(AcpError) -> BoxFuture<'static, ()> + Send + Sync>;

struct ProcessParts {
    scope: ChildScope,
    lease: Option<Arc<dyn AcpLinuxCgroupLease>>,
    scope_stop: Option<ScopeStop>,
    stop: AcpProcessGroupStop,
    observer: Option<JoinHandle<()>>,
    stderr_reader: JoinHandle<()>,
}

/// The process's stderr as far as it has been read.
#[derive(Clone)]
struct Stderr {
    tail: Arc<StdMutex<String>>,
    drained: watch::Receiver<bool>,
}

/// `Effect.cached(agentScope.stop(unit))`.
#[derive(Clone)]
struct ScopeStop {
    unit: String,
    agent_scope: Arc<dyn AgentScopeShape>,
    stopped: Arc<OnceCell<()>>,
}

impl ScopeStop {
    async fn run(&self) {
        self.stopped
            .get_or_init(|| self.agent_scope.stop(self.unit.clone()))
            .await;
    }
}

impl ProcessParts {
    /// The finalizers of the runtime scope, last added first.
    async fn close(self: Arc<Self>) {
        self.stderr_reader.abort();
        self.stop.close().await;
        if let Some(observer) = &self.observer {
            observer.abort();
        }
        self.scope.close().await;
        if let Some(scope_stop) = &self.scope_stop {
            scope_stop.run().await;
        }
        if let Some(lease) = &self.lease {
            release_lease(lease.as_ref()).await;
        }
    }
}

async fn release_lease(lease: &dyn AcpLinuxCgroupLease) {
    if let Err(error) = terminate_linux_cgroup_lease(lease).await {
        let cause = error.cause.as_deref().unwrap_or_default();
        eprintln!("{error} cause={cause}");
    }
}

/// The spawned agent. [`Self::close`], or dropping it, stops it.
pub struct AcpSpawnedProcess {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pid: u32,
    home_directory: String,
    environment: HashMap<String, String>,
    stderr: Stderr,
    parts: Arc<ProcessParts>,
    closed: StdMutex<Option<Shared<BoxFuture<'static, ()>>>>,
}

impl AcpSpawnedProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Resolves when the process has ended, with the error that reports it.
    pub fn termination_error(&self) -> impl Future<Output = AcpError> + Send + 'static {
        let exit = self.parts.scope.exit_code();
        let pid = i64::from(self.pid);
        async move {
            let cause = match exit.await {
                Ok(code) => {
                    return AcpError::process_exited(Some(code.into()), None, Some(pid), None);
                }
                Err(cause) => cause,
            };
            match exit_signal(&cause).map(str::to_owned) {
                Some(signal) => AcpError {
                    cause: Some(cause),
                    ..AcpError::process_exited(None, Some(signal), Some(pid), None)
                },
                None => AcpError::transport_operation(
                    Some("read-process-exit-status"),
                    None,
                    None,
                    Some(pid),
                    cause,
                ),
            }
        }
    }

    /// Adds the sanitized end of stderr to an exit error that has none.
    pub async fn enrich_exit_error(&self, error: AcpError) -> AcpError {
        let has_stderr = error
            .details
            .stderr
            .as_deref()
            .is_some_and(|stderr| !js_trim(stderr).is_empty());
        if error.tag() != "AcpProcessExitedError" || has_stderr {
            return error;
        }
        let mut drained = self.stderr.drained.clone();
        let _ = tokio::time::timeout(STDERR_DRAIN_TIMEOUT, drained.wait_for(|done| *done)).await;
        let tail = self
            .stderr
            .tail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let excerpt = sanitize_acp_stderr_excerpt(
            &tail,
            &self.home_directory,
            self.environment.get("HOME").map(String::as_str),
            self.environment.get("USERPROFILE").map(String::as_str),
        );
        if excerpt.is_empty() {
            return error;
        }
        let details = &error.details;
        let reported = AcpError::process_exited(
            details.exit_code,
            details.signal.clone(),
            details.pid,
            Some(excerpt),
        );
        AcpError {
            cause: error.cause,
            ..reported
        }
    }

    /// `connection.kill`: SIGTERM to the agent, SIGKILL after 1 s. Harmless once it has ended.
    pub async fn kill(&self) {
        self.parts.scope.kill(Some(CHILD_FORCE_KILL_AFTER)).await;
    }

    /// `terminateProcessGroup`: the one stop of an owned tree, with its grace time.
    pub async fn terminate_process_group(
        &self,
    ) -> Result<(), crate::server_acp_session_runtime::AcpProcessGroupTerminationError> {
        self.parts.stop.terminate().await
    }

    fn closing(&self) -> Shared<BoxFuture<'static, ()>> {
        self.closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| {
                let task = tokio::spawn(Arc::clone(&self.parts).close());
                async move {
                    if let Err(error) = task.await {
                        eprintln!("ACP process cleanup did not finish: {error}");
                    }
                }
                .boxed()
                .shared()
            })
            .clone()
    }

    /// Stops what is left of the process, without any grace for an owned tree.
    pub async fn close(&self) {
        self.closing().await;
    }
}

impl Drop for AcpSpawnedProcess {
    fn drop(&mut self) {
        // Without a runtime the child's supervisor is gone and `kill_on_drop` has ended it.
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(self.closing());
        }
    }
}

/// The signal in the spawner's message for a process that a signal ended.
fn exit_signal(cause: &str) -> Option<&str> {
    cause
        .strip_prefix("Process interrupted due to receipt of signal: '")?
        .strip_suffix('\'')
        .filter(|signal| signal.starts_with("SIG"))
}

/// The last `limit` UTF-16 units, as `text.slice(-limit)` keeps them.
fn utf16_suffix(text: &str, limit: usize) -> String {
    let mut units = 0;
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > limit {
            let kept = &text[index + character.len_utf8()..];
            // The cut fell inside a surrogate pair.
            return if units - character.len_utf16() < limit {
                format!("\u{fffd}{kept}")
            } else {
                kept.to_owned()
            };
        }
    }
    text.to_owned()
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

async fn read_stderr<R>(
    mut reader: R,
    tail: Arc<StdMutex<String>>,
    drained: watch::Sender<bool>,
    on_stderr: Option<AcpStderrFn>,
    mut failed: impl FnMut(AcpError) -> BoxFuture<'static, ()> + Send,
) where
    R: AsyncRead + Unpin + Send,
{
    let mut buffer = vec![0; 64 * 1024];
    let mut pending = Vec::new();
    loop {
        let length = reader.read(&mut buffer).await.unwrap_or(0);
        let text = if length > 0 {
            decode_utf8(&mut pending, &buffer[..length])
        } else if pending.is_empty() {
            String::new()
        } else {
            "\u{fffd}".to_owned()
        };
        if !text.is_empty() {
            {
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                *tail = append_acp_stderr_tail(&tail, &text);
            }
            if let Some(on_stderr) = &on_stderr
                && let Err(error) = on_stderr(utf16_suffix(&text, MAX_STDERR_CHUNK_LENGTH)).await
            {
                failed(error).await;
            }
        }
        if length == 0 {
            drained.send_replace(true);
            return;
        }
    }
}

fn environment_pairs(environment: &HashMap<String, String>) -> Vec<(String, String)> {
    environment
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Spawns the agent `options.spawn` describes, contained as the options ask.
pub async fn spawn_acp_process(
    options: &AcpSessionRuntimeOptions,
    host: &AcpProcessHost,
    on_stderr_failure: AcpStderrFailureFn,
) -> Result<AcpSpawnedProcess, AcpError> {
    let spawn = &options.spawn;
    let extends_env = spawn.extends_env();
    let spawn_command = if spawn.shell == Some(false) {
        ResolvedSpawnCommand {
            command: spawn.command.clone(),
            args: spawn.args.clone(),
            shell: false,
        }
    } else {
        resolve_spawn_command(
            &spawn.command,
            &spawn.args,
            &SpawnCommandOptions {
                env: spawn.env.clone(),
                extend_env: Some(extends_env),
                bypass_npm_shim: None,
            },
        )
    };
    let mut lookup_environment = if extends_env {
        host.environment.clone()
    } else {
        HashMap::new()
    };
    lookup_environment.extend(spawn.env.clone().unwrap_or_default());

    let lease: Option<Arc<dyn AcpLinuxCgroupLease>> = host
        .linux_cgroup_controller
        .as_ref()
        .filter(|_| {
            options.own_descendant_process_groups == Some(true)
                && options.process_group_platform.as_deref() == Some("linux")
        })
        .and_then(|controller| controller.create())
        .map(Arc::from);

    let started = start(options, host, spawn_command, &lookup_environment, &lease).await;
    let (child, scope_stop) = match started {
        Ok(started) => started,
        Err(error) => {
            if let Some(lease) = &lease {
                release_lease(lease.as_ref()).await;
            }
            return Err(error);
        }
    };
    let SpawnedChild {
        stdout,
        stderr,
        scope,
    } = child;
    // Closes the child and its contained processes if anything below fails.
    let abandon = async |scope: &ChildScope| {
        scope.force_kill().await;
        if let Some(scope_stop) = &scope_stop {
            scope_stop.run().await;
        }
        if let Some(lease) = &lease {
            release_lease(lease.as_ref()).await;
        }
    };
    let Some(pid) = scope.pid() else {
        abandon(&scope).await;
        return Err(AcpError::spawn(
            Some(&spawn.command),
            "the process has no id",
        ));
    };

    if let Some(watch) = &host.process_watch {
        let watched = watch(pid);
        let exit = scope.exit_code();
        tokio::spawn(async move {
            let _ = exit.await;
            drop(watched);
        });
    }

    // Detached children can keep stdout open, delaying protocol termination.
    if let Some(scope_stop) = scope_stop.clone() {
        let exit = scope.exit_code();
        tokio::spawn(async move {
            let _ = exit.await;
            scope_stop.run().await;
        });
    }

    let ownership = Arc::new(Mutex::new(AcpPosixOwnershipState::default()));
    let mut controller = None;
    let mut observer = None;
    if options.own_descendant_process_groups == Some(true) {
        let owned = descendant_controller(options, host);
        let owned = match owned {
            Ok(owned) => {
                let observed = observe_posix_ownership_ledger(
                    &mut *ownership.lock().await,
                    owned.as_ref(),
                    i64::from(pid),
                    None,
                );
                observed.map(|()| owned)
            }
            Err(error) => Err(error),
        };
        let owned = match owned {
            Ok(owned) => owned,
            Err(error) => {
                abandon(&scope).await;
                return Err(AcpError::spawn(Some(&spawn.command), error.detail));
            }
        };
        // Cgroup teardown needs only the root identity captured above.
        if lease.is_none() {
            let state = Arc::clone(&ownership);
            let owned = Arc::clone(&owned);
            observer = Some(tokio::spawn(async move {
                observe_posix_ownership_ledger_continuously(state, owned, i64::from(pid)).await;
            }));
        }
        controller = Some(owned);
    }

    let stop = AcpProcessGroupStop::new(AcpOwnedProcess {
        pid: i64::from(pid),
        own_detached_process_group: options.own_detached_process_group == Some(true),
        own_descendant_process_groups: options.own_descendant_process_groups == Some(true),
        process_group_platform: options.process_group_platform.clone(),
        process_group_termination_grace: options.process_group_termination_grace,
        host_platform: host.platform.clone(),
        linux_cgroup_lease: lease.clone(),
        posix_controller: controller,
        posix_ownership: ownership,
        windows_process_tree_terminator: host.windows_process_tree_terminator.clone(),
        taskkill: acp_taskkill_terminator(),
        signal_group: acp_process_group_signaler(),
    });

    let tail = Arc::new(StdMutex::new(String::new()));
    let (drained_sender, drained) = watch::channel(stderr.is_none());
    let stdin = scope.take_stdin();
    // The reader stops the child when the handler refuses what it wrote.
    let (kill_requests, mut kill_requested) = watch::channel(false);
    let stderr_reader = {
        let tail = Arc::clone(&tail);
        let on_stderr = options.on_stderr.clone();
        tokio::spawn(async move {
            let Some(stderr) = stderr else { return };
            let mut reported = false;
            read_stderr(stderr, tail, drained_sender, on_stderr, move |error| {
                if reported {
                    return Box::pin(async {});
                }
                reported = true;
                let hook = on_stderr_failure(error);
                let kill_requests = kill_requests.clone();
                Box::pin(async move {
                    hook.await;
                    kill_requests.send_replace(true);
                })
            })
            .await;
        })
    };

    let parts = Arc::new(ProcessParts {
        scope,
        lease,
        scope_stop,
        stop,
        observer,
        stderr_reader,
    });
    {
        let parts = Arc::downgrade(&parts);
        // Beside the reader, so that stderr keeps draining while the child ends.
        tokio::spawn(async move {
            if kill_requested.wait_for(|kill| *kill).await.is_ok()
                && let Some(parts) = parts.upgrade()
            {
                parts.scope.kill(Some(CHILD_FORCE_KILL_AFTER)).await;
            }
        });
    }
    Ok(AcpSpawnedProcess {
        stdin,
        stdout,
        pid,
        home_directory: host.home_directory.clone(),
        environment: host.environment.clone(),
        stderr: Stderr { tail, drained },
        parts,
        closed: StdMutex::new(None),
    })
}

fn descendant_controller(
    options: &AcpSessionRuntimeOptions,
    host: &AcpProcessHost,
) -> Result<
    Arc<dyn AcpPosixProcessTreeController>,
    crate::server_acp_session_runtime::AcpProcessGroupTerminationError,
> {
    if let Some(controller) = &host.posix_process_tree_controller {
        return Ok(Arc::clone(controller));
    }
    let Some(platform) = options.process_group_platform.as_deref() else {
        return Err(
            crate::server_acp_session_runtime::AcpProcessGroupTerminationError::new(
                "POSIX ACP descendant ownership requires a supported host platform",
            ),
        );
    };
    make_posix_process_tree_controller(platform).map(Arc::from)
}

/// Wraps the command in what contains it and starts it.
async fn start(
    options: &AcpSessionRuntimeOptions,
    host: &AcpProcessHost,
    spawn_command: ResolvedSpawnCommand,
    lookup_environment: &HashMap<String, String>,
    lease: &Option<Arc<dyn AcpLinuxCgroupLease>>,
) -> Result<(SpawnedChild, Option<ScopeStop>), AcpError> {
    let spawn = &options.spawn;
    let cwd = (!spawn.cwd.is_empty()).then(|| spawn.cwd.clone());
    let contained_target = match lease {
        Some(_) if !Path::new(&spawn_command.command).is_absolute() => {
            resolve_linux_cgroup_target_command(
                &spawn_command.command,
                cwd.as_deref().unwrap_or(&options.cwd),
                lookup_environment,
            )
            .ok_or_else(|| {
                AcpError::spawn(
                    Some(&spawn.command),
                    "Contained ACP command was not found on PATH",
                )
            })?
        }
        _ => spawn_command.command.clone(),
    };
    let scoped = if lease.is_some() || spawn_command.shell {
        None
    } else {
        Some(
            host.agent_scope
                .wrap(
                    spawn_command.command.clone(),
                    spawn_command.args.clone(),
                    "acp".to_owned(),
                    options.agent_scope_thread_id.clone(),
                    Some(lookup_environment.clone()),
                    None,
                    None,
                )
                .await,
        )
    };
    let scope_stop = scoped
        .as_ref()
        .and_then(|launch| launch.unit.clone())
        .map(|unit| ScopeStop {
            unit,
            agent_scope: Arc::clone(&host.agent_scope),
            stopped: Arc::new(OnceCell::new()),
        });
    let contained = if let Some(lease) = lease {
        let wrapped =
            wrap_command_for_linux_cgroup(lease.as_ref(), &contained_target, &spawn_command.args);
        ResolvedSpawnCommand {
            command: wrapped.command,
            args: wrapped.args,
            shell: false,
        }
    } else if let Some(launch) = scoped {
        ResolvedSpawnCommand {
            command: launch.command,
            args: launch.args,
            shell: false,
        }
    } else {
        spawn_command
    };
    // The supervisor keeps the harness and every tool it starts under one hard memory cap.
    let limited = if contained.shell {
        None
    } else {
        wrap_command_for_harness_memory_limit(
            host.environment
                .get("T3_RESOURCE_MONITOR_PATH")
                .map(String::as_str),
            harness_memory_limit_bytes(&host.environment),
            i64::from(std::process::id()),
            &contained.command,
            &contained.args,
        )
    };
    let (mut command, mut args, mut shell) = match limited {
        Some(limited) => (limited.command, limited.args, false),
        None => (contained.command, contained.args, contained.shell),
    };
    let mut environment = spawn.env.clone();
    if lease.is_some() {
        let environment = environment.get_or_insert_default();
        environment.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
        environment.insert("T3_ACP_CGROUP_WRAPPER".to_owned(), "1".to_owned());
    }
    // Node's `detached` defaults to true outside Windows, so only `false` stays in our group.
    let mut leads_group = options.own_detached_process_group.is_none();
    if options.own_detached_process_group == Some(true) && host.platform != "win32" {
        leads_group = false;
        if shell {
            let line = std::iter::once(command)
                .chain(args)
                .collect::<Vec<_>>()
                .join(" ");
            command = "/bin/sh".to_owned();
            args = vec!["-c".to_owned(), line];
            shell = false;
        }
        // The launcher starts whatever it is given, so a missing command would look like an
        // exit of the agent instead of a failed start.
        let mut child_environment = if spawn.extends_env() {
            host.environment.clone()
        } else {
            HashMap::new()
        };
        child_environment.extend(environment.clone().unwrap_or_default());
        if resolve_linux_cgroup_target_command(
            &command,
            cwd.as_deref().unwrap_or(&options.cwd),
            &child_environment,
        )
        .is_none()
        {
            return Err(AcpError::spawn(
                Some(&spawn.command),
                format!("spawn {command} ENOENT"),
            ));
        }
        let launcher_args = host
            .new_session
            .args
            .iter()
            .cloned()
            .chain([command])
            .chain(args)
            .collect();
        command = host.new_session.program.clone();
        args = launcher_args;
    }
    let child = spawn_child_in_group(
        &ChildCommand {
            command,
            args,
            shell,
            cwd,
            env: environment.as_ref().map(environment_pairs),
            extend_env: spawn.extends_env(),
            force_kill_after: None,
        },
        leads_group,
    );
    match child {
        Ok(child) => Ok((child, scope_stop)),
        Err(error) => {
            if let Some(scope_stop) = &scope_stop {
                scope_stop.run().await;
            }
            Err(AcpError::spawn(
                Some(&spawn.command),
                spawn_error_message(&spawn.command, &error),
            ))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::AsyncWriteExt as _;
    #[cfg(any(windows, target_os = "linux"))]
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    use tokio::sync::mpsc;

    use super::*;
    use crate::provider_acp::server_adapter::AcpClientInfo;
    use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
    use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand};

    fn host() -> AcpProcessHost {
        AcpProcessHost {
            process_watch: None,
            platform: ortres_shared::host_process::platform().to_owned(),
            home_directory: "/home/agent-owner".to_owned(),
            // The supervisor that may run this test must not wrap the test's children.
            environment: std::env::vars()
                .filter(|(name, _)| name != "T3_RESOURCE_MONITOR_PATH")
                .collect(),
            // util-linux `setsid` does what `ortresd __new-session` does.
            new_session: AcpNewSessionLauncher {
                program: "setsid".to_owned(),
                args: Vec::new(),
            },
            agent_scope: Arc::new(AgentScope),
            linux_cgroup_controller: None,
            posix_process_tree_controller: None,
            windows_process_tree_terminator: None,
        }
    }

    /// A one-line agent: Node running `node` on Windows, `sh` running `sh` elsewhere.
    fn options(node: &str, sh: &str) -> AcpSessionRuntimeOptions {
        let (command, flag, script) = if cfg!(windows) {
            ("node", "-e", node)
        } else {
            ("sh", "-c", sh)
        };
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        AcpSessionRuntimeOptions::new(
            AcpSpawnInput {
                command: command.to_owned(),
                args: vec![flag.to_owned(), script.to_owned()],
                cwd,
                env: None,
                extend_env: None,
                shell: Some(false),
            },
            AcpClientInfo {
                name: "t3-test".to_owned(),
                title: None,
                version: "0.0.0".to_owned(),
            },
        )
    }

    fn ignore_failure() -> AcpStderrFailureFn {
        Arc::new(|_| Box::pin(async {}))
    }

    async fn stdout_of(process: &mut AcpSpawnedProcess) -> String {
        let mut output = String::new();
        process
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .await
            .unwrap();
        output
    }

    #[test]
    fn keeps_the_end_of_a_chunk_and_joins_split_characters() {
        assert_eq!(utf16_suffix("abcdef", 4), "cdef");
        assert_eq!(utf16_suffix("ab", 4), "ab");
        assert_eq!(utf16_suffix("a\u{1f600}bc", 3), "\u{fffd}bc");
        assert_eq!(utf16_suffix("a\u{1f600}bc", 4), "\u{1f600}bc");
        let bytes = "é!".as_bytes();
        let mut pending = Vec::new();
        assert_eq!(decode_utf8(&mut pending, &bytes[..1]), "");
        assert_eq!(decode_utf8(&mut pending, &bytes[1..]), "é!");
        assert_eq!(decode_utf8(&mut pending, b"\xffz"), "\u{fffd}z");
    }

    // AcpJsonRpcConnection.test.ts:440
    #[tokio::test]
    async fn stops_the_child_when_the_stderr_handler_refuses_what_it_wrote() {
        let (sent, mut failures) = mpsc::unbounded_channel();
        let failure = AcpError::transport("Sign in before continuing.", "");
        let refused = failure.clone();
        let mut options = options(
            "process.stderr.write('login'); setInterval(() => {}, 1000)",
            "printf login >&2; exec sleep 600",
        );
        options.on_stderr = Some(Arc::new(move |_| {
            let refused = refused.clone();
            Box::pin(async move { Err(refused) })
        }));
        let process = spawn_acp_process(
            &options,
            &host(),
            Arc::new(move |error| {
                let _ = sent.send(error);
                Box::pin(async {})
            }),
        )
        .await
        .unwrap();
        // The script never ends by itself.
        let _ = process.termination_error().await;
        assert_eq!(failures.recv().await, Some(failure));
    }

    /// Writes a config error and a secret to stderr, then ends as `node` or `sh` says.
    fn failing_agent(node: &str, sh: &str) -> AcpSessionRuntimeOptions {
        options(
            &format!(
                "process.stderr.write('Invalid project config: Unrecognized key in cli.json\\nAuthorization: Bearer secret-token-value\\n', () => {{ {node}; }});"
            ),
            &format!(
                "printf 'Invalid project config: Unrecognized key in cli.json\\nAuthorization: Bearer secret-token-value\\n' >&2; {sh}"
            ),
        )
    }

    const CLEANED: &str =
        "Invalid project config: Unrecognized key in cli.json\nAuthorization: Bearer [redacted]";

    // AcpJsonRpcConnection.test.ts:463 "exit code"
    #[tokio::test]
    async fn reports_the_exit_code_with_sanitized_stderr() {
        let process = spawn_acp_process(
            &failing_agent("process.exit(1)", "exit 1"),
            &host(),
            ignore_failure(),
        )
        .await
        .unwrap();
        let error = process.termination_error().await;
        let error = process.enrich_exit_error(error).await;
        assert_eq!(error.tag(), "AcpProcessExitedError");
        assert_eq!(
            error.to_string(),
            format!("ACP process exited with code 1\n{CLEANED}")
        );
    }

    // AcpJsonRpcConnection.test.ts:463 "signal"
    #[cfg(unix)]
    #[tokio::test]
    async fn reports_the_signal_with_sanitized_stderr() {
        let process = spawn_acp_process(
            &failing_agent("process.kill(process.pid, 'SIGTERM')", "kill -TERM $$"),
            &host(),
            ignore_failure(),
        )
        .await
        .unwrap();
        let error = process.termination_error().await;
        let error = process.enrich_exit_error(error).await;
        assert_eq!(
            error.to_string(),
            format!("ACP process exited after signal SIGTERM\n{CLEANED}")
        );
    }

    // AcpJsonRpcConnection.test.ts:510
    #[tokio::test]
    async fn drains_large_stderr_output_and_keeps_auth_sized_logging_chunks() {
        let lengths = Arc::new(StdMutex::new(Vec::new()));
        for log_stderr in [false, true] {
            let mut options = options(
                "process.stderr.write('x'.repeat(1 << 20), () => console.log('done'))",
                "head -c 1048576 /dev/zero | tr '\\0' x >&2; echo done",
            );
            if log_stderr {
                let lengths = Arc::clone(&lengths);
                options.on_stderr = Some(Arc::new(move |text: String| {
                    lengths.lock().unwrap().push(text.encode_utf16().count());
                    Box::pin(async { Ok(()) })
                }));
            }
            let mut process = spawn_acp_process(&options, &host(), ignore_failure())
                .await
                .unwrap();
            assert_eq!(stdout_of(&mut process).await.trim(), "done");
            // Waits for the reader to finish with what the child wrote.
            let mut drained = process.stderr.drained.clone();
            drained.wait_for(|done| *done).await.unwrap();
        }
        let lengths = lengths.lock().unwrap();
        assert!(!lengths.is_empty());
        assert!(lengths.iter().all(|length| *length <= 32_768));
        assert!(
            lengths.iter().any(|length| *length >= 16_384),
            "{lengths:?}"
        );
    }

    // AcpJsonRpcConnection.test.ts:569
    #[tokio::test]
    async fn does_not_restore_ambient_variables_to_a_sanitized_child_environment() {
        // Cargo sets this for the test process, so it stands for an ambient variable.
        const SCRIPT: &str = "console.log(JSON.stringify({ inherited: 'CARGO_MANIFEST_DIR' in process.env, explicit: process.env.T3_ACP_RUNTIME_EXPLICIT === 'kept' }))";
        const SH: &str = "if [ -n \"${CARGO_MANIFEST_DIR+x}\" ]; then i=true; else i=false; fi; if [ \"$T3_ACP_RUNTIME_EXPLICIT\" = kept ]; then e=true; else e=false; fi; printf '{\"inherited\":%s,\"explicit\":%s}\\n' \"$i\" \"$e\"";
        for (extend_env, inherited) in [(Some(false), false), (None, false), (Some(true), true)] {
            let mut options = options(SCRIPT, SH);
            options.spawn.extend_env = extend_env;
            options.spawn.env = Some(HashMap::from([(
                "T3_ACP_RUNTIME_EXPLICIT".to_owned(),
                "kept".to_owned(),
            )]));
            options.spawn.shell = None;
            let mut process = spawn_acp_process(&options, &host(), ignore_failure())
                .await
                .unwrap();
            assert_eq!(
                stdout_of(&mut process).await.trim(),
                format!("{{\"inherited\":{inherited},\"explicit\":true}}")
            );
        }
    }

    #[tokio::test]
    async fn names_the_command_from_the_options_when_it_does_not_start() {
        let mut options = options("", "");
        options.spawn.command = "t3-no-such-agent".to_owned();
        let error = match spawn_acp_process(&options, &host(), ignore_failure()).await {
            Ok(_) => panic!("a missing command started"),
            Err(error) => error,
        };
        assert_eq!(error.tag(), "AcpSpawnError");
        assert_eq!(
            error.to_string(),
            "Failed to spawn ACP process for command: t3-no-such-agent"
        );
    }

    /// Wraps nothing and records which unit was stopped.
    struct RecordingScope(mpsc::UnboundedSender<String>);

    impl AgentScopeShape for RecordingScope {
        fn wrap(
            &self,
            command: String,
            args: Vec<String>,
            _name: String,
            _thread_id: Option<String>,
            _env: Option<HashMap<String, String>>,
            _survives_restart: Option<bool>,
            _shared: Option<bool>,
        ) -> std::pin::Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
            Box::pin(async move {
                AgentScopeCommand {
                    command,
                    args,
                    unit: Some("t3code-acp-test.scope".to_owned()),
                }
            })
        }
        fn oom_killed(
            &self,
            thread_id: String,
        ) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>> {
            AgentScope.oom_killed(thread_id)
        }
        fn stop(&self, unit: String) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            let _ = self.0.send(unit);
            Box::pin(async {})
        }
        fn kill(&self, thread_id: String) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>> {
            AgentScope.kill(thread_id)
        }
        fn clear(&self, thread_id: String) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            AgentScope.clear(thread_id)
        }
    }

    // AcpJsonRpcConnection.test.ts:342, the process half.
    #[tokio::test]
    async fn stops_the_scope_unit_once_when_the_child_ends() {
        let (sent, mut stopped) = mpsc::unbounded_channel();
        let host = AcpProcessHost {
            process_watch: None,
            agent_scope: Arc::new(RecordingScope(sent)),
            ..host()
        };
        let mut process = spawn_acp_process(
            &options(
                "process.stdin.once('data', () => process.exit(19))",
                "read line; exit 19",
            ),
            &host,
            ignore_failure(),
        )
        .await
        .unwrap();
        assert!(stopped.try_recv().is_err());
        process
            .stdin
            .take()
            .unwrap()
            .write_all(b"exit\n")
            .await
            .unwrap();
        assert_eq!(
            stopped.recv().await.as_deref(),
            Some("t3code-acp-test.scope")
        );
        assert_eq!(
            process.termination_error().await.to_string(),
            "ACP process exited with code 19"
        );
        process.close().await;
        assert!(stopped.try_recv().is_err());
    }

    #[tokio::test]
    async fn closing_stops_a_running_child() {
        let process = spawn_acp_process(
            &options("setInterval(() => {}, 1000)", "exec sleep 600"),
            &host(),
            ignore_failure(),
        )
        .await
        .unwrap();
        let ended = process.termination_error();
        process.close().await;
        assert_eq!(ended.await.tag(), "AcpProcessExitedError");
    }

    #[tokio::test]
    async fn killing_twice_or_after_the_exit_is_harmless() {
        let running = spawn_acp_process(
            &options("setInterval(() => {}, 1000)", "exec sleep 600"),
            &host(),
            ignore_failure(),
        )
        .await
        .unwrap();
        let ended = running.termination_error();
        running.kill().await;
        running.kill().await;
        assert_eq!(ended.await.tag(), "AcpProcessExitedError");
        running.close().await;
        running.kill().await;

        let exited = spawn_acp_process(&options("", "exit 0"), &host(), ignore_failure())
            .await
            .unwrap();
        assert_eq!(
            exited.termination_error().await.to_string(),
            "ACP process exited with code 0"
        );
        exited.kill().await;
    }

    /// An owned tree led by the agent, which `setsid` makes it on Linux.
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    async fn closing_stops_an_owned_tree_and_its_grandchild() {
        const SCRIPT: &str = "require('node:child_process').spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: ['ignore', 'inherit', 'ignore'] }); console.log('ready'); setInterval(() => {}, 1000)";
        let mut options = options(SCRIPT, "sleep 600 & echo ready; wait");
        options.own_detached_process_group = Some(true);
        options.process_group_platform = Some(ortres_shared::host_process::platform().to_owned());
        let mut process = spawn_acp_process(&options, &host(), ignore_failure())
            .await
            .unwrap();
        let mut output = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), "ready");
        process.close().await;
        // The pipe ends only once the grandchild that holds it is gone too.
        let mut rest = Vec::new();
        output.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }

    // AcpAdapterV2.test.ts:597 "detaches owned ACP processes on POSIX hosts but not on Windows"
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_owned_agent_leads_its_own_group_except_on_windows() {
        let tree = make_posix_process_tree_controller("linux").unwrap();
        for (platform, detached) in [("win32", false), ("linux", true)] {
            let mut options = options("", "echo ready; exec sleep 600");
            options.own_detached_process_group = Some(true);
            options.process_group_platform = Some(platform.to_owned());
            let host = AcpProcessHost {
                platform: platform.to_owned(),
                windows_process_tree_terminator: Some(Arc::new(|_| Box::pin(async { Ok(()) }))),
                ..host()
            };
            let mut process = spawn_acp_process(&options, &host, ignore_failure())
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(process.stdout.as_mut().unwrap())
                .read_line(&mut line)
                .await
                .unwrap();
            let pid = i64::from(process.pid());
            let agent = tree.identity(pid).unwrap();
            assert_eq!(agent.pgid == pid, detached, "{platform}");
            process.close().await;
        }
    }

    #[cfg(target_os = "linux")]
    mod cgroup_wrapper {
        use std::io;
        use std::process::Command;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        use pretty_assertions::assert_eq;

        use super::*;
        use crate::server_acp_session_runtime::linux_cgroup::{
            make_linux_cgroup_controller, parse_unified_cgroup_path,
        };
        use crate::server_acp_session_runtime::process_tree::{
            AcpPosixProcessIdentity, AcpPosixSignal, posix_process_is_zombie,
        };

        // AcpSessionRuntime.processTree.test.ts:137
        #[tokio::test]
        async fn preserves_exact_argv_and_strips_wrapper_only_environment_before_exec() {
            let Some(lease) = make_linux_cgroup_controller().create() else {
                return;
            };
            let folder = tempfile::tempdir().unwrap();
            let scratch = folder.path().to_str().unwrap().to_owned();
            let linked = format!("{scratch}/Ortres AppImage 'quoted'");
            let bare = format!("{scratch}/grok");
            for directory in ["relative-bin", "directory-bin/grok", "valid-bin"] {
                std::fs::create_dir_all(format!("{scratch}/{directory}")).unwrap();
            }
            for link in [
                linked.clone(),
                bare.clone(),
                format!("{scratch}/relative-bin/grok"),
                format!("{scratch}/valid-bin/grok"),
            ] {
                std::os::unix::fs::symlink("/bin/sh", link).unwrap();
            }
            let resolve = |command: &str, path: Option<&str>| {
                let environment = path
                    .map(|path| HashMap::from([("PATH".to_owned(), path.to_owned())]))
                    .unwrap_or_default();
                resolve_linux_cgroup_target_command(command, &scratch, &environment)
            };
            assert_eq!(resolve("grok", Some(&scratch)), Some(bare.clone()));
            assert_eq!(resolve("grok", Some("")), Some(bare));
            // Without PATH the search is /usr/bin:/bin; the fixture lives only in the folder.
            assert_eq!(resolve("grok", None), None);
            assert!(resolve("sh", None).is_some());
            assert_eq!(
                resolve("grok", Some("relative-bin")),
                Some(format!("{scratch}/relative-bin/grok"))
            );
            assert_eq!(
                resolve("grok", Some("directory-bin:valid-bin")),
                Some(format!("{scratch}/valid-bin/grok"))
            );
            let output = format!("{scratch}/argv");
            let script = r#"printf "%s\n" "$1" "$2" "$3" "${ELECTRON_RUN_AS_NODE-unset}" "${T3_ACP_CGROUP_WRAPPER-unset}" > "$4""#;
            let args = [
                "-c",
                script,
                "target",
                "space value",
                "single'quote",
                "double\"quote",
                &output,
            ]
            .map(str::to_owned);
            let wrapped = wrap_command_for_linux_cgroup(lease.as_ref(), &linked, &args);
            let result = Command::new(&wrapped.command)
                .args(&wrapped.args)
                .env("ELECTRON_RUN_AS_NODE", "1")
                .env("T3_ACP_CGROUP_WRAPPER", "1")
                .output()
                .unwrap();
            release_lease(lease.as_ref()).await;
            assert!(result.status.success(), "{result:?}");
            assert_eq!(
                std::fs::read_to_string(&output).unwrap(),
                "space value\nsingle'quote\ndouble\"quote\nunset\nunset\n"
            );
        }

        /// A lease that is a plain folder, so no cgroup delegation is needed.
        struct FolderLease {
            path: String,
            relative_path: String,
        }

        impl AcpLinuxCgroupLease for FolderLease {
            fn contains(&self, _pid: i64) -> bool {
                false
            }
            fn exists(&self) -> bool {
                true
            }
            fn path(&self) -> &str {
                &self.path
            }
            fn relative_path(&self) -> &str {
                &self.relative_path
            }
            fn kill(&self) -> io::Result<()> {
                Ok(())
            }
            fn populated(&self) -> io::Result<bool> {
                Ok(false)
            }
            fn remove(&self) -> io::Result<()> {
                Ok(())
            }
        }

        /// A plain folder that stands in for cgroupfs: the wrapper appends the agent's pid to
        /// its `cgroup.procs` and stays in this process's cgroup, which the lease reports.
        struct ProcsLease {
            path: String,
            relative_path: String,
            exists: Arc<AtomicBool>,
        }

        fn live_pids(path: &str) -> Vec<i64> {
            let tree = make_posix_process_tree_controller("linux").unwrap();
            std::fs::read_to_string(format!("{path}/cgroup.procs"))
                .unwrap()
                .split_whitespace()
                .map(|pid| pid.parse().unwrap())
                .filter(|pid| {
                    tree.identity(*pid)
                        .is_some_and(|process| !posix_process_is_zombie(&process))
                })
                .collect()
        }

        impl AcpLinuxCgroupLease for ProcsLease {
            fn contains(&self, pid: i64) -> bool {
                live_pids(&self.path).contains(&pid)
            }
            fn exists(&self) -> bool {
                self.exists.load(Ordering::SeqCst)
            }
            fn path(&self) -> &str {
                &self.path
            }
            fn relative_path(&self) -> &str {
                &self.relative_path
            }
            fn kill(&self) -> io::Result<()> {
                let tree = make_posix_process_tree_controller("linux").unwrap();
                for pid in live_pids(&self.path) {
                    tree.signal_process(pid, AcpPosixSignal::Kill)
                        .map_err(io::Error::other)?;
                }
                Ok(())
            }
            fn populated(&self) -> io::Result<bool> {
                Ok(!live_pids(&self.path).is_empty())
            }
            fn remove(&self) -> io::Result<()> {
                self.exists.store(false, Ordering::SeqCst);
                Ok(())
            }
        }

        struct ProcsController {
            path: String,
            relative_path: String,
            exists: Arc<AtomicBool>,
        }

        impl AcpLinuxCgroupController for ProcsController {
            fn create(&self) -> Option<Box<dyn AcpLinuxCgroupLease>> {
                Some(Box::new(ProcsLease {
                    path: self.path.clone(),
                    relative_path: self.relative_path.clone(),
                    exists: Arc::clone(&self.exists),
                }))
            }
        }

        /// The host's own tree, counting how often it lists children.
        struct CountingTree {
            inner: Box<dyn AcpPosixProcessTreeController>,
            child_list_reads: AtomicUsize,
        }

        impl AcpPosixProcessTreeController for CountingTree {
            fn child_pids_of(&self, pid: i64) -> Vec<i64> {
                self.child_list_reads.fetch_add(1, Ordering::SeqCst);
                self.inner.child_pids_of(pid)
            }
            fn children_of(&self, pid: i64) -> Vec<AcpPosixProcessIdentity> {
                self.inner.children_of(pid)
            }
            fn identity(&self, pid: i64) -> Option<AcpPosixProcessIdentity> {
                self.inner.identity(pid)
            }
            fn snapshot(&self) -> Result<Vec<AcpPosixProcessIdentity>, String> {
                self.inner.snapshot()
            }
            fn signal_process(&self, pid: i64, signal: AcpPosixSignal) -> Result<(), String> {
                self.inner.signal_process(pid, signal)
            }
        }

        // AcpAdapterV2.test.ts:6474 "does not poll the process ledger while a cgroup lease owns
        // teardown"
        #[tokio::test]
        async fn does_not_poll_the_process_ledger_while_a_cgroup_lease_owns_teardown() {
            let own = std::fs::read_to_string("/proc/self/cgroup").unwrap();
            let Some(relative_path) = parse_unified_cgroup_path(&own) else {
                return;
            };
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().to_str().unwrap().to_owned();
            std::fs::write(format!("{path}/cgroup.procs"), "").unwrap();
            let exists = Arc::new(AtomicBool::new(true));
            let tree = Arc::new(CountingTree {
                inner: make_posix_process_tree_controller("linux").unwrap(),
                child_list_reads: AtomicUsize::new(0),
            });
            let mut options = options("", "echo ready; exec sleep 600");
            options.own_detached_process_group = Some(true);
            options.own_descendant_process_groups = Some(true);
            options.process_group_platform = Some("linux".to_owned());
            let host = AcpProcessHost {
                linux_cgroup_controller: Some(Arc::new(ProcsController {
                    path: path.clone(),
                    relative_path,
                    exists: Arc::clone(&exists),
                })),
                posix_process_tree_controller: Some(tree.clone()),
                ..host()
            };
            let mut process = spawn_acp_process(&options, &host, ignore_failure())
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(process.stdout.as_mut().unwrap())
                .read_line(&mut line)
                .await
                .unwrap();
            // Only the root it may signal at teardown is read, and nothing keeps observing.
            assert_eq!(tree.child_list_reads.load(Ordering::SeqCst), 1);
            assert!(process.parts.observer.is_none());
            let agent = live_pids(&path);
            assert_eq!(agent, [i64::from(process.pid())]);
            process.close().await;
            assert_eq!(live_pids(&path), Vec::<i64>::new());
            assert!(!exists.load(Ordering::SeqCst));
        }

        // AcpSessionRuntime.processTree.test.ts:217
        #[test]
        fn contains_a_packaged_runtime_command_without_requiring_cgroup_delegation() {
            let folder = tempfile::tempdir().unwrap();
            let scratch = folder.path().to_str().unwrap().to_owned();
            let output = format!("{scratch}/argv output");
            let mut lease = FolderLease {
                path: format!("{scratch}/lease with spaces"),
                relative_path: parse_unified_cgroup_path(
                    &std::fs::read_to_string("/proc/self/cgroup").unwrap(),
                )
                .unwrap(),
            };
            std::fs::create_dir(&lease.path).unwrap();
            std::fs::write(format!("{}/cgroup.procs", lease.path), "").unwrap();
            let run = |lease: &FolderLease, shell: &str, command: &str, args: &[&str]| {
                let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
                let wrapped = wrap_command_for_linux_cgroup(lease, command, &args);
                Command::new(shell)
                    .args(&wrapped.args)
                    .env("ELECTRON_RUN_AS_NODE", "1")
                    .env("T3_ACP_CGROUP_WRAPPER", "1")
                    .output()
            };
            let script = r#"printf "%s\n" "$0" "$1" "$2" "$3" "${ELECTRON_RUN_AS_NODE-}" "${T3_ACP_CGROUP_WRAPPER-}" > "$4""#;
            let result = run(
                &lease,
                "/bin/sh",
                "/bin/sh",
                &[
                    "-c",
                    script,
                    "packaged-target",
                    "space value",
                    "single'quote",
                    "double\"quote",
                    &output,
                ],
            )
            .unwrap();
            assert_eq!(result.status.code(), Some(0), "{result:?}");
            assert_eq!(
                std::fs::read_to_string(&output).unwrap(),
                "packaged-target\nspace value\nsingle'quote\ndouble\"quote\n\n\n"
            );
            let procs = std::fs::read_to_string(format!("{}/cgroup.procs", lease.path)).unwrap();
            assert!(procs.trim().parse::<u32>().is_ok(), "{procs:?}");

            std::fs::remove_file(&output).unwrap();
            let relative_path = std::mem::replace(
                &mut lease.relative_path,
                "/not-the-current-cgroup".to_owned(),
            );
            let mismatch = run(
                &lease,
                "/bin/sh",
                "/bin/sh",
                &["-c", "printf executed > \"$0\"", &output],
            )
            .unwrap();
            assert_eq!(mismatch.status.code(), Some(126), "{mismatch:?}");
            assert!(!Path::new(&output).exists());

            lease.relative_path = relative_path;
            let missing = run(&lease, "/bin/sh", "/nonexistent-t3-probe", &[]).unwrap();
            assert_eq!(missing.status.code(), Some(125), "{missing:?}");
            // dash runs EXIT traps after a failed exec; bash does not, so exercise both.
            if let Ok(bash) = run(&lease, "bash", "/nonexistent-t3-probe", &[]) {
                assert_eq!(bash.status.code(), Some(125), "{bash:?}");
                assert!(String::from_utf8_lossy(&bash.stderr).contains("/nonexistent-t3-probe"));
            }
        }
    }
}

#![allow(dead_code)]
#![allow(clippy::type_complexity)]
//! Port of `packages/provider-acp/src/server/clientTerminals.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::StreamExt;
use futures::future::{BoxFuture, join_all};
use futures::stream::BoxStream;
use ortres_shared::host_process::Environment;
use ortres_shared::shell::resolve_command_path::git_for_windows_bash;
use ortres_shared::shell::resolve_spawn_executable_with_node;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::node_child_process::{ChildCommand, chunks, spawn_child, spawn_error_message};
use crate::provider_fx::server_acp_support::AcpRequestError;

const MAX_LIVE_TERMINALS: usize = 16;
const MAX_UNRELEASED_TERMINALS: usize = 64;
const MAX_RETAINED_TERMINALS: usize = 32;
const MAX_RETAINED_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_OUTPUT_BYTE_LIMIT: usize = 4 * 1024 * 1024;
const MAX_OUTPUT_BYTE_LIMIT: usize = 8 * 1024 * 1024;
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(1);
const DEFAULT_FORCE_KILL_AFTER: Duration = Duration::from_secs(5);

fn terminal_request_error(message: String) -> AcpRequestError {
    AcpRequestError {
        code: -32603,
        error_message: message,
        data: None,
    }
}

#[derive(Debug, Default)]
struct OutputBufferState {
    chunks: std::collections::VecDeque<Vec<u8>>,
    bytes: usize,
    truncated: bool,
    limit: usize,
}

fn trim_output_start(state: &mut OutputBufferState, bytes: usize) {
    let mut remaining = bytes.min(state.bytes);
    while remaining > 0 {
        let Some(head) = state.chunks.front_mut() else {
            return;
        };
        if head.len() <= remaining {
            state.bytes -= head.len();
            remaining -= head.len();
            state.chunks.pop_front();
        } else {
            head.drain(..remaining);
            state.bytes -= remaining;
            remaining = 0;
        }
        state.truncated = true;
    }
}

fn append_output(state: &mut OutputBufferState, chunk: Vec<u8>) {
    state.bytes += chunk.len();
    state.chunks.push_back(chunk);
    // The spec requires truncation from the beginning of the output.
    if state.bytes > state.limit {
        trim_output_start(state, state.bytes - state.limit);
    }
}

fn read_output(state: &OutputBufferState) -> String {
    let mut combined = Vec::with_capacity(state.bytes);
    for chunk in &state.chunks {
        combined.extend_from_slice(chunk);
    }
    // The spec requires truncation at a UTF-8 character boundary.
    let start = if state.truncated {
        combined
            .iter()
            .take_while(|byte| **byte & 0b1100_0000 == 0b1000_0000)
            .count()
    } else {
        0
    };
    String::from_utf8_lossy(combined.get(start..).unwrap_or(&[])).into_owned()
}

/// The name in `signal: '…'`; `message` is the exit failure's own cause message when it has one.
fn terminal_exit_signal(message: &str) -> Option<String> {
    message
        .split("signal: '")
        .skip(1)
        .filter_map(|rest| rest.split_once('\''))
        .map(|(signal, _)| signal)
        .find(|signal| !signal.is_empty())
        .map(str::to_owned)
}

/// `TerminalExitStatus` and `WaitForTerminalExitResponse` of the ACP schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExitStatus {
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVariable {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalRequest {
    pub session_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<EnvVariable>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_byte_limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalResponse {
    pub terminal_id: String,
}

/// The `{ sessionId, terminalId }` request that output, wait, kill and release share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalRequest {
    pub session_id: String,
    pub terminal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutputResponse {
    pub output: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<TerminalExitStatus>,
}

/// `AcpTerminalOutputSnapshot`.
pub type AcpTerminalOutputSnapshot = TerminalOutputResponse;

/// What `acpTerminalCommand` asks the spawner to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpTerminalCommand {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    /// The child's whole environment; a `None` value leaves the name out.
    pub env: Environment,
    pub shell: bool,
    pub force_kill_after: Duration,
}

/// A spawned terminal command.
pub struct AcpTerminalChild {
    pub stdout: BoxStream<'static, Vec<u8>>,
    pub stderr: BoxStream<'static, Vec<u8>>,
    /// The exit code, or the message of the failure that ended the process.
    pub exit_code: BoxFuture<'static, Result<i64, String>>,
    /// Asks the process to stop, and kills it once the deadline passes.
    pub kill: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
    /// Closes the process scope, which also stops the process.
    pub dispose: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

/// `ChildProcessSpawner`. Dropping the returned future must leave no process behind.
pub type AcpTerminalSpawner = Arc<
    dyn Fn(AcpTerminalCommand) -> BoxFuture<'static, Result<AcpTerminalChild, String>>
        + Send
        + Sync,
>;

/// The host's `ChildProcessSpawner`.
pub fn node_acp_terminal_spawner() -> AcpTerminalSpawner {
    Arc::new(|command| {
        Box::pin(async move {
            let name = command.command.clone();
            let child = spawn_child(&ChildCommand {
                command: command.command,
                args: command.args,
                shell: command.shell,
                cwd: Some(command.cwd),
                env: Some(
                    command
                        .env
                        .into_iter()
                        .filter_map(|(name, value)| Some((name, value?)))
                        .collect(),
                ),
                force_kill_after: Some(command.force_kill_after),
                ..ChildCommand::default()
            })
            .map_err(|error| spawn_error_message(&name, &error))?;
            let scope = Arc::new(child.scope);
            let exit = scope.exit_code();
            let killed = Arc::clone(&scope);
            Ok(AcpTerminalChild {
                stdout: chunks(child.stdout),
                stderr: chunks(child.stderr),
                exit_code: Box::pin(async move { exit.await.map(i64::from) }),
                kill: Arc::new(move |deadline| {
                    let scope = Arc::clone(&killed);
                    Box::pin(async move { scope.kill(Some(deadline)).await })
                }),
                dispose: Arc::new(move || {
                    let scope = Arc::clone(&scope);
                    Box::pin(async move { scope.close().await })
                }),
            })
        })
    })
}

/// `SpawnExecutableResolution`: (command, platform, environment) to an executable.
pub type AcpExecutableResolver =
    Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>;

/// `AcpClientTerminalsOptions`.
#[derive(Clone, Default)]
pub struct AcpClientTerminalsOptions {
    /// Devin sends shell source in command, rather than an executable plus args.
    pub shell_commands: bool,
    pub default_cwd: String,
    pub environment: Option<Environment>,
    pub environment_for_session: Option<Arc<dyn Fn(&str) -> Option<Environment> + Send + Sync>>,
    pub force_kill_after: Option<Duration>,
}

/// The services `makeAcpClientTerminals` reads from its context.
#[derive(Clone)]
pub struct AcpClientTerminalsServices {
    pub spawner: AcpTerminalSpawner,
    pub is_windows: bool,
    /// Read again for each terminal.
    pub environment: Arc<dyn Fn() -> Environment + Send + Sync>,
    pub resolve_executable: AcpExecutableResolver,
    /// (message, operation, detail).
    pub log_warning: Arc<dyn Fn(&str, &str, &str) + Send + Sync>,
}

impl AcpClientTerminalsServices {
    /// This host's own services, running real processes.
    pub fn live() -> Self {
        Self::for_host(
            node_acp_terminal_spawner(),
            Arc::new(|message, operation, detail| {
                eprintln!("{message} operation={operation} detail={detail}");
            }),
        )
    }

    /// This host's own services around `spawner`.
    pub fn for_host(
        spawner: AcpTerminalSpawner,
        log_warning: Arc<dyn Fn(&str, &str, &str) + Send + Sync>,
    ) -> Self {
        Self {
            spawner,
            is_windows: ortres_shared::host_process::is_windows(),
            environment: Arc::new(ortres_shared::host_process::environment),
            resolve_executable: Arc::new(resolve_spawn_executable_with_node),
            log_warning,
        }
    }
}

fn acp_terminal_command(
    request: &CreateTerminalRequest,
    shell_commands: bool,
    // Windows only: the shell source runs here instead of Node's cmd.exe.
    posix_shell: Option<String>,
    default_cwd: &str,
    environment: Environment,
    force_kill_after: Duration,
) -> AcpTerminalCommand {
    let args = request.args.clone().unwrap_or_default();
    let is_shell_source = shell_commands && args.is_empty();
    let mut result = AcpTerminalCommand {
        command: request.command.clone(),
        args,
        cwd: request
            .cwd
            .clone()
            .unwrap_or_else(|| default_cwd.to_owned()),
        env: environment,
        shell: is_shell_source,
        force_kill_after,
    };
    if let Some(posix_shell) = posix_shell.filter(|_| is_shell_source) {
        // Native tools write in the console code page and output is decoded as UTF-8. The spawner
        // hides the window, so each terminal has its own console and the change stays inside it.
        let source = format!("chcp.com 65001 >/dev/null 2>&1\n{}", request.command);
        result.command = posix_shell;
        result.args = vec!["-c".to_owned(), source];
        result.shell = false;
    }
    result
}

/// Windows variable names are case-insensitive and Node passes only one spelling to the child,
/// so a later layer's `Path` must replace an earlier `PATH` rather than sit beside it.
fn merge_environments(is_windows: bool, layers: Vec<Environment>) -> Environment {
    let mut variables: Environment = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (name, value) in layers.into_iter().flatten() {
        let key = if is_windows {
            name.to_uppercase()
        } else {
            name.clone()
        };
        match positions.get(&key).and_then(|at| variables.get_mut(*at)) {
            Some(variable) => *variable = (name, value),
            None => {
                positions.insert(key, variables.len());
                variables.push((name, value));
            }
        }
    }
    variables
}

/// A streaming `TextDecoder("utf-8", { ignoreBOM: true })` that writes UTF-8 back out.
#[derive(Default)]
struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let bytes = std::mem::take(&mut self.pending);
        let mut rest = bytes.as_slice();
        let mut text = Vec::with_capacity(rest.len());
        loop {
            let error = match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.extend_from_slice(valid.as_bytes());
                    return text;
                }
                Err(error) => error,
            };
            let (valid, invalid) = rest.split_at(error.valid_up_to());
            text.extend_from_slice(valid);
            let Some(length) = error.error_len() else {
                self.pending = invalid.to_vec();
                return text;
            };
            text.extend_from_slice("\u{fffd}".as_bytes());
            rest = invalid.get(length..).unwrap_or(&[]);
        }
    }

    fn finish(self) -> Vec<u8> {
        if self.pending.is_empty() {
            Vec::new()
        } else {
            "\u{fffd}".as_bytes().to_vec()
        }
    }
}

struct ManagedAcpTerminal {
    terminal_id: String,
    session_id: String,
    command_line: String,
    buffer: OutputBufferState,
    exit: watch::Receiver<Option<TerminalExitStatus>>,
    kill: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
    dispose: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    exit_status: Option<TerminalExitStatus>,
    released: bool,
}

#[derive(Default)]
struct Terminals {
    /// In creation order.
    entries: Vec<ManagedAcpTerminal>,
    created: u64,
}

impl Terminals {
    fn get(&self, terminal_id: &str) -> Option<&ManagedAcpTerminal> {
        self.entries
            .iter()
            .find(|terminal| terminal.terminal_id == terminal_id)
    }

    fn get_mut(&mut self, terminal_id: &str) -> Option<&mut ManagedAcpTerminal> {
        self.entries
            .iter_mut()
            .find(|terminal| terminal.terminal_id == terminal_id)
    }

    fn enforce_total_output_limit(&mut self) {
        let total: usize = self
            .entries
            .iter()
            .map(|terminal| terminal.buffer.bytes)
            .sum();
        let mut excess = total.saturating_sub(MAX_RETAINED_OUTPUT_BYTES);
        for terminal in &mut self.entries {
            if excess == 0 {
                return;
            }
            let before = terminal.buffer.bytes;
            trim_output_start(&mut terminal.buffer, excess);
            excess -= before - terminal.buffer.bytes;
        }
    }

    fn prune_released_snapshots(&mut self) {
        let released = |terminal: &&ManagedAcpTerminal| terminal.released;
        let mut count = self.entries.iter().filter(released).count();
        let mut retained_bytes: usize = self
            .entries
            .iter()
            .filter(released)
            .map(|terminal| terminal.buffer.bytes)
            .sum();
        while count > MAX_RETAINED_TERMINALS || retained_bytes > MAX_RETAINED_OUTPUT_BYTES {
            let Some(oldest) = self.entries.iter().position(|terminal| terminal.released) else {
                return;
            };
            retained_bytes -= self.entries.remove(oldest).buffer.bytes;
            count -= 1;
        }
    }
}

fn lock(terminals: &Mutex<Terminals>) -> MutexGuard<'_, Terminals> {
    terminals
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn wait_for_status(
    mut exit: watch::Receiver<Option<TerminalExitStatus>>,
) -> TerminalExitStatus {
    match exit.wait_for(Option::is_some).await {
        Ok(status) => status.clone(),
        // The task that reports the exit only ends early with the runtime itself.
        Err(_) => None,
    }
    .unwrap_or(TerminalExitStatus {
        exit_code: None,
        signal: None,
    })
}

/// Runs `body` to its end even when the caller stops waiting (`Effect.uninterruptible`).
async fn uninterruptible<T: Send + 'static>(
    body: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    tokio::spawn(body).await.ok()
}

/// `AcpClientTerminals`. Its methods need a running tokio runtime.
#[derive(Clone)]
pub struct AcpClientTerminals {
    options: AcpClientTerminalsOptions,
    services: AcpClientTerminalsServices,
    creation_permit: Arc<Semaphore>,
    terminals: Arc<Mutex<Terminals>>,
}

/// `makeAcpClientTerminals`.
pub fn make_acp_client_terminals(
    options: AcpClientTerminalsOptions,
    services: AcpClientTerminalsServices,
) -> AcpClientTerminals {
    AcpClientTerminals {
        options,
        services,
        creation_permit: Arc::new(Semaphore::new(1)),
        terminals: Arc::default(),
    }
}

impl AcpClientTerminals {
    fn logged<T>(
        &self,
        operation: &str,
        result: Result<T, AcpRequestError>,
    ) -> Result<T, AcpRequestError> {
        if let Err(error) = &result {
            (self.services.log_warning)(
                "ACP client terminal operation failed",
                operation,
                &error.error_message,
            );
        }
        result
    }

    /// Reads a terminal the session still holds; logs and fails for any other.
    fn require_terminal<T>(
        &self,
        request: &TerminalRequest,
        operation: &str,
        read: impl FnOnce(&mut ManagedAcpTerminal) -> T,
    ) -> Result<T, AcpRequestError> {
        let terminal_id = &request.terminal_id;
        let result = lock(&self.terminals)
            .get_mut(terminal_id)
            .filter(|terminal| terminal.session_id == request.session_id && !terminal.released)
            .map(read)
            .ok_or_else(|| {
                terminal_request_error(format!(
                    "ACP {operation} received an unknown terminal ID '{terminal_id}'."
                ))
            });
        self.logged(operation, result)
    }

    fn check_capacity(&self) -> Result<(), AcpRequestError> {
        let terminals = lock(&self.terminals);
        let unreleased = || {
            terminals
                .entries
                .iter()
                .filter(|terminal| !terminal.released)
        };
        if unreleased().count() >= MAX_UNRELEASED_TERMINALS {
            return Err(terminal_request_error(format!(
                "ACP terminal/create exceeded the limit of {MAX_UNRELEASED_TERMINALS} unreleased terminals."
            )));
        }
        if unreleased()
            .filter(|terminal| terminal.exit_status.is_none())
            .count()
            >= MAX_LIVE_TERMINALS
        {
            return Err(terminal_request_error(format!(
                "ACP terminal/create exceeded the limit of {MAX_LIVE_TERMINALS} concurrent terminals."
            )));
        }
        Ok(())
    }

    fn terminal_environment(&self, request: &CreateTerminalRequest) -> Environment {
        // Thread credentials and identity must come from the requesting session.
        let mut inherited = self
            .options
            .environment
            .clone()
            .unwrap_or_else(|| (self.services.environment)());
        inherited.retain(|(name, _)| {
            let name = name.to_uppercase();
            !name.starts_with("T3_ACP_MCP_") && name != "ORTRES_THREAD_ID"
        });
        let session = self
            .options
            .environment_for_session
            .as_ref()
            .and_then(|environment_for| environment_for(&request.session_id))
            .unwrap_or_default();
        let requested = request
            .env
            .iter()
            .flatten()
            .map(|variable| (variable.name.clone(), Some(variable.value.clone())))
            .collect();
        merge_environments(
            self.services.is_windows,
            vec![inherited, session, requested],
        )
    }

    async fn create_terminal(
        &self,
        request: &CreateTerminalRequest,
    ) -> Result<CreateTerminalResponse, AcpRequestError> {
        let _permit = self.creation_permit.acquire().await;
        self.check_capacity()?;
        let environment = self.terminal_environment(request);
        // Agents that send shell source write bash; Node's shell on Windows is cmd.exe.
        let posix_shell = if self.services.is_windows && self.options.shell_commands {
            let variables = environment
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.clone()?)))
                .collect();
            (self.services.resolve_executable)("git", "win32", &variables)
                .and_then(|git| git_for_windows_bash(&git, None))
        } else {
            None
        };
        let command = acp_terminal_command(
            request,
            self.options.shell_commands,
            posix_shell,
            &self.options.default_cwd,
            environment,
            self.force_kill_after(),
        );
        let child = (self.services.spawner)(command).await.map_err(|_| {
            terminal_request_error(format!(
                "Could not start terminal command '{}'.",
                request.command
            ))
        })?;
        Ok(self.track(request, child))
    }

    fn force_kill_after(&self) -> Duration {
        self.options
            .force_kill_after
            .unwrap_or(DEFAULT_FORCE_KILL_AFTER)
    }

    /// Records the child and starts reading its output and exit.
    fn track(
        &self,
        request: &CreateTerminalRequest,
        child: AcpTerminalChild,
    ) -> CreateTerminalResponse {
        let (exited, exit) = watch::channel(None);
        let mut terminals = lock(&self.terminals);
        terminals.created += 1;
        let terminal_id = format!("t3-term-{}", terminals.created);
        let requested_limit = request
            .output_byte_limit
            .map_or(DEFAULT_OUTPUT_BYTE_LIMIT, |limit| {
                usize::try_from(limit).unwrap_or(usize::MAX)
            });
        terminals.entries.push(ManagedAcpTerminal {
            terminal_id: terminal_id.clone(),
            session_id: request.session_id.clone(),
            command_line: std::iter::once(&request.command)
                .chain(request.args.iter().flatten())
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
            buffer: OutputBufferState {
                limit: requested_limit.min(MAX_OUTPUT_BYTE_LIMIT),
                ..OutputBufferState::default()
            },
            exit,
            kill: child.kill,
            dispose: child.dispose,
            exit_status: None,
            released: false,
        });
        drop(terminals);

        let stdout = tokio::spawn(self.clone().pump(terminal_id.clone(), child.stdout));
        let stderr = tokio::spawn(self.clone().pump(terminal_id.clone(), child.stderr));
        let terminals = Arc::clone(&self.terminals);
        let id = terminal_id.clone();
        let exit_code = child.exit_code;
        tokio::spawn(async move {
            let status = match exit_code.await {
                Ok(code) => TerminalExitStatus {
                    exit_code: Some(code),
                    signal: None,
                },
                Err(message) => TerminalExitStatus {
                    exit_code: None,
                    signal: terminal_exit_signal(&message),
                },
            };
            // A background child can inherit the pipes and hold them open indefinitely.
            let _ = tokio::time::timeout(OUTPUT_DRAIN_GRACE, join_all([stdout, stderr])).await;
            if let Some(terminal) = lock(&terminals).get_mut(&id) {
                terminal.exit_status = Some(status.clone());
            }
            exited.send_replace(Some(status));
        });
        CreateTerminalResponse { terminal_id }
    }

    /// Each pipe has its own UTF-8 decoder, so the other pipe cannot split a character.
    async fn pump(self, terminal_id: String, mut stream: BoxStream<'static, Vec<u8>>) {
        let append = |chunk: Vec<u8>| {
            let mut terminals = lock(&self.terminals);
            if !chunk.is_empty()
                && let Some(terminal) = terminals.get_mut(&terminal_id)
            {
                append_output(&mut terminal.buffer, chunk);
                terminals.enforce_total_output_limit();
            }
        };
        let mut decoder = Utf8Decoder::default();
        while let Some(chunk) = stream.next().await {
            append(decoder.push(&chunk));
        }
        append(decoder.finish());
    }

    pub async fn create(
        &self,
        request: &CreateTerminalRequest,
    ) -> Result<CreateTerminalResponse, AcpRequestError> {
        let result = self.create_terminal(request).await;
        self.logged("terminal/create", result)
    }

    pub fn output(
        &self,
        request: &TerminalRequest,
    ) -> Result<TerminalOutputResponse, AcpRequestError> {
        self.require_terminal(request, "terminal/output", |terminal| snapshot(terminal))
    }

    pub async fn wait_for_exit(
        &self,
        request: &TerminalRequest,
    ) -> Result<TerminalExitStatus, AcpRequestError> {
        let exit = self.require_terminal(request, "terminal/wait_for_exit", |terminal| {
            terminal.exit.clone()
        })?;
        Ok(wait_for_status(exit).await)
    }

    /// The ACP response is an empty object.
    pub async fn kill(&self, request: &TerminalRequest) -> Result<(), AcpRequestError> {
        // The spawner only applies the command's deadline when its scope closes; an explicit
        // kill must pass it or a SIGTERM-ignoring command never exits.
        let kill = self.require_terminal(request, "terminal/kill", |terminal| {
            Arc::clone(&terminal.kill)
        })?;
        kill(self.force_kill_after()).await;
        Ok(())
    }

    /// The ACP response is an empty object.
    pub async fn release(&self, request: &TerminalRequest) -> Result<(), AcpRequestError> {
        let (dispose, exit) = self.require_terminal(request, "terminal/release", |terminal| {
            terminal.released = true;
            (Arc::clone(&terminal.dispose), terminal.exit.clone())
        })?;
        let terminals = Arc::clone(&self.terminals);
        uninterruptible(async move {
            dispose().await;
            wait_for_status(exit).await;
            lock(&terminals).prune_released_snapshots();
        })
        .await;
        Ok(())
    }

    /// Buffered output for embedded tool-call content; survives release.
    pub fn read_output_snapshot(
        &self,
        session_id: &str,
        terminal_id: &str,
    ) -> Option<AcpTerminalOutputSnapshot> {
        lock(&self.terminals)
            .get(terminal_id)
            .filter(|terminal| terminal.session_id == session_id)
            .map(snapshot)
    }

    pub fn read_command_line(&self, terminal_id: &str) -> Option<String> {
        lock(&self.terminals)
            .get(terminal_id)
            .map(|terminal| terminal.command_line.clone())
    }

    pub async fn dispose_all(&self) {
        let terminals = Arc::clone(&self.terminals);
        uninterruptible(async move {
            let disposals: Vec<_> = lock(&terminals)
                .entries
                .iter_mut()
                .map(|terminal| {
                    terminal.released = true;
                    let dispose = Arc::clone(&terminal.dispose);
                    let exit = terminal.exit.clone();
                    async move {
                        dispose().await;
                        wait_for_status(exit).await;
                    }
                })
                .collect();
            join_all(disposals).await;
            lock(&terminals).prune_released_snapshots();
        })
        .await;
    }
}

fn snapshot(terminal: &ManagedAcpTerminal) -> AcpTerminalOutputSnapshot {
    AcpTerminalOutputSnapshot {
        output: read_output(&terminal.buffer),
        truncated: terminal.buffer.truncated,
        exit_status: terminal.exit_status.clone(),
    }
}

/// `resolveEmbeddedTerminalContent`: `notification` is an ACP `SessionNotification`.
pub fn resolve_embedded_terminal_content(
    mut notification: Value,
    read_output_snapshot: impl Fn(&str, &str) -> Option<AcpTerminalOutputSnapshot>,
) -> Value {
    let session_id = notification
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let kind = notification
        .get("update")
        .and_then(|update| update.get("sessionUpdate"))
        .and_then(Value::as_str);
    if !matches!(kind, Some("tool_call" | "tool_call_update")) {
        return notification;
    }
    let content = notification
        .get_mut("update")
        .and_then(|update| update.get_mut("content"))
        .and_then(Value::as_array_mut);
    for entry in content.into_iter().flatten() {
        if entry.get("type").and_then(Value::as_str) != Some("terminal") {
            continue;
        }
        let terminal_id = entry
            .get("terminalId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = read_output_snapshot(&session_id, terminal_id).map_or_else(
            || format!("[terminal {terminal_id}]"),
            |snapshot| snapshot.output,
        );
        *entry = json!({ "type": "content", "content": { "type": "text", "text": text } });
    }
    notification
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use pretty_assertions::assert_eq;
    use tokio::sync::{mpsc, oneshot};

    /// The test's end of one fake process.
    struct Process {
        command: AcpTerminalCommand,
        stdout: Option<mpsc::UnboundedSender<Vec<u8>>>,
        stderr: Option<mpsc::UnboundedSender<Vec<u8>>>,
        exit: Arc<Mutex<Option<oneshot::Sender<Result<i64, String>>>>>,
        kills: Arc<Mutex<Vec<Duration>>>,
    }

    impl Process {
        fn exit(&mut self, result: Result<i64, String>) {
            self.stdout = None;
            self.stderr = None;
            stop(&self.exit, result);
        }
    }

    type ExitSender = Mutex<Option<oneshot::Sender<Result<i64, String>>>>;

    fn stop(exit: &ExitSender, result: Result<i64, String>) {
        if let Some(sender) = exit.lock().unwrap().take() {
            let _ = sender.send(result);
        }
    }

    fn output_stream(receiver: mpsc::UnboundedReceiver<Vec<u8>>) -> BoxStream<'static, Vec<u8>> {
        futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|chunk| (chunk, receiver))
        })
        .boxed()
    }

    fn fake_spawner() -> (AcpTerminalSpawner, mpsc::UnboundedReceiver<Process>) {
        let (processes, spawned) = mpsc::unbounded_channel();
        let spawner: AcpTerminalSpawner = Arc::new(move |command| {
            let (stdout, stdout_reader) = mpsc::unbounded_channel();
            let (stderr, stderr_reader) = mpsc::unbounded_channel();
            let (exit, exited) = oneshot::channel();
            let exit = Arc::new(Mutex::new(Some(exit)));
            let kills = Arc::new(Mutex::new(Vec::new()));
            let child = AcpTerminalChild {
                stdout: output_stream(stdout_reader),
                stderr: output_stream(stderr_reader),
                exit_code: exited
                    .map(|result| result.unwrap_or(Err("dropped".to_owned())))
                    .boxed(),
                kill: Arc::new({
                    let (exit, kills) = (Arc::clone(&exit), Arc::clone(&kills));
                    move |deadline| {
                        kills.lock().unwrap().push(deadline);
                        stop(
                            &exit,
                            Err("Process interrupted, signal: 'SIGTERM'".to_owned()),
                        );
                        async {}.boxed()
                    }
                }),
                dispose: Arc::new({
                    let exit = Arc::clone(&exit);
                    move || {
                        stop(
                            &exit,
                            Err("Process interrupted, signal: 'SIGTERM'".to_owned()),
                        );
                        async {}.boxed()
                    }
                }),
            };
            let _ = processes.send(Process {
                command,
                stdout: Some(stdout),
                stderr: Some(stderr),
                exit,
                kills,
            });
            async move { Ok(child) }.boxed()
        });
        (spawner, spawned)
    }

    fn services(spawner: AcpTerminalSpawner) -> AcpClientTerminalsServices {
        AcpClientTerminalsServices {
            spawner,
            is_windows: false,
            environment: Arc::new(Vec::new),
            resolve_executable: Arc::new(|_, _, _| None),
            log_warning: Arc::new(|_, _, _| {}),
        }
    }

    fn terminals() -> (AcpClientTerminals, mpsc::UnboundedReceiver<Process>) {
        let (spawner, spawned) = fake_spawner();
        let options = AcpClientTerminalsOptions {
            default_cwd: "/work".to_owned(),
            ..Default::default()
        };
        (
            make_acp_client_terminals(options, services(spawner)),
            spawned,
        )
    }

    fn create_request(command: &str) -> CreateTerminalRequest {
        CreateTerminalRequest {
            session_id: "session".to_owned(),
            command: command.to_owned(),
            ..Default::default()
        }
    }

    async fn create(
        terminals: &AcpClientTerminals,
        request: &CreateTerminalRequest,
    ) -> TerminalRequest {
        TerminalRequest {
            session_id: request.session_id.clone(),
            terminal_id: terminals.create(request).await.unwrap().terminal_id,
        }
    }

    fn exited(code: i64) -> TerminalExitStatus {
        TerminalExitStatus {
            exit_code: Some(code),
            signal: None,
        }
    }

    #[tokio::test]
    async fn runs_a_command_buffers_output_and_reports_the_exit_status() {
        let (terminals, mut spawned) = terminals();
        let mut request = create_request("node");
        request.args = Some(vec!["-e".to_owned(), "x".to_owned()]);
        let terminal = create(&terminals, &request).await;
        assert_eq!(terminal.terminal_id, "t3-term-1");
        let mut process = spawned.recv().await.unwrap();
        assert_eq!(process.command.cwd, "/work");
        assert_eq!(process.command.args, ["-e", "x"]);
        assert!(!process.command.shell);
        process
            .stdout
            .as_ref()
            .unwrap()
            .send(b"hello from acp\n".to_vec())
            .unwrap();
        process.exit(Ok(3));
        assert_eq!(terminals.wait_for_exit(&terminal).await.unwrap(), exited(3));
        assert_eq!(
            serde_json::to_value(terminals.output(&terminal).unwrap()).unwrap(),
            json!({ "output": "hello from acp\n", "truncated": false, "exitStatus": { "exitCode": 3, "signal": null } })
        );
        assert_eq!(
            terminals.read_command_line("t3-term-1").as_deref(),
            Some("node -e x")
        );
    }

    #[tokio::test]
    async fn preserves_utf8_when_stderr_interleaves_a_split_stdout_character() {
        let (terminals, mut spawned) = terminals();
        let terminal = create(&terminals, &create_request("fixture")).await;
        let mut process = spawned.recv().await.unwrap();
        let send = |pipe: &Option<mpsc::UnboundedSender<Vec<u8>>>, bytes: &[u8]| {
            pipe.as_ref().unwrap().send(bytes.to_vec()).unwrap();
        };
        send(&process.stdout, &[0xe2]);
        send(&process.stderr, b"X");
        while !terminals.output(&terminal).unwrap().output.contains('X') {
            tokio::task::yield_now().await;
        }
        send(&process.stdout, &[0x82, 0xac]);
        process.exit(Ok(0));
        terminals.wait_for_exit(&terminal).await.unwrap();
        let output = terminals.output(&terminal).unwrap();
        assert_eq!(output.output, "X€");
        assert!(!output.truncated);
        assert_eq!(
            terminals
                .read_output_snapshot("session", &terminal.terminal_id)
                .unwrap()
                .output,
            output.output
        );
    }

    #[test]
    fn decodes_split_and_invalid_utf8_and_keeps_a_byte_order_mark() {
        let mut decoder = Utf8Decoder::default();
        let mut text = decoder.push("\u{feff}a".as_bytes());
        text.extend(decoder.push(&[0xff, b'b', 0xf0, 0x9f]));
        text.extend(decoder.push(&[0x98, 0x80, 0xe2]));
        text.extend(decoder.finish());
        assert_eq!(
            String::from_utf8(text).unwrap(),
            "\u{feff}a\u{fffd}b\u{1f600}\u{fffd}"
        );
    }

    #[tokio::test]
    async fn resolves_terminal_environment_from_the_requesting_acp_session() {
        let (spawner, mut spawned) = fake_spawner();
        let entry = |name: &str, value: &str| (name.to_owned(), Some(value.to_owned()));
        let options = AcpClientTerminalsOptions {
            environment_for_session: Some(Arc::new(move |session| {
                (session != "unknown").then(|| {
                    let token = if session == "session-a" {
                        "token-a"
                    } else {
                        "token-b"
                    };
                    vec![
                        entry("T3_ACP_MCP_AUTHORIZATION", token),
                        entry("ORTRES_THREAD_ID", session),
                    ]
                })
            })),
            ..Default::default()
        };
        let mut services = services(spawner);
        // Exercise Windows' case-insensitive variable names on every OS.
        services.is_windows = true;
        services.environment = Arc::new(move || {
            vec![
                entry("T3_ACP_MCP_AUTHORIZATION", "launching-thread-token"),
                entry("t3_Acp_Mcp_Endpoint", "launching-thread-endpoint"),
                entry("ORTRES_THREAD_ID", "launching-thread"),
                entry("T3_TEST_INHERITED", "refreshed"),
                entry("T3_TEST_OVERRIDE", "inherited"),
            ]
        });
        let terminals = make_acp_client_terminals(options, services);
        for (session, token) in [
            ("session-a", Some("token-a")),
            ("session-b", Some("token-b")),
            ("unknown", None),
        ] {
            let mut request = create_request("node");
            request.session_id = session.to_owned();
            let mut expected = vec![entry("T3_TEST_INHERITED", "refreshed")];
            if let Some(token) = token {
                request.env = Some(
                    [
                        ("T3_TEST_OVERRIDE", "first"),
                        ("t3_Test_Override", "second"),
                        ("T3_TEST_OVERRIDE", "request"),
                    ]
                    .map(|(name, value)| EnvVariable {
                        name: name.to_owned(),
                        value: value.to_owned(),
                    })
                    .to_vec(),
                );
                expected.extend([
                    entry("T3_TEST_OVERRIDE", "request"),
                    entry("T3_ACP_MCP_AUTHORIZATION", token),
                    entry("ORTRES_THREAD_ID", session),
                ]);
            } else {
                expected.push(entry("T3_TEST_OVERRIDE", "inherited"));
            }
            create(&terminals, &request).await;
            assert_eq!(spawned.recv().await.unwrap().command.env, expected);
        }
    }

    #[test]
    fn runs_shell_source_in_a_shell_and_in_git_bash_on_windows() {
        let build = |args: Option<Vec<String>>, posix_shell: Option<&str>| {
            let mut request = create_request("printf hi | tr a-z A-Z");
            request.args = args;
            acp_terminal_command(
                &request,
                true,
                posix_shell.map(str::to_owned),
                "/work",
                Vec::new(),
                DEFAULT_FORCE_KILL_AFTER,
            )
        };
        let plain = build(None, None);
        assert!(plain.shell);
        assert_eq!(plain.command, "printf hi | tr a-z A-Z");
        let bash = build(None, Some("C:\\Git\\bin\\bash.exe"));
        assert!(!bash.shell);
        assert_eq!(bash.command, "C:\\Git\\bin\\bash.exe");
        assert_eq!(
            bash.args,
            [
                "-c",
                "chcp.com 65001 >/dev/null 2>&1\nprintf hi | tr a-z A-Z"
            ]
        );
        let executable = build(Some(vec!["x".to_owned()]), Some("bash"));
        assert!(!executable.shell);
        assert_eq!(executable.args, ["x"]);
    }

    #[tokio::test]
    async fn truncates_buffered_output_from_the_beginning_at_the_byte_limit() {
        for (text, limit, expected) in [
            ("a".repeat(64) + "TAIL", 16, "a".repeat(12) + "TAIL"),
            ("€".repeat(16) + "TAIL", 6, "TAIL".to_owned()),
        ] {
            let (terminals, mut spawned) = terminals();
            let mut request = create_request("node");
            request.output_byte_limit = Some(limit);
            let terminal = create(&terminals, &request).await;
            let mut process = spawned.recv().await.unwrap();
            process
                .stdout
                .as_ref()
                .unwrap()
                .send(text.into_bytes())
                .unwrap();
            process.exit(Ok(0));
            terminals.wait_for_exit(&terminal).await.unwrap();
            let output = terminals.output(&terminal).unwrap();
            assert!(output.truncated);
            assert_eq!(output.output, expected);
        }
    }

    #[tokio::test]
    async fn kills_long_running_commands_and_rejects_released_terminal_handles() {
        let (terminals, mut spawned) = terminals();
        let terminal = create(&terminals, &create_request("node")).await;
        let mut process = spawned.recv().await.unwrap();
        process.stdout = None;
        process.stderr = None;
        terminals.kill(&terminal).await.unwrap();
        assert_eq!(*process.kills.lock().unwrap(), [Duration::from_secs(5)]);
        assert_eq!(
            terminals.wait_for_exit(&terminal).await.unwrap(),
            TerminalExitStatus {
                exit_code: None,
                signal: Some("SIGTERM".to_owned())
            }
        );
        terminals.release(&terminal).await.unwrap();
        assert_eq!(
            terminals.output(&terminal).unwrap_err().error_message,
            "ACP terminal/output received an unknown terminal ID 't3-term-1'."
        );
        assert!(
            terminals
                .read_output_snapshot("session", &terminal.terminal_id)
                .is_some()
        );
    }

    #[tokio::test]
    async fn answers_wait_for_exit_when_a_background_child_keeps_the_output_pipes_open() {
        let (terminals, mut spawned) = terminals();
        let terminal = create(&terminals, &create_request("fixture")).await;
        let process = spawned.recv().await.unwrap();
        process
            .stdout
            .as_ref()
            .unwrap()
            .send(b"done\n".to_vec())
            .unwrap();
        stop(&process.exit, Ok(0));
        assert_eq!(terminals.wait_for_exit(&terminal).await.unwrap(), exited(0));
        let output = terminals.output(&terminal).unwrap();
        assert_eq!(output.output, "done\n");
        assert_eq!(output.exit_status, Some(exited(0)));
        assert!(process.stdout.is_some());
    }

    #[tokio::test]
    async fn passes_the_configured_force_kill_deadline() {
        let (spawner, mut spawned) = fake_spawner();
        let options = AcpClientTerminalsOptions {
            force_kill_after: Some(Duration::from_millis(250)),
            ..Default::default()
        };
        let terminals = make_acp_client_terminals(options, services(spawner));
        let terminal = create(&terminals, &create_request("ignores-SIGTERM")).await;
        let process = spawned.recv().await.unwrap();
        terminals.kill(&terminal).await.unwrap();
        assert_eq!(*process.kills.lock().unwrap(), [Duration::from_millis(250)]);
        assert_eq!(process.command.force_kill_after, Duration::from_millis(250));
    }

    #[tokio::test]
    async fn reserves_terminal_capacity_across_concurrent_creates() {
        let (terminals, _spawned) = terminals();
        let request = create_request("node");
        let results = join_all((0..17).map(|_| terminals.create(&request))).await;
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 16);
        let error = results.into_iter().find_map(Result::err).unwrap();
        assert_eq!(
            error.error_message,
            "ACP terminal/create exceeded the limit of 16 concurrent terminals."
        );
    }

    #[tokio::test]
    async fn bounds_unreleased_terminal_handles_without_invalidating_existing_ids() {
        let (terminals, mut spawned) = terminals();
        for _ in 0..64 {
            let terminal = create(&terminals, &create_request("node")).await;
            spawned.recv().await.unwrap().exit(Ok(0));
            terminals.wait_for_exit(&terminal).await.unwrap();
        }
        assert_eq!(
            terminals
                .create(&create_request("node"))
                .await
                .unwrap_err()
                .error_message,
            "ACP terminal/create exceeded the limit of 64 unreleased terminals."
        );
        for id in ["t3-term-1", "t3-term-64"] {
            assert!(terminals.read_output_snapshot("session", id).is_some());
        }
        terminals.dispose_all().await;
        assert_eq!(
            lock(&terminals.terminals).entries.len(),
            MAX_RETAINED_TERMINALS
        );
        assert!(
            terminals
                .read_output_snapshot("session", "t3-term-32")
                .is_none()
        );
    }

    #[tokio::test]
    async fn bounds_aggregate_output_retained_across_unreleased_terminals() {
        let (terminals, mut spawned) = terminals();
        let mut request = create_request("node");
        request.output_byte_limit = Some(8 * 1024 * 1024);
        for _ in 0..3 {
            let terminal = create(&terminals, &request).await;
            let mut process = spawned.recv().await.unwrap();
            process
                .stdout
                .as_ref()
                .unwrap()
                .send(vec![b'x'; 8 * 1024 * 1024])
                .unwrap();
            process.exit(Ok(0));
            terminals.wait_for_exit(&terminal).await.unwrap();
        }
        let snapshots: Vec<_> = (1..=3)
            .filter_map(|id| terminals.read_output_snapshot("session", &format!("t3-term-{id}")))
            .collect();
        let retained: usize = snapshots.iter().map(|snapshot| snapshot.output.len()).sum();
        assert_eq!(snapshots.len(), 3);
        assert!(retained <= MAX_RETAINED_OUTPUT_BYTES);
        assert!(snapshots.iter().any(|snapshot| snapshot.truncated));
    }

    #[tokio::test]
    async fn rejects_terminal_handles_from_a_different_acp_session() {
        let (terminals, mut spawned) = terminals();
        let owned = create(&terminals, &create_request("node")).await;
        spawned.recv().await.unwrap().exit(Ok(0));
        let foreign = TerminalRequest {
            session_id: "foreign-session".to_owned(),
            ..owned.clone()
        };
        assert!(terminals.output(&foreign).is_err());
        assert!(terminals.wait_for_exit(&foreign).await.is_err());
        assert!(terminals.kill(&foreign).await.is_err());
        assert!(terminals.release(&foreign).await.is_err());
        assert!(
            terminals
                .read_output_snapshot("foreign-session", &owned.terminal_id)
                .is_none()
        );
        assert!(
            terminals
                .read_output_snapshot("session", &owned.terminal_id)
                .is_some()
        );
    }

    #[tokio::test]
    async fn reports_and_logs_a_command_that_does_not_start() {
        let logged: Arc<Mutex<Vec<String>>> = Arc::default();
        let mut services = services(Arc::new(|_| async { Err("ENOENT".to_owned()) }.boxed()));
        services.log_warning = Arc::new({
            let logged = Arc::clone(&logged);
            move |message, operation, detail| {
                logged
                    .lock()
                    .unwrap()
                    .push(format!("{message}|{operation}|{detail}"));
            }
        });
        let terminals = make_acp_client_terminals(AcpClientTerminalsOptions::default(), services);
        let error = terminals.create(&create_request("nope")).await.unwrap_err();
        assert_eq!(
            error.error_message,
            "Could not start terminal command 'nope'."
        );
        assert_eq!(
            *logged.lock().unwrap(),
            [
                "ACP client terminal operation failed|terminal/create|Could not start terminal command 'nope'."
            ]
        );
    }

    #[test]
    fn rewrites_terminal_content_into_text_from_the_buffered_snapshot() {
        let notification = json!({
            "sessionId": "session",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "before" } },
                    { "type": "terminal", "terminalId": "t3-term-1" },
                    { "type": "terminal", "terminalId": "t3-term-unknown" },
                ],
            },
        });
        let resolved = resolve_embedded_terminal_content(notification, |session, terminal| {
            (session == "session" && terminal == "t3-term-1").then(|| AcpTerminalOutputSnapshot {
                output: "compiled 3 files".to_owned(),
                truncated: false,
                exit_status: None,
            })
        });
        assert_eq!(
            resolved["update"]["content"],
            json!([
                { "type": "content", "content": { "type": "text", "text": "before" } },
                { "type": "content", "content": { "type": "text", "text": "compiled 3 files" } },
                { "type": "content", "content": { "type": "text", "text": "[terminal t3-term-unknown]" } },
            ])
        );
    }

    /// `args` for the platform's own shell, run directly like any other executable.
    fn run(windows: &str, posix: &str) -> CreateTerminalRequest {
        let (command, args) = if cfg!(windows) {
            ("cmd.exe", vec!["/d", "/s", "/c", windows])
        } else {
            ("/bin/sh", vec!["-c", posix])
        };
        let mut request = create_request(command);
        request.args = Some(args.into_iter().map(str::to_owned).collect());
        request
    }

    /// Neither command ends by itself while a test runs.
    fn run_forever() -> CreateTerminalRequest {
        let (command, args) = if cfg!(windows) {
            ("ping", vec!["-n", "600", "127.0.0.1"])
        } else {
            ("sleep", vec!["600"])
        };
        let mut request = create_request(command);
        request.args = Some(args.into_iter().map(str::to_owned).collect());
        request
    }

    fn live_terminals(options: AcpClientTerminalsOptions) -> AcpClientTerminals {
        let options = AcpClientTerminalsOptions {
            default_cwd: ortres_shared::host_process::working_directory(),
            ..options
        };
        make_acp_client_terminals(options, AcpClientTerminalsServices::live())
    }

    #[tokio::test]
    async fn runs_a_real_command_and_reports_its_output_and_exit_status() {
        let terminals = live_terminals(AcpClientTerminalsOptions::default());
        let line = "echo hello from acp";
        let request = run(&format!("{line}& exit 3"), &format!("{line}; exit 3"));
        let terminal = create(&terminals, &request).await;
        assert_eq!(terminals.wait_for_exit(&terminal).await.unwrap(), exited(3));
        let output = terminals.output(&terminal).unwrap();
        assert!(output.output.contains("hello from acp"));
        assert!(!output.truncated);
        assert_eq!(output.exit_status, Some(exited(3)));
        terminals.dispose_all().await;
    }

    #[tokio::test]
    async fn gives_a_real_command_its_sessions_environment() {
        let terminals = live_terminals(AcpClientTerminalsOptions {
            environment_for_session: Some(Arc::new(|session| {
                Some(vec![(
                    "ORTRES_THREAD_ID".to_owned(),
                    Some(session.to_owned()),
                )])
            })),
            ..Default::default()
        });
        for session in ["session-a", "session-b"] {
            let mut request = run("echo %ORTRES_THREAD_ID%", "echo $ORTRES_THREAD_ID");
            request.session_id = session.to_owned();
            let terminal = create(&terminals, &request).await;
            terminals.wait_for_exit(&terminal).await.unwrap();
            assert_eq!(terminals.output(&terminal).unwrap().output.trim(), session);
        }
        terminals.dispose_all().await;
    }

    #[tokio::test]
    async fn runs_devin_shell_source_with_arguments_pipes_and_session_variables() {
        let services = AcpClientTerminalsServices::live();
        let environment: HashMap<String, String> = (services.environment)()
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let has_posix_shell = !cfg!(windows)
            || (services.resolve_executable)("git", "win32", &environment)
                .and_then(|git| git_for_windows_bash(&git, None))
                .is_some();
        if !has_posix_shell {
            return;
        }
        let terminals = live_terminals(AcpClientTerminalsOptions {
            shell_commands: true,
            environment_for_session: Some(Arc::new(|_| {
                Some(vec![(
                    "T3_ACP_MCP_NODE".to_owned(),
                    Some("mailbox-probe".to_owned()),
                )])
            })),
            ..Default::default()
        });
        let request = create_request(r#"printf "%s\n" "$T3_ACP_MCP_NODE" | tr a-z A-Z"#);
        let terminal = create(&terminals, &request).await;
        assert_eq!(terminals.wait_for_exit(&terminal).await.unwrap(), exited(0));
        let output = terminals.output(&terminal).unwrap();
        assert_eq!(output.output.trim(), "MAILBOX-PROBE");
        terminals.dispose_all().await;
    }

    #[tokio::test]
    async fn kills_a_real_long_running_command() {
        let terminals = live_terminals(AcpClientTerminalsOptions::default());
        let terminal = create(&terminals, &run_forever()).await;
        terminals.kill(&terminal).await.unwrap();
        let exit = terminals.wait_for_exit(&terminal).await.unwrap();
        assert_ne!(exit.exit_code, Some(0));
        // Windows has no signals: a killed process only reports an exit code.
        let signal = (!cfg!(windows)).then(|| "SIGTERM".to_owned());
        assert_eq!(exit.signal, signal);
        terminals.release(&terminal).await.unwrap();
        assert!(terminals.output(&terminal).is_err());
        assert!(
            terminals
                .read_output_snapshot("session", &terminal.terminal_id)
                .is_some()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn force_kills_commands_that_ignore_sigterm_and_resolves_wait_for_exit() {
        let terminals = live_terminals(AcpClientTerminalsOptions {
            force_kill_after: Some(Duration::from_millis(50)),
            ..Default::default()
        });
        let request = run("", "trap '' TERM; echo ready; while :; do sleep 1; done");
        let terminal = create(&terminals, &request).await;
        while !terminals
            .output(&terminal)
            .unwrap()
            .output
            .contains("ready")
        {
            tokio::task::yield_now().await;
        }
        terminals.kill(&terminal).await.unwrap();
        assert_eq!(
            terminals.wait_for_exit(&terminal).await.unwrap(),
            TerminalExitStatus {
                exit_code: None,
                signal: Some("SIGKILL".to_owned())
            }
        );
    }

    #[tokio::test]
    async fn reserves_capacity_across_concurrent_creates_of_real_processes() {
        let terminals = live_terminals(AcpClientTerminalsOptions::default());
        let request = run_forever();
        let results = join_all((0..17).map(|_| terminals.create(&request))).await;
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 16);
        terminals.dispose_all().await;
    }

    #[tokio::test]
    async fn waits_for_the_deadline_before_force_killing_a_sigterm_ignoring_terminal() {
        for (force_kill_after, deadline) in [
            (None, Duration::from_secs(5)),
            (Some(Duration::from_millis(250)), Duration::from_millis(250)),
        ] {
            // The process only exits when the spawner escalates, which `escalate` stands for.
            let (escalate, escalated) = watch::channel(false);
            let (asked, mut deadlines) = mpsc::unbounded_channel();
            let spawner: AcpTerminalSpawner = Arc::new(move |_| {
                let wait = {
                    let escalated = escalated.clone();
                    move || {
                        let mut escalated = escalated.clone();
                        async move {
                            let _ = escalated.wait_for(|escalated| *escalated).await;
                        }
                    }
                };
                let (exit, killed, disposed) = (wait.clone(), wait.clone(), wait);
                let asked = asked.clone();
                let child = AcpTerminalChild {
                    stdout: futures::stream::empty().boxed(),
                    stderr: futures::stream::empty().boxed(),
                    exit_code: exit().map(|()| Ok(137)).boxed(),
                    kill: Arc::new(move |deadline| {
                        let _ = asked.send(deadline);
                        killed().boxed()
                    }),
                    dispose: Arc::new(move || disposed().boxed()),
                };
                async move { Ok(child) }.boxed()
            });
            let terminals = make_acp_client_terminals(
                AcpClientTerminalsOptions {
                    force_kill_after,
                    ..Default::default()
                },
                services(spawner),
            );
            let terminal = create(&terminals, &create_request("ignores-SIGTERM")).await;
            let killing = tokio::spawn({
                let (terminals, terminal) = (terminals.clone(), terminal.clone());
                async move { terminals.kill(&terminal).await }
            });
            let waiting = tokio::spawn({
                let (terminals, terminal) = (terminals.clone(), terminal.clone());
                async move { terminals.wait_for_exit(&terminal).await }
            });
            assert_eq!(deadlines.recv().await, Some(deadline));
            assert!(!killing.is_finished());
            assert!(!waiting.is_finished());
            escalate.send_replace(true);
            killing.await.unwrap().unwrap();
            assert_eq!(waiting.await.unwrap().unwrap(), exited(137));
        }
    }
}

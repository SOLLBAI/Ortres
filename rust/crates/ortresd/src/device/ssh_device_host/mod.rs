#![allow(dead_code)]
// The service fields mirror the TS callbacks one to one.
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/device/SshDeviceHost.ts` lines 1–497: errors, the host bootstrap, the
//! probe and one connection attempt. Reconnecting and the `DeviceHost` itself are in `unhealthy`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use ortres_shared::js_text::js_trim;
use ortres_shared::net::NetService;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use tokio::task::JoinSet;

use crate::device::device_host::{
    AgentDeviceEndpoint, DeviceHostAgentReady, DeviceHostError, DeviceHostReady, DeviceHubEndpoint,
};
use crate::device::device_hub_operations::make_device_hub_operations;
use crate::device::local_device_host::not_null;
use crate::device::local_device_host::scope::{
    Action, DeviceClock, HttpClientFn, PhaseCallback, ReleaseAgentDeviceSession, WaitForHttpReady,
    agent_ready, device_operations, is_available, lock, release_session, run_value,
};
use crate::device::ssh_device_script::{
    REMOTE_DEVICE_ENVIRONMENT, RemoteDeviceScriptMode, quote_remote_arg, remote_device_script,
};
use crate::forge::ssh::command::{
    DesktopSshEnvironmentTarget, RunSshCommandError, RunSshCommandOptions, SpawnCommandFn,
    SpawnStdin, SpawnedOutput, SshCommandResult, base_ssh_args, resolve_ssh_command,
    run_ssh_command,
};
use crate::process::node_child_process_spawner::{NodeChildProcessSpawner, StdioOption};
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

pub mod unhealthy;

pub const UNHEALTHY_PROBE_LIMIT: u32 = 3;

/// `SshDeviceHostConfig` (`@ortres/contracts`), which has no generated Rust type.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshDeviceHostConfig {
    pub id: String,
    pub label: String,
    pub target: String,
    #[serde(default, deserialize_with = "not_null")]
    pub identity_file: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    pub port: Option<u16>,
}

/// The host bootstrap failed on a host identified as Windows.
#[derive(Debug, Clone, PartialEq)]
pub struct SshWindowsHostError {
    pub cause: Value,
}

impl SshWindowsHostError {
    pub fn message(&self) -> &'static str {
        "Connected over SSH, but this host runs Windows, and SSH device hosts currently need macOS or Linux. To use this machine's devices, run Ortres on it and connect to that environment."
    }

    /// The error as the `cause` of a `DeviceHostError`.
    pub fn to_value(&self) -> Value {
        json!({
            "_tag": "SshWindowsHostError",
            "message": self.message(),
            "cause": self.cause,
        })
    }
}

pub fn is_ssh_windows_host_error(error: &Value) -> bool {
    has_tag(error, "SshWindowsHostError")
}

/// `SshConnectError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshConnectReason {
    HostKeyUnknown,
    HostKeyChanged,
    Auth,
    Resolve,
    Connect,
}

impl SshConnectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HostKeyUnknown => "host_key_unknown",
            Self::HostKeyChanged => "host_key_changed",
            Self::Auth => "auth",
            Self::Resolve => "resolve",
            Self::Connect => "connect",
        }
    }
}

/// ssh itself refused the connection before the host bootstrap ran.
#[derive(Debug, Clone, PartialEq)]
pub struct SshConnectError {
    pub reason: SshConnectReason,
    pub target: String,
    /// The ssh diagnostic line that identified the reason.
    pub detail: String,
    pub cause: Value,
}

impl SshConnectError {
    pub fn message(&self) -> String {
        let here = "the machine running this Ortres server";
        let target = &self.target;
        let detail = self.detail.strip_suffix('.').unwrap_or(&self.detail);
        match self.reason {
            SshConnectReason::HostKeyUnknown => format!(
                "SSH encountered an untrusted host key while connecting to {target} from {here}. Connect once with ssh from there to identify the host and verify its key before accepting it."
            ),
            SshConnectReason::HostKeyChanged => format!(
                "SSH encountered a changed host key while connecting to {target} from {here}. Connect once with ssh from there to identify the affected host. If the change is expected, remove that host's old key with `ssh-keygen -R`, then verify and accept its new key."
            ),
            SshConnectReason::Auth => format!(
                "SSH login failed while connecting to {target}: {detail}. SSH from {here} must log in without a prompt."
            ),
            SshConnectReason::Resolve => {
                format!("Could not resolve the host name {target} from {here}: {detail}.")
            }
            SshConnectReason::Connect => format!(
                "Could not reach {target} from {here}: {detail}. Check that the host is on, its SSH server is running, and the address and port are right."
            ),
        }
    }

    /// The error as the `cause` of a `DeviceHostError`.
    pub fn to_value(&self) -> Value {
        json!({
            "_tag": "SshConnectError",
            "message": self.message(),
            "reason": self.reason.as_str(),
            "target": self.target,
            "detail": self.detail,
            "cause": self.cause,
        })
    }
}

pub fn is_ssh_connect_error(error: &Value) -> bool {
    has_tag(error, "SshConnectError")
}

fn is_ssh_command_error(error: &Value) -> bool {
    has_tag(error, "SshCommandError")
}

fn has_tag(error: &Value, tag: &str) -> bool {
    error.get("_tag").and_then(Value::as_str) == Some(tag)
}

fn ssh_error_value(error: &RunSshCommandError) -> Value {
    match error {
        RunSshCommandError::Command(error) => {
            let mut value = json!({
                "_tag": "SshCommandError",
                "message": error.message,
                "command": error.command,
                // Exit codes are whole numbers; `f64` would print them as `255.0`.
                "exitCode": error.exit_code.map(|code| code as i64),
                "stderr": error.stderr,
            });
            if let Some(stdout) = &error.stdout {
                value["stdout"] = json!(stdout);
            }
            if let Some(cause) = &error.cause {
                value["cause"] = cause.clone();
            }
            value
        }
        RunSshCommandError::InvalidTarget(error) => {
            json!({ "_tag": "SshInvalidTargetError", "message": error.message })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceToolVersion {
    required_version: String,
    installed_versions: Vec<String>,
    running_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeviceToolVersions {
    hub: DeviceToolVersion,
    agent: DeviceToolVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DevicePlatformAvailability {
    platform: crate::device::eas_device_host::DevicePlatform,
    available: bool,
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Probe {
    #[serde(rename = "nodePath")]
    _node_path: String,
    #[serde(default, deserialize_with = "not_null")]
    tools: Option<DeviceToolVersions>,
    platforms: Vec<DevicePlatformAvailability>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Helpers {
    serve_sim_ax_settings: Option<String>,
    serve_sim_cli: Option<String>,
}

/// No `Debug`: it holds the hub's and the daemon's tokens.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    node_path: String,
    #[serde(default, deserialize_with = "not_null")]
    tools: Option<DeviceToolVersions>,
    platforms: Vec<DevicePlatformAvailability>,
    hub_port: i64,
    hub_token: String,
    #[serde(default, deserialize_with = "not_null")]
    daemon_port: Option<i64>,
    #[serde(default, deserialize_with = "not_null")]
    token: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    entry_path: Option<String>,
    helpers: Helpers,
}

pub(crate) fn target_for(config: &SshDeviceHostConfig) -> DesktopSshEnvironmentTarget {
    DesktopSshEnvironmentTarget {
        alias: config.target.clone(),
        hostname: config.target.clone(),
        username: None,
        port: config.port.map(i64::from),
    }
}

pub(crate) fn identity_args(config: &SshDeviceHostConfig) -> Vec<String> {
    match config.identity_file.as_deref() {
        Some(file) if !file.is_empty() => vec!["-i".to_string(), file.to_string()],
        _ => Vec::new(),
    }
}

fn command_args(script: &str) -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        quote_remote_arg(&format!("{REMOTE_DEVICE_ENVIRONMENT}{script}")),
    ]
}

/// What the ssh commands take from their environment.
#[derive(Clone)]
pub struct SshServices {
    pub platform: String,
    /// `ServerConfig.environmentIdPath`.
    pub environment_id_path: PathBuf,
    /// `ServerConfig.stateDir`.
    pub state_dir: String,
    /// Commands and forwards both run over it; `forward_spawner` is the real one.
    pub spawner: Arc<dyn ChildProcessSpawner>,
}

/// The forward's stdin must be a pipe: its remote `cat` lives as long as the write end.
pub fn forward_spawner() -> NodeChildProcessSpawner {
    NodeChildProcessSpawner {
        stdin: StdioOption::Pipe,
        stderr: StdioOption::Pipe,
    }
}

fn describe_failure(cause: &Value) -> String {
    match cause.get("message").and_then(Value::as_str) {
        Some(message) => message.to_string(),
        None => cause.to_string(),
    }
}

async fn collect(
    mut output: futures::stream::BoxStream<'static, Result<Vec<u8>, Value>>,
) -> Result<String, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = output.next().await {
        bytes.extend(chunk.map_err(|cause| describe_failure(&cause))?);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The spawner `runSshCommand` takes, over a `ChildProcessSpawner`.
pub(crate) fn spawn_command(spawner: &Arc<dyn ChildProcessSpawner>) -> SpawnCommandFn {
    let spawner = Arc::clone(spawner);
    Arc::new(move |command, args, options| {
        let spawner = Arc::clone(&spawner);
        Box::pin(async move {
            let input = match options.stdin {
                None => Vec::new(),
                Some(SpawnStdin::Text(text)) => text.into_bytes(),
                Some(SpawnStdin::File(path)) => {
                    std::fs::read(path).map_err(|error| error.to_string())?
                }
            };
            let env = options
                .env
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?)))
                .collect();
            let child = spawner
                .spawn(command, args, None, Some(env), true, false, 1_000)
                .await
                .map_err(|cause| describe_failure(&cause))?;
            // A shell that rejects the command closes stdin early; its exit code tells why.
            let (_, stdout, stderr) = tokio::join!(
                child.write_stdin(input),
                collect(child.stdout()),
                collect(child.stderr())
            );
            let exit_code = child
                .exit_code()
                .await
                .map_err(|cause| describe_failure(&cause))?;
            Ok(SpawnedOutput {
                stdout: stdout?,
                stderr: stderr?,
                exit_code: i64::from(exit_code),
            })
        })
    })
}

async fn ssh_command(
    services: &SshServices,
    config: &SshDeviceHostConfig,
    options: RunSshCommandOptions,
) -> Result<SshCommandResult, RunSshCommandError> {
    let options = RunSshCommandOptions {
        pre_host_args: Some(identity_args(config)),
        ..options
    };
    run_ssh_command(
        &spawn_command(&services.spawner),
        &services.platform,
        &target_for(config),
        &options,
    )
    .await
}

async fn bootstrap(
    services: &SshServices,
    config: &SshDeviceHostConfig,
    owner: &str,
    mode: RemoteDeviceScriptMode,
) -> Result<SshCommandResult, DeviceHostError> {
    let starts = matches!(
        mode,
        RemoteDeviceScriptMode::Start | RemoteDeviceScriptMode::AgentStart
    );
    let options = RunSshCommandOptions {
        remote_command_args: Some(command_args(
            r#"command -v node >/dev/null 2>&1 || { echo "Node is missing from the non-interactive SSH PATH" >&2; exit 1; }; exec node"#,
        )),
        stdin: Some(remote_device_script(owner, mode)),
        timeout_ms: Some(if starts { 1_300_000 } else { 45_000 }),
        ..RunSshCommandOptions::default()
    };
    ssh_command(services, config, options)
        .await
        .map_err(|error| device_host_error(config, mode.as_str(), ssh_error_value(&error)))
}

fn device_host_error(config: &SshDeviceHostConfig, step: &str, cause: Value) -> DeviceHostError {
    DeviceHostError {
        host_id: config.id.clone(),
        step: step.to_string(),
        cause,
    }
}

/// ssh exits 255 for its own failures; the remote bootstrap never does.
const SSH_CONNECT_FAILURES: [(SshConnectReason, &str); 5] = [
    (
        SshConnectReason::HostKeyChanged,
        r"REMOTE HOST IDENTIFICATION HAS CHANGED",
    ),
    (
        SshConnectReason::HostKeyUnknown,
        r"^Host key verification failed\.$",
    ),
    (
        SshConnectReason::Auth,
        r"^\S+: (?:Permission denied \(|No supported authentication methods)|: Too many authentication failures$",
    ),
    (
        SshConnectReason::Resolve,
        r"^ssh: Could not resolve hostname ",
    ),
    (SshConnectReason::Connect, r"^ssh: connect to host "),
];

fn is_match(pattern: &str, text: &str) -> bool {
    regex::Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(text))
}

fn explain_ssh_connect_failure(
    config: &SshDeviceHostConfig,
    error: DeviceHostError,
) -> DeviceHostError {
    if !is_ssh_command_error(&error.cause) || error.cause["exitCode"].as_i64() != Some(255) {
        return error;
    }
    let stderr = error.cause["stderr"].as_str().unwrap_or_default();
    let lines: Vec<&str> = stderr.split('\n').map(js_trim).collect();
    let failure = SSH_CONNECT_FAILURES.iter().find_map(|(reason, pattern)| {
        let detail = lines.iter().find(|line| is_match(pattern, line))?;
        Some((*reason, (*detail).to_string()))
    });
    let Some((reason, detail)) = failure else {
        return error;
    };
    let explained = SshConnectError {
        reason,
        target: config.target.clone(),
        detail,
        cause: error.cause,
    };
    device_host_error(config, &error.step, explained.to_value())
}

/// cmd expands only %OS% and PowerShell only $env:OS; POSIX shells expand neither to Windows_NT.
async fn explain_windows_host(
    services: &SshServices,
    config: &SshDeviceHostConfig,
    error: DeviceHostError,
) -> DeviceHostError {
    // Windows ssh.exe preserves full remote exit statuses such as 9009.
    let from_remote_shell = is_ssh_command_error(&error.cause)
        && error.cause["exitCode"]
            .as_i64()
            .is_some_and(|code| (1..=254).contains(&code) || code == 9009);
    if !from_remote_shell {
        return error;
    }
    let ask = |command: &[&str]| {
        let options = RunSshCommandOptions {
            remote_command_args: Some(command.iter().map(|part| (*part).to_string()).collect()),
            timeout_ms: Some(15_000),
            ..RunSshCommandOptions::default()
        };
        async move {
            let answer = ssh_command(services, config, options).await;
            answer.map(|answer| answer.stdout).unwrap_or_default()
        }
    };
    let shell = ask(&["echo %OS% $env:OS"]).await;
    let mut windows = is_match(r"(?:^|\s)Windows_NT(?:\s|$)", &shell);
    if !windows {
        // Git Bash does not expand Windows shell variables, but its Node still reports win32.
        windows = js_trim(&ask(&["node", "-p", "process.platform"]).await) == "win32";
    }
    if !windows {
        return error;
    }
    let explained = SshWindowsHostError { cause: error.cause };
    device_host_error(config, &error.step, explained.to_value())
}

fn owner_for(services: &SshServices, host_id: &str) -> String {
    let environment_id = std::fs::read_to_string(&services.environment_id_path)
        .unwrap_or_else(|_| services.state_dir.clone());
    let digest = Sha256::digest(format!(
        "{environment_id}\0{}\0{host_id}",
        services.state_dir
    ));
    hex::encode(digest).chars().take(24).collect()
}

/// Returns the host's `DeviceHostSummary`.
pub async fn probe(
    services: &SshServices,
    config: &SshDeviceHostConfig,
    owner: Option<&str>,
) -> Result<Value, DeviceHostError> {
    let owner = owner.map_or_else(|| owner_for(services, &config.id), str::to_string);
    let result = match bootstrap(services, config, &owner, RemoteDeviceScriptMode::Probe).await {
        Ok(result) => result,
        Err(error) => {
            let error = explain_ssh_connect_failure(config, error);
            return Err(explain_windows_host(services, config, error).await);
        }
    };
    let value: Probe = serde_json::from_str(js_trim(&result.stdout)).map_err(|error| {
        device_host_error(
            config,
            "reading probe result",
            json!({ "message": error.to_string() }),
        )
    })?;
    let installed = |select: fn(&DeviceToolVersions) -> &DeviceToolVersion| {
        value
            .tools
            .as_ref()
            .map(select)
            .is_some_and(|tool| tool.installed_versions.contains(&tool.required_version))
    };
    let mut summary = summary_fields(config);
    if let Some(tools) = &value.tools {
        summary.insert("tools".to_string(), json!(tools));
    }
    summary.insert(
        "hubInstalled".to_string(),
        json!(installed(|tools| &tools.hub)),
    );
    summary.insert(
        "agentDeviceInstalled".to_string(),
        json!(installed(|tools| &tools.agent)),
    );
    summary.insert("platforms".to_string(), json!(value.platforms));
    Ok(Value::Object(summary))
}

fn summary_fields(config: &SshDeviceHostConfig) -> Map<String, Value> {
    let mut summary = Map::new();
    summary.insert("id".to_string(), json!(config.id));
    summary.insert("label".to_string(), json!(config.label));
    summary.insert("kind".to_string(), json!("ssh"));
    summary
}

/// `onReady`: configures agent access once a connection has an agent daemon.
pub type OnReady =
    Arc<dyn Fn(DeviceHostAgentReady) -> Action<Result<(), DeviceHostError>> + Send + Sync>;

/// What `make` takes from its environment.
pub struct SshDeviceHostOptions {
    pub services: SshServices,
    pub http: HttpClientFn,
    pub wait_for_http_ready: WaitForHttpReady,
    pub release_agent_device_session: ReleaseAgentDeviceSession,
    pub clock: Arc<dyn DeviceClock>,
    pub on_ready: OnReady,
    /// `onStatus`: "starting", "ready" or "failed", with a detail.
    pub on_status: PhaseCallback,
}

/// A ready host and, once its tools started, its agent daemon.
#[derive(Clone)]
struct Ready {
    host: DeviceHostReady,
    agent_device: Option<AgentDeviceEndpoint>,
}

/// `connectionScope`: dropping it ends the forward.
struct Connection {
    _forward: Arc<dyn ChildProcessHandle>,
    _stderr: JoinSet<()>,
}

struct State {
    stopped: bool,
    activated: bool,
    wants_agent: bool,
    ready: Option<Ready>,
    connection: Option<Connection>,
    /// Which connection is the current one. It outlives a closed connection while its
    /// supervisor reconnects.
    connection_id: Option<u64>,
    last_connection_id: u64,
    summary: Map<String, Value>,
}

/// The `make` closure.
struct SshDeviceHost {
    config: SshDeviceHostConfig,
    options: SshDeviceHostOptions,
    owner: String,
    lock: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<State>,
}

impl SshDeviceHost {
    fn new(config: SshDeviceHostConfig, options: SshDeviceHostOptions) -> Arc<Self> {
        let mut summary = summary_fields(&config);
        summary.insert("hubInstalled".to_string(), json!(false));
        summary.insert("agentDeviceInstalled".to_string(), json!(false));
        summary.insert("platforms".to_string(), json!([]));
        Arc::new(Self {
            owner: owner_for(&options.services, &config.id),
            config,
            options,
            lock: Arc::default(),
            state: Mutex::new(State {
                stopped: false,
                activated: false,
                wants_agent: false,
                ready: None,
                connection: None,
                connection_id: None,
                last_connection_id: 0,
                summary,
            }),
        })
    }

    fn error(&self, step: &str, cause: Value) -> DeviceHostError {
        device_host_error(&self.config, step, cause)
    }

    async fn bootstrap(
        &self,
        mode: RemoteDeviceScriptMode,
    ) -> Result<SshCommandResult, DeviceHostError> {
        bootstrap(&self.options.services, &self.config, &self.owner, mode).await
    }

    async fn probe(&self) -> Result<Value, DeviceHostError> {
        probe(&self.options.services, &self.config, Some(&self.owner)).await
    }

    async fn run(
        &self,
        command: String,
        args: Vec<String>,
        options: Option<Value>,
    ) -> (i32, String, String) {
        let command = std::iter::once(&command)
            .chain(&args)
            .map(|part| quote_remote_arg(part))
            .collect::<Vec<_>>()
            .join(" ");
        let option = |name: &str| options.as_ref().and_then(|options| options.get(name));
        let options = RunSshCommandOptions {
            // Match the hub cwd so relative executables and PATH entries resolve identically.
            remote_command_args: Some(command_args(&format!(
                r#"cd "$HOME/.t3/device/hosts/{}" && exec {command}"#,
                self.owner
            ))),
            keep_error_output_tail: Some(true),
            stdin: option("stdin").and_then(Value::as_str).map(str::to_string),
            timeout_ms: option("timeoutMs").and_then(Value::as_u64),
            ..RunSshCommandOptions::default()
        };
        match ssh_command(&self.options.services, &self.config, options).await {
            Ok(result) => (0, result.stdout, result.stderr),
            Err(RunSshCommandError::Command(error)) => (
                error.exit_code.map_or(127, |code| code as i32),
                error.stdout.unwrap_or_default(),
                error.message,
            ),
            Err(RunSshCommandError::InvalidTarget(error)) => (127, String::new(), error.message),
        }
    }

    async fn platform_availability(&self, platform: &str) -> Value {
        let Ok(value) = self.probe().await else {
            return json!({
                "platform": platform,
                "available": false,
                "reason": "Cannot reach device host. Test its SSH connection in Settings.",
            });
        };
        let platforms = value["platforms"].clone();
        let found = find_platform(&platforms, platform).cloned();
        lock(&self.state)
            .summary
            .insert("platforms".to_string(), platforms);
        found.unwrap_or(Value::Null)
    }

    fn devices(
        self: &Arc<Self>,
        origin: String,
        token: String,
    ) -> crate::device::device_host::DeviceOperations {
        let (runner, prober) = (Arc::clone(self), Arc::clone(self));
        device_operations(make_device_hub_operations(
            self.config.id.clone(),
            origin,
            Some(token),
            Arc::clone(&self.options.http),
            Arc::new(
                move |command: &str, args: &[String], options: Option<&Value>| {
                    let host = Arc::clone(&runner);
                    let (command, args) = (command.to_string(), args.to_vec());
                    let options = options.cloned();
                    Box::pin(async move { Ok(host.run(command, args, options).await) })
                },
            ),
            // Keep probing negative reports so tooling installed after connecting is still found.
            Arc::new(move |platform: &str| {
                let host = Arc::clone(&prober);
                let platform = platform.to_string();
                Box::pin(async move {
                    let known = lock(&host.state)
                        .summary
                        .get("platforms")
                        .and_then(|platforms| find_platform(platforms, &platform))
                        .is_some_and(is_available);
                    known || is_available(&host.platform_availability(&platform).await)
                })
            }),
        ))
    }

    fn forward_args(&self, hub: (u16, i64), daemon: Option<(u16, i64)>) -> Vec<String> {
        let forward = |(local, remote): (u16, i64)| format!("127.0.0.1:{local}:127.0.0.1:{remote}");
        let mut args = base_ssh_args(&target_for(&self.config), Some("yes"));
        args.extend(identity_args(&self.config));
        for option in [
            "ExitOnForwardFailure=yes",
            // Multiplexed clients exit after handing forwards to the master; own this connection.
            "ControlMaster=no",
            "ControlPath=none",
            "ControlPersist=no",
            "ServerAliveInterval=10",
            "ServerAliveCountMax=3",
        ] {
            args.extend(["-o".to_string(), option.to_string()]);
        }
        args.extend(["-T".to_string(), "-L".to_string(), forward(hub)]);
        if let Some(daemon) = daemon {
            args.extend(["-L".to_string(), forward(daemon)]);
        }
        args.push(self.config.target.clone());
        // The server holds the only write end of this stdin, so when it exits for any reason the
        // remote `cat` sees EOF and ssh exits once its forwarded connections close, instead of
        // being orphaned.
        args.extend([
            "sh".to_string(),
            "-c".to_string(),
            quote_remote_arg("exec cat >/dev/null"),
        ]);
        args
    }

    async fn reserve_port(&self, step: &str) -> Result<u16, DeviceHostError> {
        NetService::new()
            .reserve_loopback_port(Some("127.0.0.1"))
            .await
            .map_err(|error| self.error(step, json!({ "message": error.to_string() })))
    }

    /// Leaves its connection in the state when it fails or is dropped; `connect` closes it.
    async fn connect_once(self: &Arc<Self>) -> Result<Ready, DeviceHostError> {
        let wants_agent = {
            let mut state = lock(&self.state);
            state.activated = true;
            state.wants_agent
        };
        let result = self
            .bootstrap(if wants_agent {
                RemoteDeviceScriptMode::AgentStart
            } else {
                RemoteDeviceScriptMode::Start
            })
            .await?;
        (self.options.on_status)("starting", None).await;
        let remote: Started = serde_json::from_str(js_trim(&result.stdout)).map_err(|error| {
            self.error(
                "reading host endpoints",
                json!({ "message": error.to_string() }),
            )
        })?;
        {
            let summary = &mut lock(&self.state).summary;
            summary.insert("platforms".to_string(), json!(remote.platforms));
            match &remote.tools {
                Some(tools) => summary.insert("tools".to_string(), json!(tools)),
                None => summary.shift_remove("tools"),
            };
            summary.insert("hubInstalled".to_string(), json!(true));
            if wants_agent {
                summary.insert("agentDeviceInstalled".to_string(), json!(true));
            }
        }
        let hub_port = self.reserve_port("reserving hub port").await?;
        let daemon_port = self.reserve_port("reserving daemon port").await?;
        let connection_id = {
            let mut state = lock(&self.state);
            state.last_connection_id += 1;
            state.connection_id = Some(state.last_connection_id);
            state.last_connection_id
        };
        let services = &self.options.services;
        let forward = services
            .spawner
            .spawn(
                resolve_ssh_command(&services.platform),
                self.forward_args(
                    (hub_port, remote.hub_port),
                    remote.daemon_port.map(|remote| (daemon_port, remote)),
                ),
                None,
                None,
                false,
                false,
                // TS sets no `forceKillAfter`.
                u64::MAX,
            )
            .await
            .map_err(|cause| self.error("forwarding ports", cause))?;
        let exited = forward.exit_code();
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut stderr_reader = JoinSet::new();
        stderr_reader.spawn(keep_tail(forward.stderr(), Arc::clone(&stderr)));
        lock(&self.state).connection = Some(Connection {
            _forward: forward,
            _stderr: stderr_reader,
        });
        let hub_origin = format!("http://127.0.0.1:{hub_port}");
        let runner = Arc::clone(self);
        let agent_device = match (remote.daemon_port, remote.token, remote.entry_path) {
            (Some(_), Some(token), Some(entry_path)) => Some(AgentDeviceEndpoint {
                base_url: format!("http://127.0.0.1:{daemon_port}"),
                token,
                entry_path,
            }),
            _ => None,
        };
        let next = Ready {
            host: DeviceHostReady {
                node_path: remote.node_path,
                release_agent_session: None,
                // The forward and the remote hub both require the hub's token.
                hub: DeviceHubEndpoint {
                    origin: hub_origin.clone(),
                    token: Some(remote.hub_token.clone()),
                },
                devices: self.devices(hub_origin.clone(), remote.hub_token),
                run: Arc::new(move |command, args, options| {
                    let host = Arc::clone(&runner);
                    Box::pin(async move { Ok(run_value(host.run(command, args, options).await)) })
                }),
                helpers: json!(remote.helpers),
                upstream: None,
            },
            agent_device,
        };
        let daemon = next
            .agent_device
            .as_ref()
            .map(|agent| (agent.base_url.clone(), "/health"));
        for (base_url, route) in std::iter::once((hub_origin, "/readyz")).chain(daemon) {
            (self.options.wait_for_http_ready)(base_url, route, 15_000)
                .await
                .map_err(|_| {
                    let stderr = lock(&stderr).clone();
                    let message = if stderr.is_empty() {
                        "Forwarded endpoint did not answer.".to_string()
                    } else {
                        stderr
                    };
                    self.error("waiting for SSH forward", json!({ "message": message }))
                })?;
        }
        if let Some(agent_device) = &next.agent_device {
            (self.options.on_ready)(agent_ready(next.host.clone(), agent_device.clone())).await?;
        }
        let mut published = next.clone();
        published.host.release_agent_session = next.agent_device.clone().map(|agent_device| {
            release_session(&self.options.release_agent_device_session, agent_device)
        });
        lock(&self.state).ready = Some(published);
        (self.options.on_status)("ready", None).await;
        let exited = Box::pin(async move {
            let _ = exited.await;
        });
        tokio::spawn(Arc::clone(self).supervise(connection_id, exited, next.clone()));
        Ok(next)
    }
}

fn find_platform<'a>(platforms: &'a Value, platform: &str) -> Option<&'a Value> {
    platforms
        .as_array()?
        .iter()
        .find(|entry| entry["platform"].as_str() == Some(platform))
}

/// Keeps the last 2000 characters of `output`.
async fn keep_tail(
    mut output: futures::stream::BoxStream<'static, Result<Vec<u8>, Value>>,
    tail: Arc<Mutex<String>>,
) {
    while let Some(Ok(chunk)) = output.next().await {
        let mut tail = lock(&tail);
        tail.push_str(&String::from_utf8_lossy(&chunk));
        let excess = tail.chars().count().saturating_sub(2_000);
        if excess > 0 {
            *tail = tail.chars().skip(excess).collect();
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

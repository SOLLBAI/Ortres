#![allow(dead_code)]
// The service fields mirror the TS callbacks one to one.
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/device/LocalDeviceHost.ts` lines 451–1018, with the start of `make`
//! that part 1 leaves out: the hub, the agent daemon and the `DeviceHost` itself.
//!
//! `make` has no finalizer in Rust: whoever makes the host calls its `stop`.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::net::NetService;
use ortres_shared::node_runtime::{HostProcess, NodeRuntimeFeature, resolve_node_executable};
use ortres_shared::shell::resolve_command_path_on;
use ortres_shared::windows_system::windows_powershell_path;
use ortres_store::initialize_v2_database::is_process_alive;
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::{
    AgentDeviceDaemonFile, AndroidSdk, DAEMON_POLL_MS, DAEMON_READY_TIMEOUT_MS, EmulatorHelp,
    HUB_READY_TIMEOUT_MS, HUB_RESTART_MAX_DELAY_MS, HUB_RESTART_STABLE_UPTIME_MS,
    HUB_TOKEN_PATTERN, HubChild, HubChildRef, HubProcess, HubStateFile, RunningHost, SdkFileSystem,
    android_sdk, decode_agent_device_failure, decode_daemon_file, decode_hub_state_file,
    device_host_environment, encode_hub_state_file, hub_environment, hub_platform_arguments, join,
    platform_reason,
};
use crate::device::agent_device_target::{
    AgentDaemonEndpoint, release_agent_device_session as post_agent_close,
};
use crate::device::device_host::{
    AgentDeviceEndpoint, AgentDeviceStartError, DeviceHost, DeviceHostAgentReady, DeviceHostError,
    DeviceHostReady, DeviceHostTimeoutError, DeviceHubEndpoint, DeviceOperations, HostDevice,
};
use crate::device::device_hub_node_args::device_hub_node_args;
use crate::device::device_hub_operations::{
    self as hub_operations, DeviceBootError, DeviceOperationError, HttpClientRequest,
    HttpClientResponse, make_device_hub_operations,
};
use crate::device::device_tool_maintenance::{RunProcessFn, prune_local_device_tools};
use crate::device::device_tool_prune;
use crate::device::device_toolchain::{
    AGENT_DEVICE_VERSION, DEVICE_HUB_VERSION, DeviceToolPaths, DeviceToolchainInstallError,
    agent_device_state_dir, device_tool_versions, ensure_agent_device, ensure_device_hub,
    installed_agent_device_entry, is_agent_device_installed, is_device_hub_installed, output_value,
    run_error_value,
};
use crate::device::eas_device_host::DevicePlatform;
use crate::process_runner::{ChildProcessSpawner, ProcessRunInput, ProcessRunner};

pub const LOCAL_DEVICE_HOST_ID: &str = "local";
pub const LOCAL_DEVICE_HOST_LABEL: &str = "This machine";

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub(crate) type Action<T> = Pin<Box<dyn Future<Output = T> + Send>>;
pub(crate) type PhaseCallback = Arc<dyn Fn(&str, Option<&str>) -> Action<()> + Send + Sync>;
type HubError = Arc<dyn std::error::Error + Send + Sync>;

/// The `HttpClient` the host, its hub operations and its health checks share.
pub type HttpClientFn =
    Arc<dyn Fn(HttpClientRequest) -> Action<Result<HttpClientResponse, HubError>> + Send + Sync>;

/// `waitForHttpReady`: (base URL, path, timeout in ms).
pub type WaitForHttpReady =
    Arc<dyn Fn(String, &'static str, u64) -> Action<Result<(), Value>> + Send + Sync>;

/// `releaseAgentDeviceSession`: (daemon, session).
pub type ReleaseAgentDeviceSession =
    Arc<dyn Fn(AgentDeviceEndpoint, String) -> Action<Result<(), BoxError>> + Send + Sync>;

/// The parts of Effect's `Clock` the device hosts use.
pub trait DeviceClock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;
}

pub struct SystemClock;

impl DeviceClock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
            .unwrap_or(0)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

pub fn wait_for_http_ready() -> WaitForHttpReady {
    Arc::new(|base_url, path, timeout_ms| {
        Box::pin(async move {
            ortres_shared::http_readiness::wait_for_http_ready(
                &base_url,
                Some(path),
                Some(timeout_ms),
                None,
                None,
                None::<fn(&str) -> bool>,
                |_: &str, _: u64, _: u64, cause: &Value| cause.clone(),
            )
            .await
        })
    })
}

pub fn release_agent_device_session() -> ReleaseAgentDeviceSession {
    Arc::new(|endpoint, session| {
        Box::pin(async move {
            let endpoint = AgentDaemonEndpoint {
                base_url: endpoint.base_url,
                token: endpoint.token,
                state_dir: None,
            };
            post_agent_close(&endpoint, &session)
                .await
                .map_err(|error| Box::new(error) as BoxError)
        })
    })
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn get_request(url: String) -> HttpClientRequest {
    HttpClientRequest {
        method: "GET".to_string(),
        url,
        body: None,
        bearer_token: None,
    }
}

/// `localeCompare(…, "en", { numeric: true })` for version numbers.
fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let parts = |version: &str| -> Vec<(u64, String)> {
        version
            .split(['.', '-'])
            .map(|part| (part.parse().unwrap_or(u64::MAX), part.to_string()))
            .collect()
    };
    parts(left).cmp(&parts(right))
}

/// `deviceToolInstallMessage`; `tool` is a `DeviceToolVersion`.
pub fn device_tool_install_message(name: &str, tool: Option<&Value>) -> String {
    let Some(tool) = tool.filter(|tool| tool.is_object()) else {
        return format!("Installing {name}…");
    };
    let required = tool["requiredVersion"].as_str().unwrap_or_default();
    let installed: Vec<&str> = tool["installedVersions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let previous = tool["runningVersion"].as_str().or_else(|| {
        installed
            .iter()
            .copied()
            .max_by(|left, right| compare_versions(left, right))
    });
    match previous {
        Some(previous) if !previous.is_empty() && !installed.contains(&required) => {
            format!("Updating {name} from {previous} to {required}…")
        }
        _ => format!("Installing {name} {required}…"),
    }
}

fn host_error(error: &HubError) -> BoxError {
    if let Some(error) = error.downcast_ref::<DeviceOperationError>() {
        return Box::new(error.clone());
    }
    if let Some(error) = error.downcast_ref::<DeviceBootError>() {
        return Box::new(error.clone());
    }
    Box::new(Arc::clone(error))
}

fn host_device(device: &Value) -> HostDevice {
    let text = |key: &str| device[key].as_str().unwrap_or_default().to_string();
    HostDevice {
        id: text("id"),
        name: text("name"),
        version: text("version"),
        platform: text("platform"),
        booted: device["booted"].as_bool().unwrap_or(false),
        physical: device["physical"].as_bool().unwrap_or(false),
    }
}

/// `makeDeviceHubOperations`, in the shape `DeviceHostReady` carries.
pub(crate) fn device_operations(operations: hub_operations::DeviceOperations) -> DeviceOperations {
    let (list, boot, attach, shutdown) = (
        operations.clone(),
        operations.clone(),
        operations.clone(),
        operations.clone(),
    );
    DeviceOperations {
        list: Arc::new(move || {
            let operations = list.clone();
            Box::pin(async move { operations.list().await.map_err(|error| host_error(&error)) })
        }),
        boot: Arc::new(move |device, _context| {
            let operations = boot.clone();
            Box::pin(async move {
                let booted = operations.boot(&device).await;
                booted.map_err(|error| host_error(&error))
            })
        }),
        attach: Arc::new(move |device| {
            let operations = attach.clone();
            Box::pin(async move {
                let attached = operations.attach(&device).await;
                attached.map_err(|error| host_error(&error))
            })
        }),
        shutdown: Arc::new(move |device| {
            let operations = shutdown.clone();
            Box::pin(async move {
                let ended = operations.shutdown(&host_device(&device)).await;
                ended.map_err(|error| host_error(&error))
            })
        }),
        screenshot: Arc::new(move |device| {
            let operations = operations.clone();
            Box::pin(async move {
                let image = operations.screenshot(&device).await;
                image.map_err(|error| host_error(&error))
            })
        }),
        agent_endpoint: None,
        ends_devices: false,
    }
}

/// What `make` takes from its environment.
pub struct LocalDeviceHostOptions {
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    /// `ServerConfig.stateDir`.
    pub state_dir: String,
    pub working_directory: String,
    pub platform: String,
    pub user_id: Option<u32>,
    pub executable_path: String,
    pub is_executable: bool,
    /// No Node server runs beside this one, so what is ours may not start `node -e`.
    pub is_without_node: bool,
    /// Read per use: the desktop shell snapshot can select another SDK after the host exists.
    pub environment: Arc<dyn Fn() -> HashMap<String, String> + Send + Sync>,
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub runner: Arc<ProcessRunner>,
    pub http: HttpClientFn,
    pub wait_for_http_ready: WaitForHttpReady,
    pub release_agent_device_session: ReleaseAgentDeviceSession,
    pub clock: Arc<dyn DeviceClock>,
}

struct State {
    running: Option<RunningHost>,
    restart_delay_ms: u64,
}

/// The `make` closure.
struct LocalDeviceHost {
    options: LocalDeviceHostOptions,
    start_lock: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

/// The command lines of all programs, in UTF-8.
const LIST_COMMANDS: &str = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-CimInstance Win32_Process | Select-Object -ExpandProperty CommandLine";

fn process_input(command: String, args: Vec<String>, timeout_ms: u64) -> ProcessRunInput {
    ProcessRunInput {
        command,
        args,
        cwd: None,
        spawn_cwd: None,
        timeout: Some(timeout_ms.to_string()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

fn install_error_value(error: &DeviceToolchainInstallError) -> Value {
    json!({
        "_tag": "DeviceToolchainInstallError",
        "message": error.message(),
        "tool": error.tool,
        "step": error.step,
        "exitCode": error.exit_code,
        "reason": error.reason,
        "cause": error.cause,
    })
}

fn device_host_error(step: &str, cause: Value) -> DeviceHostError {
    DeviceHostError {
        host_id: LOCAL_DEVICE_HOST_ID.to_string(),
        step: step.to_string(),
        cause,
    }
}

/// `fs.realPath`, without the verbatim prefix `canonicalize` adds on Windows.
fn real_path(path: &str) -> Option<String> {
    let path = std::fs::canonicalize(path).ok()?;
    let path = path.to_string_lossy();
    Some(match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
    })
}

#[cfg(unix)]
fn directory_is_owned(path: &str, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).is_ok_and(|info| info.is_dir() && info.uid() == uid)
}

#[cfg(not(unix))]
fn directory_is_owned(_path: &str, _uid: u32) -> bool {
    false
}

fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

async fn process_alive(pid: i64) -> bool {
    tokio::task::spawn_blocking(move || is_process_alive(pid))
        .await
        .unwrap_or(false)
}

/// `process.kill(pid, "SIGTERM")`. Windows has no `ps`, so no stale hub is recognized there.
async fn terminate_process(pid: i64) {
    if cfg!(windows) || pid <= 1 {
        return;
    }
    let _ = tokio::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

/// The hub generates its session token and prints it in its startup link; keep it out of logs.
fn observe_line(line: &str, pid: Option<u32>, announced: &Mutex<Option<oneshot::Sender<String>>>) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let Ok(pattern) = regex::Regex::new(HUB_TOKEN_PATTERN) else {
        return;
    };
    if let Some(token) = pattern.captures(line).and_then(|captures| captures.get(1))
        && let Some(announced) = lock(announced).take()
    {
        let _ = announced.send(token.as_str().to_string());
    }
    let output = pattern.replace(line, "token=<redacted>");
    tracing::debug!(pid, %output, "Device hub output");
}

async fn observe_hub_output(
    mut output: BoxStream<'static, Result<Vec<u8>, Value>>,
    pid: Option<u32>,
    announced: Arc<Mutex<Option<oneshot::Sender<String>>>>,
) {
    let mut pending = Vec::new();
    while let Some(Ok(chunk)) = output.next().await {
        pending.extend(chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            observe_line(&String::from_utf8_lossy(&line), pid, &announced);
        }
    }
    observe_line(&String::from_utf8_lossy(&pending), pid, &announced);
}

impl LocalDeviceHost {
    async fn current_sdk(&self) -> AndroidSdk {
        let environment = (self.options.environment)();
        let platform = self.options.platform.clone();
        tokio::task::spawn_blocking(move || {
            let fs = SdkFileSystem {
                exists: &|file| Path::new(file).exists(),
                real_path: &real_path,
            };
            android_sdk(&environment, &platform, &fs)
        })
        .await
        .unwrap_or_default()
    }

    async fn current_host_environment(&self) -> HashMap<String, String> {
        let sdk = self.current_sdk().await;
        device_host_environment(
            &(self.options.environment)(),
            sdk.root.as_deref(),
            &self.options.platform,
        )
    }

    fn emulator_path(&self, sdk_root: &str) -> String {
        let windows = self.options.platform == "win32";
        let binary = if windows { "emulator.exe" } else { "emulator" };
        join(windows, &[sdk_root, "emulator", binary])
    }

    async fn platform_availability(&self, platform: &str) -> Value {
        let device_platform = if platform == "ios" {
            DevicePlatform::Ios
        } else {
            DevicePlatform::Android
        };
        let environment = (self.options.environment)();
        let host_platform = self.options.platform.clone();
        let reason = tokio::task::spawn_blocking(move || {
            let fs = SdkFileSystem {
                exists: &|file| Path::new(file).exists(),
                real_path: &real_path,
            };
            platform_reason(
                device_platform,
                &environment,
                &host_platform,
                &fs,
                &|command| resolve_command_path_on(&host_platform, command, &environment).is_some(),
            )
        })
        .await
        .unwrap_or_else(|error| Some(error.to_string()));
        match reason {
            None => json!({ "platform": platform, "available": true }),
            Some(reason) => json!({ "platform": platform, "available": false, "reason": reason }),
        }
    }

    async fn summary(&self) -> Value {
        let (ios, android) = tokio::join!(
            self.platform_availability("ios"),
            self.platform_availability("android")
        );
        let base_dir = &self.options.base_dir;
        let running = lock(&self.state).running.clone();
        let daemon = running
            .as_ref()
            .and_then(|running| running.agent_device.as_ref())
            .and_then(|_| self.read_daemon_file());
        let hub_alive = running.is_some_and(|running| running.hub.child.is_running());
        let agent_alive = match daemon.as_ref().and_then(|daemon| daemon.pid) {
            Some(pid) if pid != 0 => process_alive(pid).await,
            _ => false,
        };
        let agent_version = daemon
            .filter(|_| agent_alive)
            .and_then(|daemon| daemon.version)
            .filter(|version| !version.is_empty());
        let tools = device_tool_versions(
            base_dir,
            hub_alive.then_some(DEVICE_HUB_VERSION),
            agent_version.as_deref(),
        );
        let mut summary = Map::new();
        if let Some(tools) = tools {
            summary.insert("tools".to_string(), tools);
        }
        summary.insert("id".to_string(), json!(LOCAL_DEVICE_HOST_ID));
        summary.insert("kind".to_string(), json!("local"));
        summary.insert("label".to_string(), json!(LOCAL_DEVICE_HOST_LABEL));
        summary.insert("platforms".to_string(), json!([ios, android]));
        summary.insert(
            "hubInstalled".to_string(),
            json!(is_device_hub_installed(base_dir)),
        );
        summary.insert(
            "agentDeviceInstalled".to_string(),
            json!(is_agent_device_installed(base_dir)),
        );
        Value::Object(summary)
    }

    fn agent_state_path(&self, file: &str) -> std::path::PathBuf {
        Path::new(&agent_device_state_dir(&self.options.state_dir)).join(file)
    }

    fn hub_state_path(&self) -> std::path::PathBuf {
        self.agent_state_path("hub.json")
    }

    /// Checks PID and entry path before reaping; the PID may have been recycled.
    async fn reap_stale_hub(&self) {
        let previous = std::fs::read_to_string(self.hub_state_path())
            .ok()
            .and_then(|contents| decode_hub_state_file(&contents).ok());
        let Some(previous) = previous else {
            return;
        };
        if process_alive(previous.pid).await {
            let mut input = process_input(
                "ps".to_string(),
                ["-o", "command=", "-p", &previous.pid.to_string()]
                    .map(str::to_string)
                    .to_vec(),
                5_000,
            );
            input.timeout_behavior = Some("timedOutResult".to_string());
            let command_line = self.options.runner.run(input).await;
            if command_line.is_ok_and(|result| result.stdout.contains(&previous.entry_path)) {
                tracing::warn!(
                    pid = previous.pid,
                    port = previous.port,
                    "Stopping a device hub left behind by a previous server"
                );
                terminate_process(previous.pid).await;
            }
        }
        let _ = std::fs::remove_file(self.hub_state_path());
    }

    fn record_hub(&self, hub: &HubProcess, hub_tool: &DeviceToolPaths) {
        let port = Url::parse(&hub.origin).ok().and_then(|url| url.port());
        let (Some(pid), Some(port)) = (hub.child.pid, port) else {
            return;
        };
        let state = HubStateFile {
            pid: i64::from(pid),
            port: i64::from(port),
            entry_path: hub_tool.entry_path.clone(),
        };
        if let Ok(contents) = encode_hub_state_file(&state) {
            let _ = write_file_string_atomically(self.hub_state_path(), &contents);
        }
    }

    async fn current_hub_environment(&self) -> HashMap<String, String> {
        let environment = self.current_host_environment().await;
        let runner = Arc::clone(&self.options.runner);
        let run_help = move |command: String, argument: String, env: HashMap<String, String>| {
            let runner = Arc::clone(&runner);
            async move {
                let mut input = process_input(command, vec![argument], 5_000);
                input.env = Some(env);
                let result = runner.run(input).await.ok()?;
                Some(EmulatorHelp {
                    code: result.code?,
                    stdout: result.stdout,
                    stderr: result.stderr,
                })
            }
        };
        hub_environment(
            &environment,
            &self.options.platform,
            self.options.user_id,
            run_help,
            &directory_is_owned,
        )
        .await
    }

    /// The camera probe spawns the emulator; re-run it for a live hub only after the binary
    /// changes.
    async fn emulator_stamp(&self) -> Option<String> {
        let root = self
            .current_sdk()
            .await
            .root
            .filter(|root| !root.is_empty())?;
        let info = std::fs::metadata(self.emulator_path(&root)).ok()?;
        let modified = info
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map_or_else(
                || "undefined".to_string(),
                |modified| modified.as_millis().to_string(),
            );
        Some(format!("{modified}:{}", info.len()))
    }

    /// Dropping the future before it ends drops the child, which stops the hub.
    async fn spawn_hub(
        &self,
        hub_tool: &DeviceToolPaths,
        node_path: &str,
        mut env: HashMap<String, String>,
    ) -> Result<HubProcess, DeviceHostError> {
        self.reap_stale_hub().await;
        let emulator_stamp = self.emulator_stamp().await;
        let _ = std::fs::create_dir_all(agent_device_state_dir(&self.options.state_dir));
        // The hub records its token in this folder, kept with the rest of the server's state.
        let hub_state_dir = Path::new(&self.options.state_dir)
            .join("device")
            .join("hub");
        let _ = create_private_directory(&hub_state_dir);
        let port = NetService::new()
            .reserve_loopback_port(Some("127.0.0.1"))
            .await
            .map_err(|error| {
                device_host_error(
                    "reserving a port for the device hub",
                    json!({ "message": error.to_string() }),
                )
            })?;
        let origin = format!("http://127.0.0.1:{port}");
        let emulator_extra_args = env.get("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS").cloned();
        env.insert(
            "EXPO_DEVICE_HUB_STATE_DIR".to_string(),
            hub_state_dir.to_string_lossy().into_owned(),
        );
        let mut args = device_hub_node_args(&hub_tool.entry_path, &self.options.platform);
        let port_text = port.to_string();
        args.extend(
            [
                "--port",
                &port_text,
                "--host",
                "127.0.0.1",
                // Only the server, which reads the token the hub prints, talks to the hub.
                "--require-token",
                "--hide-sidebar",
                "--hide-boot-device",
            ]
            .map(str::to_string),
        );
        args.extend(
            hub_platform_arguments(&self.options.platform)
                .iter()
                .map(|argument| (*argument).to_string()),
        );
        let child = self
            .options
            .spawner
            .spawn(
                node_path.to_string(),
                args,
                Some(self.options.working_directory.clone()),
                Some(env),
                false,
                false,
                // TS sets no `forceKillAfter`: the hub gets the time it needs.
                u64::MAX,
            )
            .await
            .map_err(|cause| device_host_error("starting the device hub", cause))?;
        let started_at_millis = self.options.clock.now_ms();
        let pid = child.pid();
        let (announce, announced_token) = oneshot::channel();
        let announce = Arc::new(Mutex::new(Some(announce)));
        let mut observer = JoinSet::new();
        for output in [child.stdout(), child.stderr()] {
            observer.spawn(observe_hub_output(output, pid, Arc::clone(&announce)));
        }
        let child = HubChild::new(child, observer);
        (self.options.wait_for_http_ready)(origin.clone(), "/readyz", HUB_READY_TIMEOUT_MS)
            .await
            .map_err(|cause| device_host_error("waiting for the device hub to answer", cause))?;
        let token =
            tokio::time::timeout(Duration::from_millis(HUB_READY_TIMEOUT_MS), announced_token)
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| {
                    device_host_error(
                        "reading the device hub's session token",
                        json!({ "message": "The device hub did not print a session token." }),
                    )
                })?;
        let hub = HubProcess {
            node_path: node_path.to_string(),
            child,
            origin,
            token,
            started_at_millis,
            emulator_extra_args,
            emulator_stamp,
        };
        self.record_hub(&hub, hub_tool);
        tracing::info!(pid, port, "Device hub started");
        Ok(hub)
    }

    /// Waits for the hub's lifetime and moves on to its replacement after a restart.
    async fn supervise_hub(
        self: Arc<Self>,
        mut exited: BoxFuture<'static, ()>,
        mut hub: HubIdentity,
        hub_tool: DeviceToolPaths,
    ) {
        loop {
            exited.await;
            let is_current = |state: &State| {
                state
                    .running
                    .as_ref()
                    .is_some_and(|running| hub.child.is(&running.hub.child))
            };
            let uptime = self
                .options
                .clock
                .now_ms()
                .saturating_sub(hub.started_at_millis);
            let delay = {
                let mut state = lock(&self.state);
                if !is_current(&state) {
                    return;
                }
                let current = state.restart_delay_ms;
                if uptime >= i64::try_from(HUB_RESTART_STABLE_UPTIME_MS).unwrap_or(i64::MAX) {
                    state.restart_delay_ms = 0;
                    0
                } else {
                    state.restart_delay_ms = if current == 0 {
                        1_000
                    } else {
                        (current * 2).min(HUB_RESTART_MAX_DELAY_MS)
                    };
                    current
                }
            };
            tracing::warn!(
                pid = hub.child.pid,
                delay_ms = delay,
                "Device hub exited; restarting"
            );
            self.options.clock.sleep(Duration::from_millis(delay)).await;
            let _permit = self.start_lock.lock().await;
            if !is_current(&lock(&self.state)) {
                return;
            }
            let environment = self.current_hub_environment().await;
            let replacement = match self.spawn_hub(&hub_tool, &hub.node_path, environment).await {
                Ok(replacement) => replacement,
                Err(error) => {
                    tracing::warn!(%error, cause = %error.cause, "Device hub supervisor failed");
                    return;
                }
            };
            exited = replacement.child.exited();
            hub = HubIdentity::of(&replacement);
            if let Some(running) = &mut lock(&self.state).running {
                running.hub = replacement;
            }
        }
    }

    fn read_daemon_file(&self) -> Option<AgentDeviceDaemonFile> {
        let raw = std::fs::read_to_string(self.daemon_file_path()).ok()?;
        decode_daemon_file(&raw).ok()
    }

    fn daemon_file_path(&self) -> std::path::PathBuf {
        self.agent_state_path("daemon.json")
    }

    async fn daemon_answers_health(&self, http_port: i64) -> bool {
        let request = get_request(format!("http://127.0.0.1:{http_port}/health"));
        tokio::time::timeout(Duration::from_secs(2), (self.options.http)(request))
            .await
            .is_ok_and(|response| response.is_ok_and(|response| response.status == 200))
    }

    async fn start_agent_device_daemon(
        &self,
        entry_path: &str,
        node_path: &str,
    ) -> Result<AgentDeviceEndpoint, BoxError> {
        let state_dir = agent_device_state_dir(&self.options.state_dir);
        let _ = std::fs::create_dir_all(&state_dir);
        let existing = self.read_daemon_file();
        let mut daemon_environment = self.current_host_environment().await;
        daemon_environment.extend(
            [
                ("AGENT_DEVICE_STATE_DIR", state_dir.as_str()),
                ("AGENT_DEVICE_DAEMON_SERVER_MODE", "http"),
                // Disable the five-minute idle timeout; the server owns shutdown.
                ("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0"),
                ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1"),
                ("FORCE_COLOR", "0"),
                ("NO_COLOR", "1"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        let to_endpoint = |file: AgentDeviceDaemonFile| AgentDeviceEndpoint {
            base_url: format!("http://127.0.0.1:{}", file.http_port),
            token: file.token,
            entry_path: entry_path.to_string(),
        };
        if let Some(existing) = existing {
            let alive = self.daemon_answers_health(existing.http_port).await;
            let same_pin = existing
                .version
                .as_deref()
                .is_none_or(|version| version == AGENT_DEVICE_VERSION);
            if alive && same_pin {
                return Ok(to_endpoint(existing));
            }
            // A live daemon from another pin may speak another RPC protocol. Keep its registration
            // so the pinned CLI retires it, which that CLI does only while the daemon holds no
            // work.
            if !alive {
                let _ = std::fs::remove_file(self.daemon_file_path());
            }
        }
        // No `daemon start` exists; `devices` is the cheapest command that starts and awaits it.
        let mut input = process_input(
            node_path.to_string(),
            [entry_path, "devices", "--json"]
                .map(str::to_string)
                .to_vec(),
            DAEMON_READY_TIMEOUT_MS,
        );
        input.env = Some(daemon_environment);
        input.timeout_behavior = Some("timedOutResult".to_string());
        let run_result = self.options.runner.run(input).await;
        // A failed run can stop the previous daemon and leave its file. Keep that registration
        // only while it still answers; a successful run has published the endpoint it reached.
        if let Some(started) = self.read_daemon_file() {
            let run_succeeded = run_result
                .as_ref()
                .is_ok_and(|result| !result.timed_out && result.code == Some(0));
            if run_succeeded || self.daemon_answers_health(started.http_port).await {
                return Ok(to_endpoint(started));
            }
        }
        let timed_out = || DeviceHostTimeoutError {
            host_id: LOCAL_DEVICE_HOST_ID.to_string(),
            timeout_ms: DAEMON_READY_TIMEOUT_MS as f64,
        };
        let result = run_result
            .map_err(|error| device_host_error("starting agent tools", run_error_value(&error)))?;
        if result.timed_out {
            return Err(timed_out().into());
        }
        if result.code != Some(0) {
            let details =
                decode_agent_device_failure(&result.stdout).map(|failure| failure.error.details);
            let reason = match details {
                Some(details) if details.reason == "daemon_registration_unproven" => {
                    if details
                        .inspection
                        .is_some_and(|inspection| inspection.reason == "non-directory")
                    {
                        "daemon_lock_not_directory"
                    } else {
                        "daemon_registration_unproven"
                    }
                }
                Some(details) if details.reason == "daemon_retirement_unconfirmed" => {
                    "daemon_retirement_unconfirmed"
                }
                _ => "command_failed",
            };
            return Err(AgentDeviceStartError {
                host_id: LOCAL_DEVICE_HOST_ID.to_string(),
                state_dir,
                exit_code: result.code.map(i64::from),
                reason: reason.to_string(),
                cause: output_value(&result),
            }
            .into());
        }
        let clock = &self.options.clock;
        let deadline = clock
            .now_ms()
            .saturating_add(i64::try_from(DAEMON_READY_TIMEOUT_MS).unwrap_or(i64::MAX));
        loop {
            if let Some(file) = self.read_daemon_file() {
                return Ok(to_endpoint(file));
            }
            if clock.now_ms() > deadline {
                return Err(timed_out().into());
            }
            clock.sleep(Duration::from_millis(DAEMON_POLL_MS)).await;
        }
    }

    fn resolve_node(&self, environment: &HashMap<String, String>) -> Result<String, BoxError> {
        let host = HostProcess {
            executable_path: self.options.executable_path.clone(),
            is_executable: self.options.is_executable,
            arguments: Vec::new(),
            platform: self.options.platform.clone(),
            environment: environment.clone(),
        };
        resolve_node_executable(
            NodeRuntimeFeature::LocalDeviceSupport,
            Some(environment),
            &host,
        )
        .map_err(|error| Box::new(error) as BoxError)
    }

    /// The daemon may predate this process (an earlier server was killed, possibly on an older
    /// pin), so stop it with the CLI of its recorded version when that is installed.
    async fn stop_agent_device_daemon(&self) {
        if !self.daemon_file_path().exists() {
            return;
        }
        let recorded = self.read_daemon_file();
        if let Some(pid) = recorded.as_ref().and_then(|recorded| recorded.pid)
            && pid != 0
            && !process_alive(pid).await
        {
            let _ = std::fs::remove_file(self.daemon_file_path());
            return;
        }
        let versions: Vec<String> = recorded
            .and_then(|recorded| recorded.version)
            .filter(|version| !version.is_empty())
            .into_iter()
            .chain([AGENT_DEVICE_VERSION.to_string()])
            .collect();
        let Some(entry_path) = installed_agent_device_entry(&self.options.base_dir, &versions)
        else {
            return;
        };
        let mut environment = self.current_host_environment().await;
        let Ok(node_path) = self.resolve_node(&environment) else {
            return;
        };
        environment.insert(
            "AGENT_DEVICE_NO_UPDATE_NOTIFIER".to_string(),
            "1".to_string(),
        );
        let state_dir = agent_device_state_dir(&self.options.state_dir);
        let mut input = process_input(
            node_path,
            [&entry_path, "daemon", "stop", "--state-dir", &state_dir]
                .map(str::to_string)
                .to_vec(),
            10_000,
        );
        input.env = Some(environment);
        input.timeout_behavior = Some("timedOutResult".to_string());
        let _ = self.options.runner.run(input).await;
    }

    async fn prune(&self, node_path: &str, tool: &'static str) {
        if self.options.is_without_node {
            return self.prune_here(tool).await;
        }
        let runner = Arc::clone(&self.options.runner);
        let run: RunProcessFn = Arc::new(move |command, args| {
            let runner = Arc::clone(&runner);
            Box::pin(async move {
                let result = runner.run(process_input(command, args, 60_000)).await;
                result
                    .ok()
                    .and_then(|result| result.code)
                    .map_or(-1, i64::from)
            })
        });
        let _ = prune_local_device_tools(&run, &self.options.base_dir, node_path, tool).await;
    }

    async fn prune_here(&self, tool: &'static str) {
        let commands = async {
            let (command, args) = if self.options.platform == "win32" {
                let environment = (self.options.environment)();
                let powershell =
                    windows_powershell_path(&|name: &str| environment.get(name).cloned());
                (
                    powershell,
                    ["-NoProfile", "-NonInteractive", "-Command", LIST_COMMANDS].to_vec(),
                )
            } else {
                ("ps".to_string(), ["-ax", "-o", "command="].to_vec())
            };
            let args = args.into_iter().map(str::to_string).collect();
            let listed = self
                .options
                .runner
                .run(process_input(command, args, 10_000));
            let listed = listed.await.ok()?;
            (listed.code == Some(0) && !listed.stdout_truncated).then_some(listed.stdout)
        };
        let base_dir = &self.options.base_dir;
        let pruned = device_tool_prune::prune_local_device_tools(base_dir, tool, commands).await;
        if let Err(error) = pruned {
            tracing::debug!(tool, %error, "could not remove outdated device tools");
        }
    }

    async fn announce_install(&self, on_phase: &PhaseCallback, name: &str, tool: &str) {
        let inventory = self.summary().await;
        let version = inventory.get("tools").and_then(|tools| tools.get(tool));
        let message = device_tool_install_message(name, version);
        on_phase("installing", Some(&message)).await;
    }

    async fn ensure_hub_ready(
        self: &Arc<Self>,
        on_phase: &PhaseCallback,
    ) -> Result<RunningHost, BoxError> {
        let running = lock(&self.state).running.clone();
        let mut env = None;
        // A dead hub's record stays until a replacement is published: the agent daemon outlives
        // the hub, and close needs its endpoint if the restart fails.
        if let Some(running) = &running
            && running.hub.child.is_running()
        {
            let stamp = self.emulator_stamp().await;
            if stamp == running.hub.emulator_stamp {
                return Ok(running.clone());
            }
            // An updated emulator can change the camera overrides; replace the hub only if they
            // did.
            let environment = self.current_hub_environment().await;
            if environment.get("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                == running.hub.emulator_extra_args.as_ref()
            {
                let mut next = running.clone();
                next.hub.emulator_stamp = stamp;
                lock(&self.state).running = Some(next.clone());
                return Ok(next);
            }
            env = Some(environment);
            running.hub.child.close().await;
        }
        let node_path = self.resolve_node(&self.current_host_environment().await)?;
        if !is_device_hub_installed(&self.options.base_dir) {
            self.announce_install(on_phase, "device hub", "hub").await;
        }
        let hub_tool = ensure_device_hub(&self.options.base_dir, &self.options.runner)
            .await
            .map_err(|error| {
                device_host_error("installing device support", install_error_value(&error))
            })?;
        on_phase("starting", None).await;
        let env = match env {
            Some(env) => env,
            None => self.current_hub_environment().await,
        };
        let hub = self.spawn_hub(&hub_tool, &node_path, env).await?;
        self.prune(&node_path, "hub").await;
        let next = RunningHost {
            agent_device: running.and_then(|running| running.agent_device),
            helpers: helper_paths(&hub_tool),
            hub,
        };
        {
            let mut state = lock(&self.state);
            state.running = Some(next.clone());
            state.restart_delay_ms = 0;
        }
        tokio::spawn(Arc::clone(self).supervise_hub(
            next.hub.child.exited(),
            HubIdentity::of(&next.hub),
            hub_tool,
        ));
        Ok(next)
    }

    async fn ensure_ready(
        self: &Arc<Self>,
        on_phase: PhaseCallback,
    ) -> Result<DeviceHostReady, BoxError> {
        let _permit = self.start_lock.lock().await;
        let running = self.ensure_hub_ready(&on_phase).await?;
        Ok(self.to_ready(&running))
    }

    async fn ensure_agent_ready(
        self: &Arc<Self>,
        on_phase: PhaseCallback,
    ) -> Result<DeviceHostAgentReady, BoxError> {
        let _permit = self.start_lock.lock().await;
        let running = self.ensure_hub_ready(&on_phase).await?;
        let node_path = &running.hub.node_path;
        if let Some(agent_device) = &running.agent_device {
            let agent_device = self
                .start_agent_device_daemon(&agent_device.entry_path, node_path)
                .await?;
            self.publish_agent(&agent_device);
            return Ok(agent_ready(self.to_ready(&running), agent_device));
        }
        if !is_agent_device_installed(&self.options.base_dir) {
            self.announce_install(&on_phase, "agent tools", "agent")
                .await;
        }
        let agent_tool = ensure_agent_device(&self.options.base_dir, &self.options.runner)
            .await
            .map_err(|error| {
                device_host_error("installing agent tools", install_error_value(&error))
            })?;
        on_phase("starting", None).await;
        let agent_device = self
            .start_agent_device_daemon(&agent_tool.entry_path, node_path)
            .await?;
        self.prune(node_path, "agent").await;
        self.publish_agent(&agent_device);
        let next = RunningHost {
            agent_device: Some(agent_device.clone()),
            ..running
        };
        Ok(agent_ready(self.to_ready(&next), agent_device))
    }

    fn publish_agent(&self, agent_device: &AgentDeviceEndpoint) {
        if let Some(running) = &mut lock(&self.state).running {
            running.agent_device = Some(agent_device.clone());
        }
    }

    async fn run(
        &self,
        command: String,
        args: Vec<String>,
        options: Option<Value>,
    ) -> (i32, String, String) {
        let sdk = self.current_sdk().await;
        let root = sdk.root.as_deref().filter(|root| !root.is_empty());
        let command = match root {
            Some(root) if command == "emulator" => self.emulator_path(root),
            _ => command,
        };
        let option = |name: &str| options.as_ref().and_then(|options| options.get(name));
        let timeout_ms = option("timeoutMs").and_then(Value::as_u64);
        let mut input = process_input(command, args, timeout_ms.unwrap_or(20_000));
        input.cwd = Some(self.options.working_directory.clone());
        input.env = Some(device_host_environment(
            &(self.options.environment)(),
            root,
            &self.options.platform,
        ));
        input.timeout_behavior = Some("timedOutResult".to_string());
        input.stdin = option("stdin").and_then(Value::as_str).map(str::to_string);
        input.max_output_bytes = option("maxOutputBytes")
            .and_then(Value::as_u64)
            .and_then(|bytes| usize::try_from(bytes).ok());
        match self.options.runner.run(input).await {
            Ok(result) => {
                let code = if result.timed_out {
                    124
                } else {
                    result.code.unwrap_or(127)
                };
                (code, result.stdout, result.stderr)
            }
            Err(error) => (127, String::new(), error.to_string()),
        }
    }

    fn to_ready(self: &Arc<Self>, running: &RunningHost) -> DeviceHostReady {
        let (hub_run, host_run, availability) =
            (Arc::clone(self), Arc::clone(self), Arc::clone(self));
        let devices = make_device_hub_operations(
            LOCAL_DEVICE_HOST_ID.to_string(),
            running.hub.origin.clone(),
            Some(running.hub.token.clone()),
            Arc::clone(&self.options.http),
            Arc::new(
                move |command: &str, args: &[String], options: Option<&Value>| {
                    let host = Arc::clone(&hub_run);
                    let (command, args) = (command.to_string(), args.to_vec());
                    let options = options.cloned();
                    Box::pin(async move { Ok(host.run(command, args, options).await) })
                },
            ),
            Arc::new(move |platform: &str| {
                let host = Arc::clone(&availability);
                let platform = platform.to_string();
                Box::pin(async move { is_available(&host.platform_availability(&platform).await) })
            }),
        );
        DeviceHostReady {
            node_path: running.hub.node_path.clone(),
            release_agent_session: running.agent_device.clone().map(|endpoint| {
                release_session(&self.options.release_agent_device_session, endpoint)
            }),
            hub: DeviceHubEndpoint {
                origin: running.hub.origin.clone(),
                token: Some(running.hub.token.clone()),
            },
            devices: device_operations(devices),
            run: Arc::new(move |command, args, options| {
                let host = Arc::clone(&host_run);
                Box::pin(async move { Ok(run_value(host.run(command, args, options).await)) })
            }),
            helpers: running.helpers.clone(),
            upstream: None,
        }
    }

    fn current(self: &Arc<Self>) -> Option<DeviceHostReady> {
        let running = lock(&self.state).running.clone()?;
        Some(self.to_ready(&running))
    }

    async fn stop_agent(&self) {
        let _permit = self.start_lock.lock().await;
        self.stop_agent_device_daemon().await;
        if let Some(running) = &mut lock(&self.state).running {
            running.agent_device = None;
        }
    }

    async fn stop(&self) {
        let _permit = self.start_lock.lock().await;
        let running = lock(&self.state).running.take();
        // Hub cleanup waits for its exit unbounded; it must not strand the detached agent daemon.
        let stop_hub = async {
            if let Some(running) = running {
                running.hub.child.close().await;
            }
            let _ = std::fs::remove_file(self.hub_state_path());
        };
        tokio::join!(stop_hub, self.stop_agent_device_daemon());
    }
}

/// What the supervisor keeps of a hub: the process itself belongs to the running host.
struct HubIdentity {
    child: HubChildRef,
    node_path: String,
    started_at_millis: i64,
}

impl HubIdentity {
    fn of(hub: &HubProcess) -> Self {
        Self {
            child: hub.child.downgrade(),
            node_path: hub.node_path.clone(),
            started_at_millis: hub.started_at_millis,
        }
    }
}

pub(crate) fn is_available(availability: &Value) -> bool {
    availability["available"].as_bool().unwrap_or(false)
}

pub(crate) fn run_value((code, stdout, stderr): (i32, String, String)) -> Value {
    json!({ "stdout": stdout, "stderr": stderr, "code": code })
}

pub(crate) fn release_session(
    release: &ReleaseAgentDeviceSession,
    endpoint: AgentDeviceEndpoint,
) -> Arc<dyn Fn(String, String) -> Action<Result<(), BoxError>> + Send + Sync> {
    let release = Arc::clone(release);
    Arc::new(move |session, _device_id| release(endpoint.clone(), session))
}

pub(crate) fn agent_ready(
    ready: DeviceHostReady,
    agent_device: AgentDeviceEndpoint,
) -> DeviceHostAgentReady {
    DeviceHostAgentReady {
        node_path: ready.node_path,
        release_agent_session: ready.release_agent_session,
        hub: ready.hub,
        devices: ready.devices,
        run: ready.run,
        helpers: ready.helpers,
        upstream: ready.upstream,
        agent_device: Some(agent_device),
    }
}

/// `helperPaths`, with the ones that do not exist left out as `null`.
fn helper_paths(hub_tool: &DeviceToolPaths) -> Value {
    let serve_sim_dist = [
        "node_modules",
        "expo-device-hub",
        "vendor",
        "serve-sim",
        "dist",
    ]
    .iter()
    .fold(
        Path::new(&hub_tool.install_dir).to_path_buf(),
        |path, part| path.join(part),
    );
    let existing =
        |path: std::path::PathBuf| path.exists().then(|| path.to_string_lossy().into_owned());
    json!({
        "serveSimAxSettings": existing(serve_sim_dist.join("simax").join("serve-sim-ax-settings")),
        "serveSimCli": existing(serve_sim_dist.join("serve-sim.js")),
    })
}

pub fn make(options: LocalDeviceHostOptions) -> DeviceHost {
    let host = Arc::new(LocalDeviceHost {
        options,
        start_lock: tokio::sync::Mutex::new(()),
        state: Mutex::new(State {
            running: None,
            restart_delay_ms: 0,
        }),
    });
    macro_rules! with_host {
        (|$host:ident $(, $argument:ident)*| $body:expr) => {{
            let host = Arc::clone(&host);
            Arc::new(move |$($argument),*| {
                let $host = Arc::clone(&host);
                Box::pin(async move { $body })
            })
        }};
    }
    DeviceHost {
        id: LOCAL_DEVICE_HOST_ID.to_string(),
        label: LOCAL_DEVICE_HOST_LABEL.to_string(),
        summary: with_host!(|host| Ok(host.summary().await)),
        inspect: None,
        platform_availability: with_host!(|host, platform| {
            let platform: String = platform;
            host.platform_availability(&platform).await
        }),
        ensure_ready: with_host!(|host, on_phase| host.ensure_ready(on_phase).await),
        ensure_agent_ready: with_host!(|host, on_phase| host.ensure_agent_ready(on_phase).await),
        current: with_host!(|host| host.current()),
        stop_agent: with_host!(|host| host.stop_agent().await),
        stop: with_host!(|host| host.stop().await),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use futures::stream;
    use pretty_assertions::assert_eq;
    use tokio::sync::{Notify, watch};

    use super::*;
    use crate::process_runner::{self, ChildProcessHandle, ProcessRunOutput};

    #[derive(Clone)]
    struct Run {
        command: String,
        args: Vec<String>,
        env: Option<HashMap<String, String>>,
    }

    /// What a command of the fake runner prints; `Err` breaks its stdout.
    #[derive(Clone)]
    struct Output {
        code: i32,
        stdout: Result<String, Value>,
        stderr: String,
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            code,
            stdout: Ok(stdout.to_string()),
            stderr: stderr.to_string(),
        }
    }

    impl ChildProcessHandle for Output {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([self.stdout.clone().map(String::into_bytes)]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([Ok(self.stderr.clone().into_bytes())]).boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let code = self.code;
            Box::pin(async move { Ok(code) })
        }
    }

    /// Starts the agent daemon for the state folder; `Err` fails the spawn.
    type Startup = Arc<dyn Fn(&str) -> Result<Output, Value> + Send + Sync>;

    struct FakeHub {
        running: AtomicBool,
        spawn_fails: AtomicBool,
        /// Keeps a dropped hub from exiting until `exit` is notified.
        hold_exit: AtomicBool,
        exit: Notify,
        camera_help: Mutex<String>,
        camera_probes: AtomicUsize,
        spawned_environments: Mutex<Vec<HashMap<String, String>>>,
        spawned_args: Mutex<Vec<Vec<String>>>,
        spawns: watch::Sender<usize>,
        crash: watch::Sender<usize>,
        daemon_healthy: AtomicBool,
        daemon_stop_requested: Notify,
        runs: Mutex<Vec<Run>>,
        state_dir: String,
        startup: Startup,
    }

    struct HubSpawner(Arc<FakeHub>);

    impl ChildProcessSpawner for HubSpawner {
        fn spawn(
            &self,
            _command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let hub = Arc::clone(&self.0);
            Box::pin(async move {
                if hub.spawn_fails.load(Ordering::SeqCst) {
                    return Err(json!({ "message": "Hub entry missing" }));
                }
                lock(&hub.spawned_args).push(args);
                lock(&hub.spawned_environments).push(env.unwrap());
                hub.spawns.send_modify(|spawns| *spawns += 1);
                let generation = *hub.spawns.borrow();
                Ok(Arc::new(HubHandle {
                    hub,
                    generation,
                    dropped: watch::channel(()).0,
                }) as Arc<dyn ChildProcessHandle>)
            })
        }
    }

    struct HubHandle {
        hub: Arc<FakeHub>,
        generation: usize,
        /// Gone with the handle.
        dropped: watch::Sender<()>,
    }

    impl ChildProcessHandle for HubHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            let line = b"  Local:   http://localhost:1/?token=hub-token\n".to_vec();
            stream::iter([Ok(line)]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let hub = Arc::clone(&self.hub);
            let generation = self.generation;
            let mut crash = hub.crash.subscribe();
            let mut dropped = self.dropped.subscribe();
            Box::pin(async move {
                let was_dropped = tokio::select! {
                    crashed = crash.wait_for(|crashed| *crashed == generation) => {
                        drop(crashed);
                        false
                    }
                    _ = dropped.changed() => true,
                };
                if was_dropped && hub.hold_exit.load(Ordering::SeqCst) {
                    hub.exit.notified().await;
                }
                Ok(0)
            })
        }

        fn pid(&self) -> Option<u32> {
            Some(123)
        }

        fn is_running(&self) -> bool {
            self.hub.running.load(Ordering::SeqCst)
        }
    }

    struct RunnerSpawner(Arc<FakeHub>);

    impl ChildProcessSpawner for RunnerSpawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let hub = &self.0;
            let has = |name: &str| args.iter().any(|arg| arg == name);
            let result = if has("devices") {
                (hub.startup)(&hub.state_dir)
            } else if has("daemon") {
                hub.daemon_stop_requested.notify_one();
                Ok(output(0, "", ""))
            } else if args[0].starts_with("-help-camera-") {
                hub.camera_probes.fetch_add(1, Ordering::SeqCst);
                Ok(output(0, &lock(&hub.camera_help), ""))
            } else {
                Ok(output(0, "", ""))
            };
            lock(&hub.runs).push(Run { command, args, env });
            Box::pin(async move { Ok(Arc::new(result?) as Arc<dyn ChildProcessHandle>) })
        }
    }

    struct Fixture {
        host: DeviceHost,
        hub: Arc<FakeHub>,
        base: tempfile::TempDir,
        environment: Arc<Mutex<HashMap<String, String>>>,
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn no_phase() -> PhaseCallback {
        Arc::new(|_, _| Box::pin(async {}))
    }

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn install(base: &Path, name: &str, version: &str, entry: &str) -> std::path::PathBuf {
        let install_dir = base.join("tools").join(name).join(version);
        let entry_path = entry
            .split('/')
            .fold(install_dir.join("node_modules").join(name), |path, part| {
                path.join(part)
            });
        std::fs::create_dir_all(entry_path.parent().unwrap()).unwrap();
        std::fs::write(&entry_path, "").unwrap();
        std::fs::write(install_dir.join(".install-complete"), version).unwrap();
        entry_path
    }

    fn write_daemon(state_dir: &str, daemon: &Value) {
        std::fs::create_dir_all(state_dir).unwrap();
        std::fs::write(Path::new(state_dir).join("daemon.json"), daemon.to_string()).unwrap();
    }

    /// A startup that registers `daemon` and succeeds.
    fn registers(daemon: Value) -> Startup {
        Arc::new(move |state_dir| {
            write_daemon(state_dir, &daemon);
            Ok(output(0, "", ""))
        })
    }

    fn answers(code: i32, stdout: &str, stderr: &str) -> Startup {
        let answer = output(code, stdout, stderr);
        Arc::new(move |_| Ok(answer.clone()))
    }

    fn never_starts() -> Startup {
        Arc::new(|_| panic!("A session that never readies agent tools must not start the daemon"))
    }

    fn fixture_host(
        base: tempfile::TempDir,
        startup: Startup,
        environment: HashMap<String, String>,
        platform: &str,
        is_executable: bool,
    ) -> Fixture {
        let is_without_node = false;
        fixture_host_with(
            base,
            startup,
            environment,
            platform,
            is_executable,
            is_without_node,
        )
    }

    fn fixture_host_with(
        base: tempfile::TempDir,
        startup: Startup,
        environment: HashMap<String, String>,
        platform: &str,
        is_executable: bool,
        is_without_node: bool,
    ) -> Fixture {
        let state_dir = text(&base.path().join("userdata"));
        let hub = Arc::new(FakeHub {
            running: AtomicBool::new(true),
            spawn_fails: AtomicBool::new(false),
            hold_exit: AtomicBool::new(false),
            exit: Notify::new(),
            camera_help: Mutex::default(),
            camera_probes: AtomicUsize::new(0),
            spawned_environments: Mutex::default(),
            spawned_args: Mutex::default(),
            spawns: watch::channel(0).0,
            crash: watch::channel(0).0,
            daemon_healthy: AtomicBool::new(true),
            daemon_stop_requested: Notify::new(),
            runs: Mutex::default(),
            state_dir: agent_device_state_dir(&state_dir),
            startup,
        });
        let environment = Arc::new(Mutex::new(environment));
        let host = make(LocalDeviceHostOptions {
            base_dir: text(base.path()),
            state_dir,
            working_directory: text(base.path()),
            platform: platform.to_string(),
            user_id: None,
            executable_path: "/node".to_string(),
            is_executable,
            is_without_node,
            environment: {
                let environment = Arc::clone(&environment);
                Arc::new(move || lock(&environment).clone())
            },
            spawner: Arc::new(HubSpawner(Arc::clone(&hub))),
            runner: Arc::new(process_runner::make(
                Arc::new(RunnerSpawner(Arc::clone(&hub))),
                platform,
                HashMap::new(),
                None,
            )),
            http: {
                let hub = Arc::clone(&hub);
                Arc::new(move |request| {
                    let healthy = hub.daemon_healthy.load(Ordering::SeqCst);
                    let status = if request.url.ends_with("/health") && !healthy {
                        503
                    } else {
                        200
                    };
                    Box::pin(async move {
                        Ok(HttpClientResponse {
                            status,
                            body: b"ok".to_vec(),
                        })
                    })
                })
            },
            wait_for_http_ready: Arc::new(|_, _, _| Box::pin(async { Ok(()) })),
            release_agent_device_session: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            clock: Arc::new(SystemClock),
        });
        Fixture {
            host,
            hub,
            base,
            environment,
        }
    }

    async fn agent_fixture_in(
        base: tempfile::TempDir,
        startup: Startup,
        previous_daemon: Option<Value>,
        environment: Option<HashMap<String, String>>,
    ) -> Fixture {
        install(
            base.path(),
            "expo-device-hub",
            DEVICE_HUB_VERSION,
            "dist/server/cli.mjs",
        );
        install(
            base.path(),
            "agent-device",
            AGENT_DEVICE_VERSION,
            "bin/agent-device.mjs",
        );
        let environment =
            environment.unwrap_or_else(|| map(&[("HOME", &text(base.path())), ("PATH", "")]));
        let fixture = fixture_host(base, startup, environment, "darwin", false);
        if let Some(previous) = previous_daemon {
            write_daemon(&fixture.hub.state_dir, &previous);
        }
        fixture.host.ensure_ready(no_phase()).await.unwrap();
        fixture
    }

    async fn agent_fixture(startup: Startup, previous_daemon: Option<Value>) -> Fixture {
        agent_fixture_in(tempfile::tempdir().unwrap(), startup, previous_daemon, None).await
    }

    impl Fixture {
        async fn agent(&self) -> AgentDeviceEndpoint {
            let ready = self.host.ensure_agent_ready(no_phase()).await.unwrap();
            ready.agent_device.unwrap()
        }

        async fn agent_error<E: std::error::Error + 'static>(&self) -> Box<E> {
            let error = self
                .host
                .ensure_agent_ready(no_phase())
                .await
                .err()
                .unwrap();
            error.downcast::<E>().unwrap()
        }

        fn runs_with(&self, argument: &str) -> Vec<Run> {
            let runs = lock(&self.hub.runs);
            runs.iter()
                .filter(|run| run.args.iter().any(|arg| arg == argument))
                .cloned()
                .collect()
        }

        fn daemon_file(&self) -> std::path::PathBuf {
            Path::new(&self.hub.state_dir).join("daemon.json")
        }

        async fn releases_sessions(&self) -> bool {
            let ready = self.host.current().await.unwrap();
            ready.release_agent_session.is_some()
        }

        fn last_extra_args(&self) -> Option<String> {
            lock(&self.hub.spawned_environments)
                .last()
                .unwrap()
                .get("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                .cloned()
        }
    }

    fn endpoint(agent: &AgentDeviceEndpoint) -> (&str, &str) {
        (&agent.base_url, &agent.token)
    }

    #[tokio::test]
    async fn only_a_server_without_node_prunes_the_tools_itself() {
        for is_without_node in [false, true] {
            let base = tempfile::tempdir().unwrap();
            let entry = "dist/server/cli.mjs";
            install(base.path(), "expo-device-hub", DEVICE_HUB_VERSION, entry);
            let environment = map(&[("HOME", &text(base.path())), ("PATH", "")]);
            let fixture = fixture_host_with(
                base,
                never_starts(),
                environment,
                "darwin",
                false,
                is_without_node,
            );
            fixture.host.ensure_ready(no_phase()).await.unwrap();
            let scripts = fixture.runs_with("-e");
            let lists = fixture.runs_with("command=");
            assert_eq!(scripts.len(), usize::from(!is_without_node));
            assert_eq!(lists.len(), usize::from(is_without_node));
            for script in &scripts {
                assert!(script.args[1].contains("pruneTools("));
            }
            fixture.host.stop().await;
        }
    }

    #[tokio::test]
    async fn restarts_a_cached_daemon_that_no_longer_answers_its_health_check() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let startup: Startup = {
            let attempts = Arc::clone(&attempts);
            Arc::new(move |state_dir| {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                write_daemon(
                    state_dir,
                    &json!({ "httpPort": 12345 + attempt, "token": format!("token-{attempt}") }),
                );
                Ok(output(0, "", ""))
            })
        };
        let fixture = agent_fixture(startup, None).await;
        let first = fixture.agent().await;
        assert_eq!(fixture.agent().await, first);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        fixture.hub.daemon_healthy.store(false, Ordering::SeqCst);
        let restarted = fixture.agent().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(endpoint(&restarted), ("http://127.0.0.1:12347", "token-2"));
        fixture.host.stop().await;
    }

    fn previous_daemon() -> Value {
        json!({ "httpPort": 12345, "token": "previous-token", "version": "0.21.36" })
    }

    // regression: #41190 a daemon left by the previous pin keeps answering /health
    #[tokio::test]
    async fn hands_a_daemon_recorded_at_another_version_to_the_pinned_client() {
        let next = json!({
            "httpPort": 23456,
            "token": "next-token",
            "version": AGENT_DEVICE_VERSION,
        });
        let fixture = agent_fixture(registers(next), Some(previous_daemon())).await;
        let agent = fixture.agent().await;
        assert_eq!(fixture.runs_with("devices").len(), 1);
        assert_eq!(endpoint(&agent), ("http://127.0.0.1:23456", "next-token"));
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn keeps_a_busy_daemon_from_another_version_that_the_client_leaves_running() {
        let fixture = agent_fixture(answers(1, "", ""), Some(previous_daemon())).await;
        let agent = fixture.agent().await;
        assert_eq!(fixture.runs_with("devices").len(), 1);
        assert_eq!(
            endpoint(&agent),
            ("http://127.0.0.1:12345", "previous-token")
        );
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn reports_a_stopped_daemon_a_failed_replacement_left_registered() {
        let hub: Arc<Mutex<Option<Arc<FakeHub>>>> = Arc::default();
        let startup: Startup = {
            let hub = Arc::clone(&hub);
            Arc::new(move |_| {
                if let Some(hub) = &*lock(&hub) {
                    hub.daemon_healthy.store(false, Ordering::SeqCst);
                }
                Ok(output(1, "", ""))
            })
        };
        let mut previous = previous_daemon();
        previous["pid"] = json!(std::process::id());
        let fixture = agent_fixture(startup, Some(previous)).await;
        *lock(&hub) = Some(Arc::clone(&fixture.hub));
        let error = fixture.agent_error::<AgentDeviceStartError>().await;
        assert_eq!(fixture.runs_with("devices").len(), 1);
        assert_eq!(error.reason, "command_failed");
        assert_eq!(error.exit_code, Some(1));
        let registration = std::fs::read_to_string(fixture.daemon_file()).unwrap();
        assert!(registration.contains("previous-token"));
        fixture.host.stop().await;
    }

    fn write_sdk(root: &str) {
        for tool in ["platform-tools/adb", "emulator/emulator"] {
            let file = Path::new(root).join(tool);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
    }

    #[tokio::test]
    async fn uses_the_sdk_a_later_shell_environment_selects() {
        let home = tempfile::tempdir().unwrap();
        let home_path = text(home.path());
        let profile = format!("{home_path}/profile-sdk");
        write_sdk(&format!("{home_path}/Library/Android/sdk"));
        write_sdk(&profile);
        let fixture = agent_fixture_in(
            tempfile::tempdir().unwrap(),
            registers(json!({ "httpPort": 12345, "token": "token" })),
            None,
            Some(map(&[("HOME", &home_path), ("PATH", "")])),
        )
        .await;
        // The desktop shell snapshot updates the server's environment after the host exists.
        lock(&fixture.environment).insert("ANDROID_HOME".to_string(), profile.clone());
        fixture.hub.running.store(false, Ordering::SeqCst);
        lock(&fixture.hub.runs).clear();
        let ready = fixture.host.ensure_agent_ready(no_phase()).await.unwrap();
        (ready.run)("emulator".to_string(), vec!["-list-avds".to_string()], None)
            .await
            .unwrap();

        let emulator = format!("{profile}/emulator/emulator");
        let sdk_runs: Vec<Run> = lock(&fixture.hub.runs)
            .iter()
            .filter(|run| run.command == emulator || run.args.iter().any(|arg| arg == "devices"))
            .cloned()
            .collect();
        // Two hub camera probes, the agent-device launch, and the emulator command.
        let first_args: Vec<&str> = sdk_runs.iter().map(|run| run.args[0].as_str()).collect();
        assert_eq!(first_args.len(), 4);
        assert_eq!(first_args[..2], ["-help-camera-front", "-help-camera-back"]);
        assert!(first_args[2].contains("agent-device"));
        assert_eq!(first_args[3], "-list-avds");
        for run in &sdk_runs {
            let env = run.env.as_ref().unwrap();
            assert_eq!(env["ANDROID_HOME"], profile);
            assert!(env["PATH"].starts_with(&format!("{profile}/platform-tools:")));
        }
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn drops_camera_overrides_once_a_running_hubs_emulator_supports_image_files() {
        let sdk = tempfile::tempdir().unwrap();
        let sdk_path = text(sdk.path());
        write_sdk(&sdk_path);
        let fixture = agent_fixture_in(
            tempfile::tempdir().unwrap(),
            answers(0, "", ""),
            None,
            Some(map(&[
                ("HOME", &sdk_path),
                ("PATH", ""),
                ("ANDROID_HOME", &sdk_path),
            ])),
        )
        .await;
        let hub = &fixture.hub;
        // The hub's first start already happened, with the fixture's empty help.
        *lock(&hub.camera_help) = "emulated none".to_string();
        hub.running.store(false, Ordering::SeqCst);
        fixture.host.ensure_ready(no_phase()).await.unwrap();
        hub.running.store(true, Ordering::SeqCst);
        assert_eq!(
            fixture.last_extra_args().as_deref(),
            Some("-camera-front emulated -camera-back emulated")
        );

        // A live hub with an unchanged emulator answers without probing it.
        let probes = hub.camera_probes.load(Ordering::SeqCst);
        fixture.host.ensure_ready(no_phase()).await.unwrap();
        assert_eq!(hub.camera_probes.load(Ordering::SeqCst), probes);

        // The SDK's emulator is updated to one that renders image files while the hub keeps
        // running.
        std::fs::write(sdk.path().join("emulator").join("emulator"), "updated").unwrap();
        *lock(&hub.camera_help) = "emulated imagefile:<filename> none".to_string();
        fixture.host.ensure_ready(no_phase()).await.unwrap();
        assert_eq!(fixture.last_extra_args(), None);
        assert_eq!(*hub.spawns.borrow(), 3);
        fixture.host.stop().await;
    }

    fn expected_cause(code: i32, stdout: &str, stderr: &str) -> Value {
        output_value(&ProcessRunOutput {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            code: Some(code),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        })
    }

    #[tokio::test]
    async fn reports_an_incompatible_lock_immediately_and_retains_it_for_manual_repair() {
        let stdout = json!({
            "success": false,
            "error": {
                "message": "private command output",
                "details": {
                    "reason": "daemon_registration_unproven",
                    "inspection": { "state": "unproven", "reason": "non-directory" },
                },
            },
        })
        .to_string();
        let fixture = agent_fixture(answers(1, &stdout, ""), None).await;
        let state_dir = &fixture.hub.state_dir;
        let lock_file = Path::new(state_dir).join("daemon.lock");
        let legacy_owner =
            json!({ "pid": 85669, "processStartTime": "old start time" }).to_string();
        std::fs::write(&lock_file, &legacy_owner).unwrap();
        let error = fixture.agent_error::<AgentDeviceStartError>().await;
        assert_eq!(error.reason, "daemon_lock_not_directory");
        assert_eq!(error.exit_code, Some(1));
        assert_eq!(error.cause, expected_cause(1, &stdout, ""));
        let message = error.message();
        assert!(message.contains("Daemon registration ownership could not be verified"));
        assert!(message.contains("daemon.lock is not a directory"));
        assert!(message.contains(state_dir));
        assert!(message.contains("original CLI"));
        assert!(!message.contains("private command output"));
        assert_eq!(std::fs::read_to_string(&lock_file).unwrap(), legacy_owner);
        assert!(fixture.host.current().await.is_some());
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn reports_unknown_nonzero_exits_without_exposing_command_output() {
        let startup = answers(2, "invalid JSON", "private credentials");
        let fixture = agent_fixture(startup, None).await;
        let error = fixture.agent_error::<AgentDeviceStartError>().await;
        assert_eq!(error.reason, "command_failed");
        assert_eq!(error.exit_code, Some(2));
        assert_eq!(
            error.cause,
            expected_cause(2, "invalid JSON", "private credentials")
        );
        let message = error.message();
        assert!(message.contains("exit code 2"));
        assert!(message.contains(&fixture.hub.state_dir));
        assert!(!message.contains("private credentials"));
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn preserves_process_execution_failures_instead_of_waiting_for_a_daemon_file() {
        let startup: Startup = Arc::new(|_| Err(json!({ "message": "missing executable" })));
        let fixture = agent_fixture(startup, None).await;
        let error = fixture.agent_error::<DeviceHostError>().await;
        assert_eq!(error.step, "starting agent tools");
        assert_eq!(error.cause["_tag"], "ProcessSpawnError");
        assert_eq!(
            error.cause["message"],
            format!("Failed to spawn process '{}'", "/node")
        );
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn uses_a_registered_daemon_when_reading_startup_command_output_fails() {
        let startup: Startup = Arc::new(|state_dir| {
            write_daemon(
                state_dir,
                &json!({ "httpPort": 12345, "token": "test-token" }),
            );
            Ok(Output {
                code: 0,
                stdout: Err(json!({ "message": "output read failed after registration" })),
                stderr: String::new(),
            })
        });
        let fixture = agent_fixture(startup, None).await;
        let agent = fixture.agent().await;
        assert_eq!(endpoint(&agent), ("http://127.0.0.1:12345", "test-token"));
        assert_eq!(fixture.agent().await, agent);
        assert!(fixture.releases_sessions().await);
        assert_eq!(fixture.runs_with("devices").len(), 1);
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn starts_the_hub_requiring_a_session_token_and_keeps_the_one_it_prints() {
        let fixture = agent_fixture(answers(0, "", ""), None).await;
        let hub_state_dir = fixture
            .base
            .path()
            .join("userdata")
            .join("device")
            .join("hub");
        assert!(lock(&fixture.hub.spawned_args)[0].contains(&"--require-token".to_string()));
        assert_eq!(
            lock(&fixture.hub.spawned_environments)[0]["EXPO_DEVICE_HUB_STATE_DIR"],
            text(&hub_state_dir)
        );
        let ready = fixture.host.current().await.unwrap();
        assert_eq!(ready.hub.token.as_deref(), Some("hub-token"));
        fixture.host.stop().await;
    }

    #[tokio::test]
    async fn keeps_releasing_agent_sessions_while_a_dead_hub_fails_to_restart_and_after() {
        let startup = registers(json!({ "httpPort": 12345, "token": "test-token" }));
        let fixture = agent_fixture(startup, None).await;
        fixture.agent().await;
        fixture.hub.running.store(false, Ordering::SeqCst);
        fixture.hub.spawn_fails.store(true, Ordering::SeqCst);
        assert!(fixture.host.ensure_ready(no_phase()).await.is_err());
        assert!(fixture.releases_sessions().await);
        fixture.hub.spawn_fails.store(false, Ordering::SeqCst);
        fixture.host.ensure_ready(no_phase()).await.unwrap();
        assert!(fixture.releases_sessions().await);
        fixture.host.stop().await;
    }

    fn daemon_of(pid: u32, version: &str) -> Value {
        json!({
            "httpPort": 12345,
            "token": "previous-token",
            "pid": pid,
            "version": version,
        })
    }

    #[tokio::test]
    async fn stops_a_previous_servers_daemon_with_the_version_it_recorded() {
        let previous = daemon_of(std::process::id(), "0.0.1");
        let fixture = agent_fixture(never_starts(), Some(previous)).await;
        let older_entry = install(
            fixture.base.path(),
            "agent-device",
            "0.0.1",
            "bin/agent-device.mjs",
        );
        fixture.host.stop().await;
        assert_eq!(fixture.runs_with("daemon")[0].args[0], text(&older_entry));
    }

    // regression: #33552 a daemon left by a previous server survived every later graceful quit
    #[tokio::test]
    async fn stops_a_previous_servers_daemon_with_the_current_pin_when_its_version_is_gone() {
        let previous = daemon_of(std::process::id(), "0.0.1");
        let fixture = agent_fixture(never_starts(), Some(previous)).await;
        fixture.host.stop().await;
        let entry = ["node_modules", "agent-device", "bin", "agent-device.mjs"]
            .iter()
            .fold(
                fixture
                    .base
                    .path()
                    .join("tools")
                    .join("agent-device")
                    .join(AGENT_DEVICE_VERSION),
                |path, part| path.join(part),
            );
        assert_eq!(
            fixture.runs_with("daemon")[0].args,
            [
                &text(&entry),
                "daemon",
                "stop",
                "--state-dir",
                &fixture.hub.state_dir
            ]
        );
    }

    #[tokio::test]
    async fn drops_a_dead_daemons_record_without_running_agent_device_when_the_host_stops() {
        // Above the Linux and macOS PID limits, so never a live process.
        let previous = daemon_of(4_194_305, AGENT_DEVICE_VERSION);
        let fixture = agent_fixture(never_starts(), Some(previous)).await;
        fixture.host.stop().await;
        assert!(fixture.runs_with("daemon").is_empty());
        assert!(!fixture.daemon_file().exists());
    }

    #[tokio::test]
    async fn stops_the_agent_daemon_while_the_hub_is_still_shutting_down() {
        let startup = registers(json!({ "httpPort": 12345, "token": "test-token" }));
        let fixture = agent_fixture(startup, None).await;
        fixture.agent().await;
        fixture.hub.hold_exit.store(true, Ordering::SeqCst);
        let host = fixture.host.clone();
        let stopping = tokio::spawn(async move { host.stop().await });
        fixture.hub.daemon_stop_requested.notified().await;
        assert!(!stopping.is_finished());
        assert_eq!(
            fixture.runs_with("daemon")[0].args[1..],
            ["daemon", "stop", "--state-dir", &fixture.hub.state_dir]
        );
        // The supervisor and `stop` both wait for the exit.
        fixture.hub.hold_exit.store(false, Ordering::SeqCst);
        while !stopping.is_finished() {
            fixture.hub.exit.notify_waiters();
            tokio::task::yield_now().await;
        }
        stopping.await.unwrap();
        let hub_state = Path::new(&fixture.hub.state_dir).join("hub.json");
        assert!(!hub_state.exists());
    }

    /// Not in the TS tests, which never let the fake hub exit.
    #[tokio::test]
    async fn restarts_a_hub_that_exits_and_stops_supervising_after_stop() {
        let fixture = agent_fixture(answers(0, "", ""), None).await;
        let mut spawns = fixture.hub.spawns.subscribe();
        fixture.hub.crash.send_replace(1);
        spawns.wait_for(|spawns| *spawns == 2).await.unwrap();
        fixture.host.stop().await;
        assert_eq!(*fixture.hub.spawns.borrow(), 2);
        assert!(fixture.host.current().await.is_none());
    }

    #[tokio::test]
    async fn keeps_local_android_and_ios_available_without_ffmpeg() {
        let base = tempfile::tempdir().unwrap();
        let base_path = text(base.path());
        std::fs::create_dir(base.path().join("bin")).unwrap();
        let xcrun = base.path().join("bin").join("xcrun");
        std::fs::write(&xcrun, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&xcrun, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let sdk = format!("{base_path}/sdk");
        write_sdk(&sdk);
        let avdmanager = Path::new(&sdk).join("cmdline-tools/latest/bin/avdmanager");
        std::fs::create_dir_all(avdmanager.parent().unwrap()).unwrap();
        std::fs::write(avdmanager, "").unwrap();
        // The macOS PATH delimiter would split a Windows drive off its path.
        let path = format!("{base_path}/bin");
        let path = path.strip_prefix("C:").unwrap_or(&path);
        let environment = map(&[("HOME", &base_path), ("PATH", path), ("ANDROID_HOME", &sdk)]);
        let fixture = fixture_host(base, never_starts(), environment, "darwin", false);
        let available = |platform: &str| json!({ "platform": platform, "available": true });
        assert_eq!(
            fixture.host.summary().await.unwrap()["platforms"],
            json!([available("ios"), available("android")])
        );
        for platform in ["android", "ios"] {
            assert_eq!(
                fixture.host.platform_availability(platform).await,
                available(platform)
            );
        }
        assert!(lock(&fixture.hub.runs).is_empty());
        assert_eq!(*fixture.hub.spawns.borrow(), 0);
    }

    #[tokio::test]
    async fn inspects_an_unconfigured_host_without_installing_or_starting_helpers() {
        let base = tempfile::tempdir().unwrap();
        let environment = map(&[("HOME", &text(base.path())), ("PATH", "")]);
        let fixture = fixture_host(base, never_starts(), environment, "linux", true);
        assert!(fixture.host.current().await.is_none());
        let error = fixture
            .host
            .ensure_ready(Arc::new(|_, _| panic!("Must not install without Node")))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("Local device support requires Node.js"));
        assert!(error.contains("Install Node.js"));
        fixture.host.stop().await;
        assert!(!fixture.base.path().join("tools").exists());
        assert!(lock(&fixture.hub.runs).is_empty());
        assert_eq!(*fixture.hub.spawns.borrow(), 0);
    }

    #[test]
    fn describes_what_a_tool_install_replaces() {
        let tool = |installed: Value, running: Value| {
            json!({
                "requiredVersion": "0.26.1",
                "installedVersions": installed,
                "runningVersion": running,
            })
        };
        let message = |tool: Option<&Value>| device_tool_install_message("device hub", tool);
        assert_eq!(message(None), "Installing device hub…");
        assert_eq!(
            message(Some(&tool(json!(["0.9.0", "0.10.0"]), Value::Null))),
            "Updating device hub from 0.10.0 to 0.26.1…"
        );
        assert_eq!(
            message(Some(&tool(json!(["0.9.0"]), json!("0.8.0")))),
            "Updating device hub from 0.8.0 to 0.26.1…"
        );
        assert_eq!(
            message(Some(&tool(json!(["0.26.1"]), Value::Null))),
            "Installing device hub 0.26.1…"
        );
    }
}

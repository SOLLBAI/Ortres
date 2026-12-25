//! Port of `apps/server/src/device/SimlockDeviceHost.ts` lines 205–711: the host that leases
//! devices from a Simlock pool through agent-device.
//!
//! `make` has no finalizer in Rust: whoever makes the host calls its `stop`.

// The service fields mirror the TS callbacks one to one.
#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::{
    AGENT_DEVICE_PATH, CATALOG_TTL_MS, COMMAND_TIMEOUT, GatewayFailureCause, INPUT_PATH, Lease,
    OPEN_TIMEOUT, RENEW_INTERVAL, ResolvedSimlockToken, SavedSimlockToken, catalog_id,
    decode_catalog, decode_cli_failure, decode_session_record, describe_cli_failure,
    describe_gateway_failure, gateway_request, parse_catalog_id, platform_version,
    resolve_simlock_token, status,
};
use crate::device::agent_device_target::{AgentDaemonEndpoint, write_agent_device_config};
use crate::device::device_host::{
    AgentDeviceBinding, DeviceHost, DeviceHostAgentReady, DeviceHostReady, DeviceHubEndpoint,
    DeviceOpenContext, DeviceOperations, HostDevice, HubUpstream,
};
use crate::device::device_hub_operations::HttpClientRequest;
use crate::device::device_service::DeviceError;
use crate::device::eas_device_host::decode_path_segment;
use crate::device::local_device_host::scope::{
    Action, BoxError, DeviceClock, HttpClientFn, PhaseCallback, lock,
};
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::{SettingsSecretUnresolvedError, SettingsSecretValue};

/// How many leases a stop releases at once.
const RELEASE_CONCURRENCY: usize = 4;
const PLATFORMS: [&str; 2] = ["ios", "android"];
/// What the user's own agent-device setup says, which T3's CLI must not follow.
const AGENT_DEVICE_VARIABLES: [&str; 5] = [
    "AGENT_DEVICE_DAEMON_BASE_URL",
    "AGENT_DEVICE_DAEMON_AUTH_TOKEN",
    "AGENT_DEVICE_CONFIG",
    "AGENT_DEVICE_STATE_DIR",
    "AGENT_DEVICE_SESSION",
];

/// `SimlockDeviceHostConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimlockDeviceHostConfig {
    pub id: String,
    pub label: String,
    pub gateway_url: String,
    pub agent_token: SettingsSecretValue,
    pub max_leases: usize,
    pub max_lease_minutes: i64,
}

/// T3's own agent-device CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeviceCli {
    pub node_path: String,
    pub entry_path: String,
}

/// `resolveSimlockToken` with the secrets and environment it reads bound.
pub type ResolveToken = Arc<
    dyn Fn() -> Action<Result<Option<ResolvedSimlockToken>, SettingsSecretUnresolvedError>>
        + Send
        + Sync,
>;

/// What `make` takes from its environment.
pub struct SimlockServices {
    pub http: HttpClientFn,
    /// `ProcessRunner.run`.
    pub run: Arc<
        dyn Fn(ProcessRunInput) -> Action<Result<ProcessRunOutput, ProcessRunError>> + Send + Sync,
    >,
    pub state_dir: PathBuf,
    pub environment: HashMap<String, String>,
    pub resolve_token: ResolveToken,
    /// `agentDeviceCli`: installs T3's agent-device on first use.
    pub agent_device_cli: Arc<dyn Fn() -> Action<Result<AgentDeviceCli, BoxError>> + Send + Sync>,
    pub clock: Arc<dyn DeviceClock>,
    /// A random number from 0 to 0xffffff.
    pub random: Arc<dyn Fn() -> u32 + Send + Sync>,
}

/// The token `config` saved, else this machine's; read on each use, so a rotated or unlocked
/// secret applies without rebuilding the host.
pub fn config_token(
    config: &SimlockDeviceHostConfig,
    secrets: Arc<SecretResolver>,
    environment: HashMap<String, String>,
) -> ResolveToken {
    let saved = SavedSimlockToken {
        gateway_url: config.gateway_url.clone(),
        agent_token: config.agent_token.clone(),
    };
    let environment = Arc::new(environment);
    Arc::new(move || {
        let (secrets, environment) = (Arc::clone(&secrets), Arc::clone(&environment));
        let saved = saved.clone();
        Box::pin(async move {
            let gateway_url = saved.gateway_url.clone();
            resolve_simlock_token(&*secrets, &gateway_url, Some(saved), &environment).await
        })
    })
}

/// A failure that reaches the user as `DeviceHostUnavailableError`.
#[derive(Debug, Clone)]
struct Unavailable {
    reason: String,
    cause: Option<Value>,
}

fn unavailable(reason: impl Into<String>, cause: Option<Value>) -> Unavailable {
    Unavailable {
        reason: reason.into(),
        cause,
    }
}

/// `Schema.Defect` over an `Error`.
fn defect(name: &str, message: &str) -> Value {
    json!({ "name": name, "message": message })
}

fn gateway_defect(cause: &GatewayFailureCause) -> Value {
    match cause {
        GatewayFailureCause::Timeout => defect("TimeoutError", "The request timed out."),
        GatewayFailureCause::StatusCode(code) => {
            defect("HttpClientError", &format!("StatusCode: {code}"))
        }
        GatewayFailureCause::Transport => defect("HttpClientError", "Transport error"),
        GatewayFailureCause::Other => defect("Error", "The answer could not be decoded."),
    }
}

/// `fs.realPath`, without the verbatim prefix `canonicalize` adds on Windows.
async fn real_path(path: &str) -> Option<String> {
    let path = tokio::fs::canonicalize(path).await.ok()?;
    let path = path.to_string_lossy();
    Some(match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
    })
}

/// `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// The device id in `STREAM_PATH`, still encoded.
fn stream_device(hub_path: &str) -> Option<&str> {
    hub_path
        .strip_prefix("/vendor/serve-sim/helper/")?
        .strip_suffix("/stream.avcc")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// The session an agent-device command runs in.
#[derive(Clone)]
struct CliSession {
    session: String,
    config_path: String,
}

impl From<&Lease> for CliSession {
    fn from(lease: &Lease) -> Self {
        Self {
            session: lease.session.clone(),
            config_path: lease.config_path.clone(),
        }
    }
}

#[derive(Default)]
struct HostState {
    /// In the order they opened, as the TS `Map` lists them.
    leases: IndexMap<String, Lease>,
    starting: usize,
    /// Bumped by every stop, so an open that finishes after one returns its lease instead of
    /// keeping it.
    stops: u64,
    catalog: Option<(i64, Vec<HostDevice>)>,
    /// The last answer from the gateway; empty until it gives one.
    platforms: Vec<Value>,
    cli: Option<AgentDeviceCli>,
    ready: bool,
}

struct SimlockHost {
    config: SimlockDeviceHostConfig,
    services: SimlockServices,
    gateway: String,
    agent_device_url: String,
    host_dir: PathBuf,
    agent_environment: HashMap<String, String>,
    state: Mutex<HostState>,
    keep_alive: Mutex<HashMap<String, JoinHandle<()>>>,
}

/// Frees the slot `reserveSlot` took.
struct Slot(Arc<SimlockHost>);

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.0.state).starting -= 1;
    }
}

/// `SimlockDeviceHost.make`.
pub fn make(config: SimlockDeviceHostConfig, services: SimlockServices) -> DeviceHost {
    let gateway = config
        .gateway_url
        .strip_suffix('/')
        .unwrap_or(&config.gateway_url)
        .to_owned();
    let mut agent_environment = services.environment.clone();
    for (name, value) in [
        ("ELECTRON_RUN_AS_NODE", "1"),
        ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1"),
        ("NO_COLOR", "1"),
        ("FORCE_COLOR", "0"),
    ] {
        agent_environment.insert(name.to_owned(), value.to_owned());
    }
    agent_environment.retain(|name, _| !AGENT_DEVICE_VARIABLES.contains(&name.as_str()));
    let host = SimlockHost {
        agent_device_url: format!("{gateway}{AGENT_DEVICE_PATH}"),
        host_dir: services
            .state_dir
            .join("device")
            .join("simlock")
            .join(&config.id),
        gateway,
        agent_environment,
        config,
        services,
        state: Mutex::default(),
        keep_alive: Mutex::default(),
    };
    Arc::new(host).device_host()
}

impl SimlockHost {
    fn unavailable_error(&self, error: Unavailable) -> DeviceError {
        DeviceError::host_unavailable(
            &self.config.id,
            Some(&self.config.label),
            &error.reason,
            error.cause,
        )
    }

    fn launch_failed(&self, device_id: &str, reason: &str, diagnostics: &str) -> DeviceError {
        DeviceError(json!({
            "_tag": "DeviceBootError",
            "hostId": self.config.id,
            "deviceId": device_id,
            "reason": "launch_failed",
            "diagnostics": diagnostics,
            "cause": defect("Error", reason),
        }))
    }

    /// `operationError`.
    fn operation_error(operation: &str, cause: Value) -> DeviceError {
        DeviceError(json!({
            "_tag": "DeviceOperationError",
            "operation": operation,
            "reason": "request_failed",
            "cause": cause,
        }))
    }

    /// The `Unavailable` as the cause of another error.
    fn unavailable_defect(&self, error: &Unavailable) -> Value {
        let message = format!("{} is unavailable: {}", self.config.label, error.reason);
        let mut value = defect("DeviceHostUnavailableError", &message);
        if let Some(cause) = &error.cause {
            value["cause"] = cause.clone();
        }
        value
    }

    async fn current_token(&self) -> Result<String, Unavailable> {
        match (self.services.resolve_token)().await {
            Ok(Some(token)) => Ok(token.agent_token),
            Ok(None) => {
                let label = &self.config.label;
                Err(unavailable(
                    format!("Add an agent token for {label} in Settings."),
                    None,
                ))
            }
            Err(error) => {
                let message = error.message();
                let cause = defect("SettingsSecretUnresolvedError", &message);
                Err(unavailable(message, Some(cause)))
            }
        }
    }

    async fn request(
        &self,
        agent_token: &str,
        method: &str,
        route: &str,
    ) -> Result<Value, GatewayFailureCause> {
        let request = HttpClientRequest {
            method: method.to_owned(),
            url: format!("{}{route}", self.gateway),
            body: (method == "POST").then(|| json!({})),
            bearer_token: Some(agent_token.to_owned()),
        };
        gateway_request(&self.services.http, &*self.services.clock, request).await
    }

    /// Runs T3's own agent-device CLI against the lease's session; its failure message is the
    /// reason.
    async fn agent_device(
        &self,
        session: &CliSession,
        args: &[&str],
        cwd: Option<&str>,
        timeout: std::time::Duration,
    ) -> Result<(), Unavailable> {
        let Some(cli) = lock(&self.state).cli.clone() else {
            return Err(unavailable(
                format!("{} is not ready.", self.config.label),
                None,
            ));
        };
        let mut all = vec![cli.entry_path];
        all.extend(args.iter().map(|arg| (*arg).to_owned()));
        all.extend([
            "--session".to_owned(),
            session.session.clone(),
            "--config".to_owned(),
            session.config_path.clone(),
            "--json".to_owned(),
        ]);
        let input = ProcessRunInput {
            command: cli.node_path,
            args: all,
            cwd: cwd.map(str::to_owned),
            spawn_cwd: None,
            timeout: Some(timeout.as_millis().to_string()),
            env: Some(self.agent_environment.clone()),
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        };
        let result = (self.services.run)(input).await.map_err(|error| {
            let cause = defect("ProcessRunError", &error.to_string());
            unavailable("agent-device could not run.", Some(cause))
        })?;
        if result.code == Some(0) {
            return Ok(());
        }
        let reason = match decode_cli_failure(&result.stdout) {
            Some(failure) => describe_cli_failure(&failure),
            None => {
                let command = args.first().copied().unwrap_or_default();
                let code = result
                    .code
                    .map_or_else(|| "none".to_owned(), |code| code.to_string());
                format!("agent-device {command} failed (exit code {code}).")
            }
        };
        Err(unavailable(reason, None))
    }

    async fn fetch_catalog(&self) -> Result<Vec<HostDevice>, Unavailable> {
        let now = self.services.clock.now_ms();
        if let Some((at, devices)) = &lock(&self.state).catalog
            && now - at < CATALOG_TTL_MS.cast_signed()
        {
            return Ok(devices.clone());
        }
        let agent_token = self.current_token().await?;
        let answer = self.request(&agent_token, "GET", "/v1/catalog").await;
        let decoded = answer
            .and_then(|answer| decode_catalog(&answer).map_err(|_| GatewayFailureCause::Other));
        let decoded = decoded.map_err(|cause| {
            let reason = describe_gateway_failure(&cause, &self.gateway, &self.config.label);
            unavailable(reason, Some(gateway_defect(&cause)))
        })?;
        let mut devices = Vec::new();
        let mut complete = true;
        for entry in &decoded.platforms {
            if !PLATFORMS.contains(&entry.platform.as_str()) {
                continue;
            }
            let before = devices.len();
            for (model, runtimes) in &entry.model_runtimes {
                let class = entry.model_classes.as_ref().and_then(|all| all.get(model));
                let workers = entry.model_workers.as_ref().and_then(|all| all.get(model));
                if runtimes.is_empty()
                    || workers.is_some_and(Vec::is_empty)
                    || class.is_some_and(|class| class != "phone" && class != "tablet")
                {
                    continue;
                }
                devices.push(HostDevice {
                    id: catalog_id(&entry.platform, model),
                    platform: entry.platform.clone(),
                    name: model.clone(),
                    version: platform_version(&entry.platform, runtimes.last().map(String::as_str)),
                    booted: false,
                    physical: false,
                });
            }
            complete &= devices.len() > before;
        }
        // A platform with nothing to offer is usually its workers reconnecting; caching that
        // would hide it for the TTL, so only a catalog with devices on every platform is kept.
        lock(&self.state).catalog =
            (complete && !devices.is_empty()).then(|| (now, devices.clone()));
        Ok(devices)
    }

    async fn load_catalog(&self) -> Result<Vec<HostDevice>, Unavailable> {
        let result = self.fetch_catalog().await;
        let platforms = PLATFORMS.map(|platform| match &result {
            Err(error) => status(platform, false, Some(&error.reason)),
            Ok(devices) if devices.iter().any(|device| device.platform == platform) => {
                status(platform, true, None)
            }
            Ok(_) => {
                let name = if platform == "ios" { "iOS" } else { "Android" };
                let reason = format!("The pool has no {name} devices.");
                status(platform, false, Some(&reason))
            }
        });
        lock(&self.state).platforms = platforms.to_vec();
        result
    }

    async fn forget(&self, lease: &Lease) {
        lock(&self.state).leases.shift_remove(&lease.lease_id);
        // A leftover folder holds nothing that still works.
        let _ = tokio::fs::remove_dir_all(&lease.dir).await;
    }

    /// Ends the lease through its session, or over HTTP when the session is gone.
    async fn release(&self, lease: &Lease) {
        let closed = self
            .agent_device(&lease.into(), &["close"], None, COMMAND_TIMEOUT)
            .await;
        if closed.is_err() {
            let route = format!("/v1/leases/{}", encode_uri_component(&lease.lease_id));
            if let Err(cause) = self.request(&lease.token, "DELETE", &route).await {
                let lease_id = &lease.lease_id;
                tracing::warn!(%lease_id, ?cause, "Could not release Simlock lease");
            }
        }
        self.forget(lease).await;
    }

    /// Renews until the lease ends on its own or reaches its maximum age, then releases it.
    async fn renew_loop(&self, lease: &Lease) {
        let clock = &self.services.clock;
        let deadline = clock.now_ms() + self.config.max_lease_minutes * 60_000;
        let route = format!("/v1/leases/{}/renew", encode_uri_component(&lease.lease_id));
        let lease_id = &lease.lease_id;
        loop {
            let left = u64::try_from(deadline - clock.now_ms()).unwrap_or(0);
            let left = std::time::Duration::from_millis(left);
            clock.sleep(left.min(RENEW_INTERVAL)).await;
            if clock.now_ms() >= deadline {
                break;
            }
            match self.request(&lease.token, "POST", &route).await {
                Ok(_) => {}
                // Simlock ended it (lease_lost, an agent's close, or its TTL): stop listing it.
                Err(GatewayFailureCause::StatusCode(404)) => return self.forget(lease).await,
                Err(cause) => tracing::warn!(%lease_id, ?cause, "Could not renew Simlock lease"),
            }
        }
        tracing::info!(%lease_id, "Releasing Simlock lease at its maximum age");
        self.release(lease).await;
    }

    fn keep_renewing(self: &Arc<Self>, lease: Lease) {
        let this = Arc::clone(self);
        let mut keep_alive = lock(&self.keep_alive);
        let lease_id = lease.lease_id.clone();
        let task = tokio::spawn(async move {
            this.renew_loop(&lease).await;
            lock(&this.keep_alive).remove(&lease.lease_id);
        });
        if let Some(replaced) = keep_alive.insert(lease_id, task) {
            replaced.abort();
        }
    }

    fn reserve_slot(self: &Arc<Self>) -> Result<Slot, DeviceError> {
        let mut state = lock(&self.state);
        let max = self.config.max_leases;
        if state.leases.len() + state.starting >= max {
            let devices = if max == 1 { "device" } else { "devices" };
            let reason = format!(
                "{} is limited to {max} {devices} at once. Close one in the Device panel first.",
                self.config.label
            );
            return Err(self.unavailable_error(unavailable(reason, None)));
        }
        state.starting += 1;
        Ok(Slot(Arc::clone(self)))
    }

    /// Opens a session on the pool and returns its lease id. `cancelled` resolves when the caller
    /// goes away.
    async fn open_lease(
        self: &Arc<Self>,
        device: &HostDevice,
        context: Option<DeviceOpenContext>,
        cancelled: oneshot::Receiver<()>,
    ) -> Result<String, DeviceError> {
        let Some(target) = parse_catalog_id(&device.id) else {
            let reason = "This Simlock device is no longer leased. Open it again from the list.";
            return Err(self.launch_failed(&device.id, reason, reason));
        };
        let suffix = format!("{:06x}", (self.services.random)());
        let dir = self.host_dir.join(&suffix);
        let session = CliSession {
            session: format!("t3-{suffix}"),
            config_path: dir.join("agent-device.json").to_string_lossy().into_owned(),
        };
        let agent_token = self
            .current_token()
            .await
            .map_err(|error| self.unavailable_error(error))?;
        let endpoint = AgentDaemonEndpoint {
            base_url: self.agent_device_url.clone(),
            token: agent_token.clone(),
            state_dir: Some(dir.to_string_lossy().into_owned()),
        };
        write_agent_device_config(Path::new(&session.config_path), &endpoint)
            .await
            .map_err(|error| {
                let cause = defect("Error", &error.to_string());
                let reason = "Could not write the agent-device config.";
                self.unavailable_error(unavailable(reason, Some(cause)))
            })?;
        // agent-device ties installs to the directory that opened the session.
        let workspace = context
            .and_then(|context| context.workspace_root)
            .filter(|root| !root.is_empty());
        let install_directory = match workspace {
            Some(root) => real_path(&root).await,
            None => None,
        };
        let install_directory =
            install_directory.unwrap_or_else(|| dir.to_string_lossy().into_owned());
        let stops_at_open = lock(&self.state).stops;

        let open = async {
            let connect = [
                "connect",
                "proxy",
                "--daemon-base-url",
                self.agent_device_url.as_str(),
            ];
            self.agent_device(&session, &connect, None, COMMAND_TIMEOUT)
                .await?;
            let (platform, model) = (target.platform.as_str(), target.model.as_str());
            let args = ["open", "--platform", platform, "--device", model];
            self.agent_device(&session, &args, Some(&install_directory), OPEN_TIMEOUT)
                .await?;
            let record = dir
                .join("remote-connections")
                .join(format!("{}.json", session.session));
            let record = tokio::fs::read_to_string(record)
                .await
                .map_err(|error| error.to_string())
                .and_then(|record| decode_session_record(&record))
                .map_err(|error| {
                    let cause = defect("Error", &error);
                    unavailable("agent-device recorded no Simlock lease.", Some(cause))
                })?;
            let lease = Lease {
                lease_id: record.lease_id,
                platform: target.platform.clone(),
                name: target.model.clone(),
                version: device.version.clone(),
                session: session.session.clone(),
                dir: dir.to_string_lossy().into_owned(),
                config_path: session.config_path.clone(),
                install_directory: install_directory.clone(),
                token: agent_token.clone(),
            };
            let mut state = lock(&self.state);
            if state.stops != stops_at_open {
                let reason = "Device support stopped while the device was opening.";
                return Err(unavailable(reason, None));
            }
            state.leases.insert(lease.lease_id.clone(), lease.clone());
            drop(state);
            Ok::<_, Unavailable>(lease)
        };
        let opened = tokio::select! {
            biased;
            _ = cancelled => Err(unavailable("Opening the device was cancelled.", None)),
            opened = open => opened,
        };
        match opened {
            Ok(lease) => {
                let lease_id = lease.lease_id.clone();
                self.keep_renewing(lease);
                Ok(lease_id)
            }
            Err(error) => {
                // A failed or interrupted open may still hold a lease: close the session either
                // way.
                let _ = self
                    .agent_device(&session, &["close"], None, COMMAND_TIMEOUT)
                    .await;
                let _ = tokio::fs::remove_dir_all(&dir).await;
                let diagnostics = ortres_shared::string::truncate(&error.reason, 1_997);
                Err(self.launch_failed(&device.id, &error.reason, &diagnostics))
            }
        }
    }

    async fn boot(
        self: Arc<Self>,
        device: HostDevice,
        context: Option<DeviceOpenContext>,
    ) -> Result<String, BoxError> {
        if lock(&self.state).leases.contains_key(&device.id) {
            return Ok(device.id);
        }
        let slot = self.reserve_slot()?;
        // Dropped with this future, which tells the task its caller went away; the task then
        // still closes the session it may have opened.
        let (_caller, cancelled) = oneshot::channel();
        let open = tokio::spawn(async move {
            let _slot = slot;
            self.open_lease(&device, context, cancelled).await
        });
        Ok(open.await??)
    }

    fn lease_for(&self, device_id: &str) -> Option<Lease> {
        lock(&self.state).leases.get(device_id).cloned()
    }

    async fn stop_renewing(&self, lease_id: &str) {
        let task = lock(&self.keep_alive).remove(lease_id);
        if let Some(task) = task {
            task.abort();
            // An aborted task only reports that it was aborted.
            let _ = task.await;
        }
    }

    async fn screenshot(&self, device_id: &str) -> Result<Vec<u8>, DeviceError> {
        let failed = |cause| Self::operation_error("screenshot", cause);
        let Some(lease) = self.lease_for(device_id) else {
            return Err(failed(defect("Error", "The Simlock lease has ended")));
        };
        let name = format!("screenshot-{:x}.png", (self.services.random)());
        let file = Path::new(&lease.dir).join(name);
        let target = file.to_string_lossy();
        let args = ["screenshot", &*target];
        self.agent_device(&(&lease).into(), &args, None, COMMAND_TIMEOUT)
            .await
            .map_err(|error| failed(self.unavailable_defect(&error)))?;
        let png = tokio::fs::read(&file).await;
        let _ = tokio::fs::remove_file(&file).await;
        png.map_err(|error| failed(defect("Error", &error.to_string())))
    }

    async fn list(&self) -> Result<Value, DeviceError> {
        let mut devices = self
            .load_catalog()
            .await
            .map_err(|error| Self::operation_error("list", self.unavailable_defect(&error)))?;
        let state = lock(&self.state);
        devices.extend(state.leases.values().map(|lease| HostDevice {
            id: lease.lease_id.clone(),
            platform: lease.platform.clone(),
            name: lease.name.clone(),
            version: lease.version.clone(),
            booted: true,
            physical: false,
        }));
        let devices: Vec<Value> = devices
            .iter()
            .map(|device| {
                json!({
                    "id": device.id,
                    "platform": device.platform,
                    "name": device.name,
                    "version": device.version,
                    "booted": device.booted,
                    "physical": device.physical,
                })
            })
            .collect();
        Ok(json!({ "devices": devices }))
    }

    fn agent_endpoint(&self, device_id: &str) -> Result<AgentDeviceBinding, DeviceError> {
        let Some(lease) = self.lease_for(device_id) else {
            let ended = unavailable("This Simlock lease has ended.", None);
            return Err(self.unavailable_error(ended));
        };
        Ok(AgentDeviceBinding {
            base_url: self.agent_device_url.clone(),
            token: lease.token,
            agent_device_id: None,
            session: Some(lease.session),
            state_dir: Some(lease.dir),
            install_directory: Some(lease.install_directory),
        })
    }

    /// The client speaks serve-sim to every Simlock lease: its AVCC stream and its input socket
    /// map to the lease's own stream and input routes, which take the agent token.
    fn upstream(&self, hub_path: &str, search: &[(String, String)]) -> Option<HubUpstream> {
        let (device_id, route) = match stream_device(hub_path) {
            Some(id) => (decode_path_segment(id)?, "stream"),
            None if hub_path == INPUT_PATH => {
                let (_, id) = search.iter().find(|(name, _)| name == "device")?;
                (id.clone(), "input")
            }
            None => return None,
        };
        let lease = self.lease_for(&device_id)?;
        let lease_id = encode_uri_component(&lease.lease_id);
        let authorization = format!("Bearer {}", lease.token);
        Some(HubUpstream {
            url: format!("{}/v1/leases/{lease_id}/{route}", self.gateway),
            headers: BTreeMap::from([("authorization".to_owned(), authorization)]),
            protocols: Vec::new(),
        })
    }

    async fn stop_all(&self) {
        lock(&self.state).stops += 1;
        let renewing: Vec<String> = lock(&self.keep_alive).keys().cloned().collect();
        for lease_id in renewing {
            self.stop_renewing(&lease_id).await;
        }
        let leases: Vec<Lease> = lock(&self.state).leases.values().cloned().collect();
        let releases: Vec<_> = leases.iter().map(|lease| self.release(lease)).collect();
        futures::StreamExt::for_each_concurrent(
            futures::stream::iter(releases),
            RELEASE_CONCURRENCY,
            |release| release,
        )
        .await;
    }

    fn device_operations(self: &Arc<Self>) -> DeviceOperations {
        let (list, boot, shutdown) = (Arc::clone(self), Arc::clone(self), Arc::clone(self));
        let (screenshot, agent) = (Arc::clone(self), Arc::clone(self));
        DeviceOperations {
            list: Arc::new(move || {
                let this = Arc::clone(&list);
                Box::pin(async move { Ok(this.list().await?) })
            }),
            boot: Arc::new(move |device, context| {
                Box::pin(Arc::clone(&boot).boot(device, context))
            }),
            attach: Arc::new(|_| Box::pin(async { Ok(()) })),
            shutdown: Arc::new(move |device: Value| {
                let this = Arc::clone(&shutdown);
                Box::pin(async move {
                    let id = device.get("id").and_then(Value::as_str).unwrap_or_default();
                    if let Some(lease) = this.lease_for(id) {
                        this.stop_renewing(id).await;
                        this.release(&lease).await;
                    }
                    Ok(())
                })
            }),
            screenshot: Arc::new(move |device: HostDevice| {
                let this = Arc::clone(&screenshot);
                Box::pin(async move { Ok(this.screenshot(&device.id).await?) })
            }),
            agent_endpoint: Some(Arc::new(move |device_id: String| {
                let this = Arc::clone(&agent);
                Box::pin(async move { Ok(this.agent_endpoint(&device_id)?) })
            })),
            ends_devices: true,
        }
    }

    /// The host once `ensureReady` has run.
    fn current(self: &Arc<Self>) -> Option<DeviceHostReady> {
        let node_path = {
            let state = lock(&self.state);
            state.cli.clone().filter(|_| state.ready)?.node_path
        };
        let upstream = Arc::clone(self);
        Some(DeviceHostReady {
            node_path,
            release_agent_session: None,
            hub: DeviceHubEndpoint {
                origin: self.gateway.clone(),
                token: None,
            },
            devices: self.device_operations(),
            upstream: Some(Arc::new(move |hub_path: String, search| {
                let this = Arc::clone(&upstream);
                Box::pin(async move { Ok(this.upstream(&hub_path, &search)) })
            })),
            // Simlock relays only simctl, adb, and devicectl, and only to a lease's owner.
            run: Arc::new(|_, _, _| {
                Box::pin(async {
                    Ok(json!({
                        "stdout": "",
                        "stderr": "Simlock devices cannot run host commands.",
                        "code": 127,
                    }))
                })
            }),
            helpers: json!({ "serveSimAxSettings": null, "serveSimCli": null }),
        })
    }

    async fn ensure_ready(
        self: &Arc<Self>,
        on_phase: PhaseCallback,
    ) -> Result<DeviceHostReady, BoxError> {
        if let Some(ready) = self.current() {
            return Ok(ready);
        }
        // A missing token or unreachable gateway does not stop readiness: listing and opening
        // devices say what is wrong instead.
        on_phase("installing", None).await;
        let cli = (self.services.agent_device_cli)().await?;
        {
            let mut state = lock(&self.state);
            state.cli = Some(cli);
            state.ready = true;
        }
        self.current().ok_or_else(|| {
            let reason = format!("{} is not ready.", self.config.label);
            self.unavailable_error(unavailable(reason, None)).into()
        })
    }

    async fn platform_availability(&self, platform: &str) -> Value {
        // A failure is in `platforms` too.
        let _ = self.load_catalog().await;
        let state = lock(&self.state);
        let mut found = state.platforms.iter();
        found
            .find(|candidate| candidate["platform"] == platform)
            .cloned()
            .unwrap_or_else(|| status(platform, false, None))
    }

    fn summary(&self) -> Value {
        json!({
            "id": self.config.id,
            "label": self.config.label,
            "kind": "simlock",
            "platforms": lock(&self.state).platforms,
            "hubInstalled": true,
            "agentDeviceInstalled": true,
        })
    }

    fn device_host(self: Arc<Self>) -> DeviceHost {
        let (summary, availability) = (Arc::clone(&self), Arc::clone(&self));
        let (ready, agent_ready) = (Arc::clone(&self), Arc::clone(&self));
        let (current, stop) = (Arc::clone(&self), Arc::clone(&self));
        DeviceHost {
            id: self.config.id.clone(),
            label: self.config.label.clone(),
            summary: Arc::new(move || {
                let this = Arc::clone(&summary);
                Box::pin(async move { Ok(this.summary()) })
            }),
            inspect: None,
            platform_availability: Arc::new(move |platform: String| {
                let this = Arc::clone(&availability);
                Box::pin(async move { this.platform_availability(&platform).await })
            }),
            ensure_ready: Arc::new(move |on_phase| {
                let this = Arc::clone(&ready);
                Box::pin(async move { this.ensure_ready(on_phase).await })
            }),
            ensure_agent_ready: Arc::new(move |on_phase| {
                let this = Arc::clone(&agent_ready);
                Box::pin(async move {
                    let ready = this.ensure_ready(on_phase).await?;
                    Ok(DeviceHostAgentReady {
                        node_path: ready.node_path,
                        release_agent_session: ready.release_agent_session,
                        hub: ready.hub,
                        devices: ready.devices,
                        run: ready.run,
                        helpers: ready.helpers,
                        upstream: ready.upstream,
                        agent_device: None,
                    })
                })
            }),
            current: Arc::new(move || {
                let this = Arc::clone(&current);
                Box::pin(async move { this.current() })
            }),
            stop_agent: Arc::new(|| Box::pin(async {})),
            stop: Arc::new(move || {
                let this = Arc::clone(&stop);
                Box::pin(async move { this.stop_all().await })
            }),
        }
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod host_tests;

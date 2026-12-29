#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/device/DeviceService.ts` lines 1–458: the shared types, and the state
//! `makeWithHosts` starts with. The operations on that state are the rest of the file. Summaries,
//! sessions and inputs are the JSON of their contracts.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt as _, ready};
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::device_host::{
    AgentDeviceEndpoint, DeviceHost, DeviceHostError, DeviceHostReady, DeviceOpenContext,
};
use super::ssh_device_host::{
    SshDeviceHostConfig, is_ssh_connect_error, is_ssh_windows_host_error,
};

mod closing;
mod errors;
pub mod live;
pub mod make;
pub mod probe_errors;
mod ready;
pub mod rpc;

pub const DEVICE_HUB_ROUTE_PREFIX: &str = "/api/device-hub";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_ssh_command_error(error: &Value) -> bool {
    text(error, "_tag") == Some("SshCommandError")
}

fn ssh_probe_failure_message(error: &DeviceHostError) -> String {
    let message = |error: &Value| text(error, "message").unwrap_or_default().to_owned();
    if is_ssh_connect_error(&error.cause) {
        return message(&error.cause);
    }
    let windows = is_ssh_windows_host_error(&error.cause).then_some(&error.cause);
    let cause = match windows {
        Some(windows) => &windows["cause"],
        None => &error.cause,
    };
    let exit_code = cause["exitCode"].as_f64();
    let exit_code = exit_code.filter(|_| is_ssh_command_error(cause));
    let exit_code = exit_code.filter(|code| (1.0..=254.0).contains(code) || *code == 9009.0);
    let Some(exit_code) = exit_code else {
        return "Could not connect to this host over SSH.".to_owned();
    };

    // Only the known bootstrap diagnostic is safe to expose as Node guidance.
    let stderr = text(cause, "stderr").unwrap_or_default();
    if exit_code == 1.0
        && stderr
            .split('\n')
            .any(|line| js_trim(line) == "Node is missing from the non-interactive SSH PATH")
    {
        return "Connected over SSH, but Node is not on this host's PATH for non-interactive SSH commands.".to_owned();
    }
    if let Some(windows) = windows {
        return message(windows);
    }

    format!("Connected over SSH, but the device host check failed (exit code {exit_code}).")
}

fn is_toolchain_install_error(error: &Value) -> bool {
    text(error, "_tag") == Some("DeviceToolchainInstallError")
}

fn actionable_host_failure(error: &DeviceHostError) -> Option<String> {
    if error.step == "probe" {
        return Some(ssh_probe_failure_message(error));
    }
    if is_toolchain_install_error(&error.cause)
        && text(&error.cause, "reason") == Some("npm_not_found")
    {
        return text(&error.cause, "message").map(str::to_owned);
    }
    None
}

/// `DeviceError` (`packages/contracts`): one of its tagged errors, as JSON. The device modules
/// each have their own structs for these errors.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceError(pub Value);

impl DeviceError {
    /// `DeviceHostUnavailableError`.
    pub fn host_unavailable(
        host_id: &str,
        host_label: Option<&str>,
        reason: &str,
        cause: Option<Value>,
    ) -> Self {
        let mut error = json!({ "_tag": "DeviceHostUnavailableError", "hostId": host_id });
        if let Some(host_label) = host_label {
            error["hostLabel"] = json!(host_label);
        }
        error["reason"] = json!(reason);
        if let Some(cause) = cause {
            error["cause"] = cause;
        }
        Self(error)
    }

    pub fn tag(&self) -> &str {
        text(&self.0, "_tag").unwrap_or_default()
    }
}

impl fmt::Display for DeviceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for DeviceError {}

/// `DeviceScreenshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceScreenshot {
    pub device: Value,
    pub png: Vec<u8>,
}

/// `DeviceReadiness`.
#[derive(Clone)]
pub struct DeviceReadiness {
    pub host_id: String,
    pub ready: DeviceHostReady,
}

/// `DeviceAgentReadiness`.
#[derive(Clone)]
pub struct DeviceAgentReadiness {
    pub readiness: DeviceReadiness,
    /// `None` when each device has its own daemon; see `DeviceOperations::agent_endpoint`.
    pub agent_device: Option<AgentDeviceEndpoint>,
}

/// `DeviceHostName`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceHostName {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

fn host_name(host: &DeviceHostName) -> String {
    match &host.label {
        Some(label) => label.clone(),
        None => format!("host {}", host.id),
    }
}

fn host_names(hosts: &[DeviceHostName]) -> String {
    let names: Vec<String> = hosts.iter().map(host_name).collect();
    names.join(", ")
}

/// `DeviceHostAmbiguousError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "_tag",
    rename_all = "camelCase",
    rename = "DeviceHostAmbiguousError"
)]
pub struct DeviceHostAmbiguousError {
    pub device_id: String,
    pub hosts: Vec<DeviceHostName>,
}

impl fmt::Display for DeviceHostAmbiguousError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (device_id, hosts) = (&self.device_id, host_names(&self.hosts));
        write!(
            formatter,
            "Device {device_id} is on more than one host: {hosts}."
        )
    }
}

impl std::error::Error for DeviceHostAmbiguousError {}

/// `DeviceOnOtherHostError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "_tag",
    rename_all = "camelCase",
    rename = "DeviceOnOtherHostError"
)]
pub struct DeviceOnOtherHostError {
    pub device_id: String,
    pub host: DeviceHostName,
    pub hosts: Vec<DeviceHostName>,
}

impl fmt::Display for DeviceOnOtherHostError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (device_id, host) = (&self.device_id, host_name(&self.host));
        let hosts = host_names(&self.hosts);
        write!(
            formatter,
            "Device {device_id} is not on {host}. It is on {hosts}."
        )
    }
}

impl std::error::Error for DeviceOnOtherHostError {}

/// How `locateDevice` and `locateSession` fail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum LocateError {
    Ambiguous(DeviceHostAmbiguousError),
    OnOtherHost(DeviceOnOtherHostError),
}

/// What `agentTarget` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTarget {
    pub agent_device_id: Option<String>,
    pub session: String,
    pub args: Vec<String>,
    pub install_directory: Option<String>,
}

type Answer<'a, T, E = DeviceError> = BoxFuture<'a, Result<T, E>>;

/// `DeviceService`. An operation's `input` is the JSON of its contract.
pub trait DeviceService: Send + Sync {
    fn test_host(&self, config: SshDeviceHostConfig) -> Answer<'_, Value>;
    /// Who an Expo credential signs in as and which Expo projects it can run sessions under.
    /// Fails with a `DeviceEasAccountError`.
    fn eas_account(&self, input: Value) -> Answer<'_, Value, Value>;
    /// Who a Simlock agent token is; without a gateway or token, this machine's agent-device's.
    /// Fails with a `DeviceSimlockIdentityError`.
    fn simlock_identity(&self, input: Value) -> Answer<'_, Value, Value>;
    /// The agent-device flags that reach the device: its config and session, and the id
    /// agent-device selects it by, which can differ from its id here.
    fn agent_target(
        &self,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
    ) -> Answer<'_, AgentTarget>;
    /// The command agents run for one agent-device session; it is removed when the session ends.
    /// `None` when the session closed before it could be bound.
    fn agent_launcher(
        &self,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
        target_args: &[String],
    ) -> Answer<'_, Option<String>>;
    /// The `DeviceServiceState`.
    fn state(&self) -> Value;
    fn subscribe(&self) -> mpsc::UnboundedReceiver<Value>;
    fn configure(&self, input: Value) -> Answer<'_, Value>;
    fn list(&self) -> Answer<'_, Value>;
    /// `tool` is "hub" or "agent".
    fn update_tool(&self, tool: &str) -> Answer<'_, Value>;
    fn inspect(&self) -> BoxFuture<'_, Value>;
    fn retry_host(&self, host_id: &str) -> Answer<'_, Value>;
    /// The `DeviceSession`.
    fn open(&self, input: Value, context: Option<DeviceOpenContext>) -> Answer<'_, Value>;
    fn close(&self, input: Value) -> Answer<'_, ()>;
    fn shutdown(&self, input: Value) -> Answer<'_, ()>;
    fn detail(&self, input: Value) -> Answer<'_, Value>;
    fn action(&self, input: Value) -> Answer<'_, Value>;
    fn screenshot(&self, host_id: Option<&str>, device_id: &str) -> Answer<'_, DeviceScreenshot>;
    /// The device an id names in the last listing. Ids are unique per host, not across hosts (an
    /// Android AVD name can exist on two), so a `host_id` decides, and without one the id has to
    /// be on a single host.
    fn locate_device(
        &self,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<Option<Value>, LocateError>;
    /// As `locate_device`, among the devices a thread has open.
    fn locate_session(
        &self,
        thread_id: &str,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<Option<Value>, LocateError>;
    fn readiness(&self, host_id: Option<&str>) -> Answer<'_, DeviceReadiness>;
    fn readiness_if_supported(&self, host_id: Option<&str>) -> Answer<'_, Option<DeviceReadiness>>;
    fn agent_readiness_if_supported(
        &self,
        host_id: Option<&str>,
    ) -> Answer<'_, Option<DeviceAgentReadiness>>;
    fn current_readiness(&self, host_id: Option<&str>) -> BoxFuture<'_, Option<DeviceReadiness>>;
    fn sessions_for_thread(&self, thread_id: &str) -> Vec<Value>;
}

/// `ServiceState`.
#[derive(Debug, Clone, PartialEq)]
struct ServiceState {
    state: Value,
}

/// `AgentDeviceLaunchers`.
pub trait AgentDeviceLaunchers: Send + Sync {
    fn bind(&self, session: &str, target_args: &[String]) -> Answer<'_, String>;
    /// Removes every launcher whose session is not in `live`.
    fn prune<'a>(&'a self, live: &'a HashSet<String>) -> BoxFuture<'a, ()>;
    /// Ends the agent-device session behind a launcher, which releases its claim on the device.
    /// `None` when these launchers cannot.
    fn release(&self, launcher: &str) -> Option<BoxFuture<'_, ()>>;
}

/// The hosts by id, which the live service changes with the settings.
pub type Hosts = Arc<Mutex<IndexMap<String, DeviceHost>>>;

/// `DeviceService.testHost`.
pub type TestHost = Arc<
    dyn Fn(SshDeviceHostConfig) -> BoxFuture<'static, Result<Value, DeviceError>> + Send + Sync,
>;

/// `configureAgent`'s `endpoint`.
pub use super::agent_device_target::AgentDaemonEndpoint as ConfiguredAgentEndpoint;

/// `makeWithHosts`' `configureAgent`: a host id, its endpoint, and a device id.
pub type ConfigureAgent = Arc<
    dyn Fn(
            String,
            ConfiguredAgentEndpoint,
            Option<String>,
        ) -> BoxFuture<'static, Result<String, DeviceError>>
        + Send
        + Sync,
>;

/// `makeWithHosts`' `installTool`, for "hub" or "agent".
pub type InstallTool =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), DeviceError>> + Send + Sync>;

/// `ServerSettingsService.getSettings`: the decoded settings, or the `ServerSettingsError`.
pub type GetSettings = Arc<dyn Fn() -> BoxFuture<'static, Result<Value, Value>> + Send + Sync>;

/// `ServerSettingsService.updateSettings`: takes the patch.
pub type UpdateSettings = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<(), Value>> + Send + Sync>;

/// `easAccount` or `simlockIdentity`, which only the live service has.
pub type CheckAccount =
    Arc<dyn Fn(Value) -> BoxFuture<'static, Result<Value, Value>> + Send + Sync>;

/// What `makeWithHosts` takes. An absent `test_host` or `configure_agent` always fails.
pub struct MakeWithHostsInput {
    pub get_settings: GetSettings,
    pub update_settings: UpdateSettings,
    pub hosts: Hosts,
    pub test_host: Option<TestHost>,
    pub configure_agent: Option<ConfigureAgent>,
    pub install_tool: Option<InstallTool>,
    pub launchers: Option<Arc<dyn AgentDeviceLaunchers>>,
    pub eas_account: Option<CheckAccount>,
    pub simlock_identity: Option<CheckAccount>,
    /// No Node server runs beside this one, so what is ours may not start `node -e`.
    pub is_without_node: bool,
}

/// What `readDeviceSettings` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeviceSettings {
    enabled: bool,
    agent_access_enabled: bool,
    onboarding_completed: bool,
}

/// The variables of `makeWithHosts` that its operations share.
pub struct MakeWithHosts {
    get_settings: GetSettings,
    update_settings: UpdateSettings,
    hosts: Hosts,
    test_host: TestHost,
    is_without_node: bool,
    configure_agent: ConfigureAgent,
    install_tool: Option<InstallTool>,
    launchers: Option<Arc<dyn AgentDeviceLaunchers>>,
    lifecycle_lock: tokio::sync::Mutex<()>,
    state_pub_sub: Mutex<Vec<mpsc::UnboundedSender<Value>>>,
    published_hosts: Mutex<IndexMap<String, DeviceHost>>,
    state_ref: Mutex<ServiceState>,
    launcher_lock: tokio::sync::Mutex<()>,
    /// Launchers bound since startup, by agent-device session.
    bound_launchers: Mutex<HashMap<String, String>>,
    /// Launchers on a session the host leases to every thread; the host ends it, not a retiring
    /// thread.
    host_session_launchers: Mutex<HashSet<String>>,
    /// Why the last listing of a host was incomplete, by host.
    discovery_details: Mutex<HashMap<String, String>>,
    eas_account: Option<CheckAccount>,
    simlock_identity: Option<CheckAccount>,
}

async fn read_device_settings(get_settings: &GetSettings) -> Result<DeviceSettings, DeviceError> {
    let settings = get_settings().await.map_err(|cause| {
        DeviceError(json!({
            "_tag": "DeviceOperationError",
            "operation": "settings",
            "reason": "settings_failed",
            "cause": cause,
        }))
    })?;
    let on = |key: &str| settings.get(key).and_then(Value::as_bool) == Some(true);
    Ok(DeviceSettings {
        enabled: on("enableDeviceSupport"),
        agent_access_enabled: on("enableAgentDeviceAccess"),
        onboarding_completed: on("deviceOnboardingCompleted"),
    })
}

/// `makeWithHosts`, up to the operations. Fails with a [`DeviceError`] when the settings cannot be
/// read, or as a host's `summary` does.
pub async fn make_with_hosts(input: MakeWithHostsInput) -> Result<MakeWithHosts, BoxError> {
    let initial_settings = read_device_settings(&input.get_settings).await?;
    let hosts = input
        .hosts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut initial_hosts = Vec::new();
    for host in hosts.values() {
        initial_hosts.push(host.summary().await?);
    }
    let test_host = input.test_host.unwrap_or_else(|| {
        Arc::new(|host: SshDeviceHostConfig| {
            let reason = "SSH probing is unavailable in this device service.";
            let error = DeviceError::host_unavailable(&host.id, Some(&host.label), reason, None);
            ready(Err(error)).boxed()
        })
    });
    let configure_agent = input.configure_agent.unwrap_or_else(|| {
        Arc::new(|host_id: String, _, _| {
            let reason = "Agent configuration is unavailable in this device service.";
            let error = DeviceError::host_unavailable(&host_id, None, reason, None);
            ready(Err(error)).boxed()
        })
    });
    let state = json!({
        "supportsHostRetry": true,
        "supportsToolUpdate": input.install_tool.is_some(),
        "supportsToolInspection": true,
        "supportsEasHosts": true,
        "supportsSimlockHosts": true,
        "hosts": initial_hosts,
        "hostStatus": if initial_settings.enabled { "idle" } else { "disabled" },
        "hostStatuses": {},
        "devices": [],
        "sessions": [],
        "onboardingCompleted": initial_settings.onboarding_completed,
        "agentAccessEnabled": initial_settings.agent_access_enabled,
        "hubBasePath": DEVICE_HUB_ROUTE_PREFIX,
        "revision": 0,
    });
    Ok(MakeWithHosts {
        get_settings: input.get_settings,
        update_settings: input.update_settings,
        hosts: input.hosts,
        is_without_node: input.is_without_node,
        test_host,
        configure_agent,
        install_tool: input.install_tool,
        launchers: input.launchers,
        lifecycle_lock: tokio::sync::Mutex::default(),
        state_pub_sub: Mutex::default(),
        published_hosts: Mutex::new(hosts),
        state_ref: Mutex::new(ServiceState { state }),
        launcher_lock: tokio::sync::Mutex::default(),
        bound_launchers: Mutex::default(),
        host_session_launchers: Mutex::default(),
        discovery_details: Mutex::default(),
        eas_account: input.eas_account,
        simlock_identity: input.simlock_identity,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod make_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod service_tests;
#[cfg(test)]
#[path = "start_tests.rs"]
mod start_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_hosts;

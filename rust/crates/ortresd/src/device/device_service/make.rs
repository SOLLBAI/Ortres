#![allow(dead_code)]

//! Port of `apps/server/src/device/DeviceService.ts` lines 1270–1707: the live service, whose
//! hosts follow the settings.
//!
//! Rust has no scopes: [`LiveDeviceService::close`] ends what the TypeScript finalizers do.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::BoxStream;
use indexmap::IndexMap;
use ortres_shared::node_runtime::{
    HostProcess, NodeRuntimeFeature, NodeRuntimeUnavailableError, node_runtime_unavailable_message,
    resolve_node_executable,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::closing::DeviceServiceWithHosts;
use super::errors::device_error;
use super::probe_errors::{defect, probe_error};
use super::ready::{items, locked};
use super::{
    AgentDeviceLaunchers, Answer, BoxError, CheckAccount, ConfigureAgent, ConfiguredAgentEndpoint,
    DeviceError, DeviceService, GetSettings, Hosts, InstallTool, MakeWithHostsInput, TestHost,
    UpdateSettings, text,
};
use crate::device::agent_device_launcher::ARGUMENT as LAUNCHER_ARGUMENT;
use crate::device::agent_device_shim::{
    LauncherProgram, agent_device_close_outcome, bind_agent_device_launcher,
    ensure_agent_device_shim, launcher_file, prune_agent_device_launchers,
};
use crate::device::agent_device_target::{agent_device_config_path, write_agent_device_config};
use crate::device::device_host::{DeviceHost, DeviceHostError};
use crate::device::device_toolchain::{
    DeviceToolchainInstallError, ensure_agent_device, ensure_device_hub,
};
use crate::device::eas_device_host::reserve_slot::{EasSessionOptions, EasSessions};
use crate::device::eas_device_host::{
    EasDeviceHost, EasDeviceHostConfig, resolve_saved_expo_credential,
};
use crate::device::expo_api::{self, resolve_expo_credential};
use crate::device::local_device_host::scope::{
    DeviceClock, HttpClientFn, LOCAL_DEVICE_HOST_ID, LOCAL_DEVICE_HOST_LABEL,
    ReleaseAgentDeviceSession, WaitForHttpReady,
};
use crate::device::local_ssh_device_host::remote_ssh_device_hosts;
use crate::device::simlock_device_host::open_lease::{
    self, AgentDeviceCli, SimlockDeviceHostConfig, SimlockServices, config_token,
};
use crate::device::simlock_device_host::{
    ResolvedSimlockToken, SavedSimlockToken, resolve_simlock_token,
};
use crate::device::ssh_device_host::{self, SshDeviceHostConfig, SshDeviceHostOptions, unhealthy};
use crate::device_eas_account::check_account;
use crate::device_simlock_identity::{check_token, no_token_reason, requested_gateway};
use crate::device_test_host::{DeviceTestHost, is_this_machine};
use crate::process_runner::{ProcessRunInput, ProcessRunner};
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::{
    SettingsSecretValue, is_secret_reference, require_settings_secret,
};

/// How many removed hosts close at once.
const CLOSE_CONCURRENCY: usize = 4;

/// A host made from the settings.
struct ConfiguredHost {
    host: DeviceHost,
    /// Closes the host's scope, which can end more than its `stop` does.
    close: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

impl ConfiguredHost {
    /// A host whose `stop` is its whole finalizer.
    fn stopping(host: DeviceHost) -> Self {
        let stop = Arc::clone(&host.stop);
        Self {
            host,
            close: Arc::new(move || stop()),
        }
    }
}

/// What `make` takes from its environment.
pub struct DeviceServiceServices {
    pub local_host: DeviceHost,
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    /// `ServerConfig.stateDir`.
    pub state_dir: PathBuf,
    pub process: HostProcess,
    /// This executable, where it runs the agent-device launchers in place of Node.
    pub own_launcher: Option<String>,
    pub home: String,
    pub runner: Arc<ProcessRunner>,
    /// `getSettings`: saved secrets are in their fields.
    pub get_settings: GetSettings,
    pub update_settings: UpdateSettings,
    /// `subscribeChanges`: the settings after each change from now on.
    pub settings_changes: BoxStream<'static, Value>,
    pub secrets: Arc<SecretResolver>,
    pub ssh: DeviceTestHost,
    pub http: HttpClientFn,
    pub expo_http: expo_api::HttpClientFn,
    pub wait_for_http_ready: WaitForHttpReady,
    pub release_agent_device_session: ReleaseAgentDeviceSession,
    pub clock: Arc<dyn DeviceClock>,
}

/// The services everything here shares.
struct Shared {
    base_dir: String,
    state_dir: PathBuf,
    process: HostProcess,
    own_launcher: Option<String>,
    home: String,
    runner: Arc<ProcessRunner>,
    get_settings: GetSettings,
    secrets: Arc<SecretResolver>,
    ssh: DeviceTestHost,
    http: HttpClientFn,
    expo_http: expo_api::HttpClientFn,
    wait_for_http_ready: WaitForHttpReady,
    release_agent_device_session: ReleaseAgentDeviceSession,
    clock: Arc<dyn DeviceClock>,
}

/// `Schema.Defect` over an `Error`.
fn error_defect(name: &str, message: &str) -> Value {
    json!({ "name": name, "message": message })
}

/// A `DeviceToolchainInstallError` as the `cause` of another error.
pub(super) fn install_error_value(error: &DeviceToolchainInstallError) -> Value {
    let mut value = json!({
        "_tag": "DeviceToolchainInstallError",
        "message": error.message(),
        "tool": error.tool,
        "step": error.step,
    });
    if let Some(exit_code) = error.exit_code {
        value["exitCode"] = json!(exit_code);
    }
    if let Some(reason) = &error.reason {
        value["reason"] = json!(reason);
    }
    if let Some(cause) = &error.cause {
        value["cause"] = cause.clone();
    }
    value
}

fn local_host_unavailable(reason: &str, cause: Value) -> DeviceError {
    let label = Some(LOCAL_DEVICE_HOST_LABEL);
    DeviceError::host_unavailable(LOCAL_DEVICE_HOST_ID, label, reason, Some(cause))
}

/// A decoded `SettingsSecretValue`.
fn secret_value(value: Option<&Value>) -> SettingsSecretValue {
    match value.and_then(is_secret_reference) {
        Some(reference) => SettingsSecretValue::Reference(reference),
        None => {
            let literal = value.and_then(Value::as_str).unwrap_or_default();
            SettingsSecretValue::Literal(literal.to_owned())
        }
    }
}

fn is_empty_secret(value: &SettingsSecretValue) -> bool {
    matches!(value, SettingsSecretValue::Literal(literal) if literal.is_empty())
}

fn find_host(settings: &Value, hosts: &str, id: &str) -> Option<Value> {
    let mut hosts = items(settings, hosts).iter();
    hosts.find(|host| host["id"] == id).cloned()
}

impl Shared {
    fn state_dir(&self) -> String {
        self.state_dir.to_string_lossy().into_owned()
    }

    fn node_executable(&self) -> Result<String, NodeRuntimeUnavailableError> {
        resolve_node_executable(NodeRuntimeFeature::DeviceAutomation, None, &self.process)
    }

    /// `configureAgent`: the config file agent-device connects to the host's daemon with.
    async fn configure_agent(
        &self,
        host_id: &str,
        endpoint: &ConfiguredAgentEndpoint,
        device_id: Option<&str>,
    ) -> Result<String, DeviceError> {
        let file = agent_device_config_path(&self.state_dir, host_id, device_id);
        let written = write_agent_device_config(&file, endpoint).await;
        written.map_err(|error| {
            let cause = error_defect("PlatformError", &error.to_string());
            DeviceError::operation("configure agent", "settings_failed", cause)
        })?;
        Ok(file.to_string_lossy().into_owned())
    }

    /// `agentCli`: Node, and T3's agent-device, installed on first use.
    async fn agent_cli(&self) -> Result<(String, String), DeviceError> {
        let node = self.node_executable().map_err(|error| {
            let reason = node_runtime_unavailable_message(NodeRuntimeFeature::DeviceAutomation);
            let cause = error_defect("NodeRuntimeUnavailableError", &error.to_string());
            local_host_unavailable(&reason, cause)
        })?;
        let tool = ensure_agent_device(&self.base_dir, &self.runner).await;
        let tool = tool.map_err(|error| {
            let cause = defect(&install_error_value(&error));
            DeviceError::operation("install agent CLI", "command_failed", cause)
        })?;
        Ok((node, tool.entry_path))
    }

    /// `installTool`, for "hub" or "agent".
    async fn install_tool(&self, tool: &str) -> Result<(), DeviceError> {
        let installed = if tool == "hub" {
            ensure_device_hub(&self.base_dir, &self.runner).await
        } else {
            ensure_agent_device(&self.base_dir, &self.runner).await
        };
        installed.map(drop).map_err(|error| {
            let reason = match error.reason.as_deref() {
                Some("npm_not_found") => "package_manager_missing",
                _ => "command_failed",
            };
            let cause = defect(&install_error_value(&error));
            let mut failed = DeviceError::operation("update device tool", reason, cause);
            // npm's stderr can carry registry credentials; expose only the reason and exit code.
            if let Some(exit_code) = error.exit_code {
                failed.0["exitCode"] = json!(exit_code);
            }
            failed
        })
    }

    async fn test_host(
        &self,
        local_host: &DeviceHost,
        config: &SshDeviceHostConfig,
    ) -> Result<Value, DeviceError> {
        if is_this_machine(&self.ssh.ssh, &self.ssh.addresses().await, config).await {
            let summary = local_host.summary().await;
            return summary.map_err(|error| device_error("probe host", &error));
        }
        let probed = ssh_device_host::probe(&self.ssh.ssh, config, None).await;
        probed.map_err(|error| probe_error(config, &error))
    }

    /// `simlockAgentCli`.
    async fn simlock_agent_cli(&self, host_id: &str) -> Result<AgentDeviceCli, BoxError> {
        let node_path = self.node_executable()?;
        let tool = ensure_agent_device(&self.base_dir, &self.runner).await;
        let tool = tool.map_err(|error| DeviceHostError {
            host_id: host_id.to_owned(),
            step: "installing agent tools".to_owned(),
            cause: install_error_value(&error),
        })?;
        let entry_path = tool.entry_path;
        Ok(AgentDeviceCli {
            node_path,
            entry_path,
        })
    }

    async fn eas_account(&self, input: &Value) -> Result<Value, String> {
        let saved = match text(input, "hostId") {
            Some(id) => {
                let settings = (self.get_settings)().await;
                let settings = settings.map_err(|error| {
                    let message = text(&error, "message").map(str::to_owned);
                    message.unwrap_or_else(|| "Could not read the saved token.".to_owned())
                })?;
                find_host(&settings, "easDeviceHosts", id)
            }
            None => None,
        };
        let saved = saved.as_ref().and_then(|host| host.get("accessToken"));
        let token = secret_value(input.get("accessToken").or(saved));
        let token = require_settings_secret(&*self.secrets, token).await;
        let token = token.map_err(|error| error.message())?;
        let credential = resolve_expo_credential(&token, &self.process.environment, &self.home);
        let credential = credential.map_err(|error| error.to_string())?;
        check_account(Arc::clone(&self.expo_http), credential).await
    }

    async fn simlock_identity(&self, input: &Value) -> Result<Value, String> {
        let environment = &self.process.environment;
        let gateway_url = requested_gateway(text(input, "gatewayUrl"), environment)?;
        let saved = match text(input, "hostId") {
            Some(id) => {
                let settings = (self.get_settings)().await;
                let settings =
                    settings.map_err(|_| "Could not read the saved token.".to_owned())?;
                find_host(&settings, "simlockDeviceHosts", id)
            }
            None => None,
        };
        let entered = secret_value(input.get("agentToken"));
        let token = if is_empty_secret(&entered) {
            let saved = saved.map(|host| SavedSimlockToken {
                gateway_url: text(&host, "gatewayUrl").unwrap_or_default().to_owned(),
                agent_token: secret_value(host.get("agentToken")),
            });
            let has_saved_token =
                matches!(&saved, Some(saved) if !is_empty_secret(&saved.agent_token));
            let resolved =
                resolve_simlock_token(&*self.secrets, &gateway_url, saved, environment).await;
            let resolved = resolved.map_err(|error| error.message())?;
            resolved.ok_or_else(|| no_token_reason(has_saved_token).to_owned())?
        } else {
            let entered = require_settings_secret(&*self.secrets, entered).await;
            ResolvedSimlockToken {
                agent_token: entered.map_err(|error| error.message())?,
                source: "entered",
            }
        };
        check_token(&self.http, &gateway_url, &token).await
    }
}

/// The launchers under the state directory.
struct Launchers(Arc<Shared>);

impl Launchers {
    async fn close_session(&self, launcher: &str) {
        let shared = &self.0;
        let node = match shared.node_executable() {
            Ok(node) => node,
            Err(cause) => {
                tracing::warn!(launcher, %cause, "Could not end the agent-device session");
                return;
            }
        };
        let folder = Path::new(launcher).parent().unwrap_or(Path::new(""));
        let program = LauncherProgram {
            node: &node,
            own: shared.own_launcher.as_deref(),
        };
        let mut args = vec![launcher_file(folder, &program), "close".to_owned()];
        if program.own.is_some() {
            args.insert(0, LAUNCHER_ARGUMENT.to_owned());
        }
        let command = program.own.unwrap_or(program.node).to_owned();
        let mut environment = shared.process.environment.clone();
        environment.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
        let result = shared.runner.run(ProcessRunInput {
            command,
            args,
            cwd: None,
            spawn_cwd: None,
            timeout: Some("15 seconds".to_owned()),
            env: Some(environment),
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: Some("timedOutResult".to_owned()),
        });
        match result.await {
            Ok(result) => {
                let code = result.code.map(i64::from);
                let outcome = agent_device_close_outcome(code, &result.stderr, result.timed_out);
                if outcome == "failed" || outcome == "timed-out" {
                    let start = result.stderr.char_indices().rev().nth(499);
                    let stderr = &result.stderr[start.map_or(0, |(index, _)| index)..];
                    tracing::warn!(
                        launcher,
                        outcome,
                        stderr,
                        "Could not end the agent-device session"
                    );
                }
            }
            Err(cause) => {
                tracing::warn!(launcher, %cause, "Could not end the agent-device session");
            }
        }
    }
}

impl AgentDeviceLaunchers for Launchers {
    fn bind(&self, session: &str, target_args: &[String]) -> Answer<'_, String> {
        let (session, target_args) = (session.to_owned(), target_args.to_vec());
        let bind = async move {
            let (node, entry_path) = self.0.agent_cli().await?;
            let (state_dir, platform) = (self.0.state_dir(), &self.0.process.platform);
            let program = LauncherProgram {
                node: &node,
                own: self.0.own_launcher.as_deref(),
            };
            let target_args: Vec<&str> = target_args.iter().map(String::as_str).collect();
            // The unbound launcher stays current for agents that still call it with flags.
            let bound = ensure_agent_device_shim(&entry_path, &state_dir, platform, &program)
                .and_then(|_| {
                    bind_agent_device_launcher(
                        &entry_path,
                        &state_dir,
                        &session,
                        &target_args,
                        platform,
                        &program,
                    )
                });
            bound.map_err(|error| {
                let reason = "Could not prepare the agent-device launcher.";
                local_host_unavailable(reason, error_defect("PlatformError", &error))
            })
        };
        bind.boxed()
    }

    fn prune<'a>(&'a self, live: &'a HashSet<String>) -> BoxFuture<'a, ()> {
        async move { prune_agent_device_launchers(&self.0.state_dir(), live) }.boxed()
    }

    // Best effort: an unreachable host fails fast in the launcher's connection check, and the
    // launcher goes either way. Only a failed or timed-out close can leave the device claimed.
    fn release(&self, launcher: &str) -> Option<BoxFuture<'_, ()>> {
        let launcher = launcher.to_owned();
        Some(async move { self.close_session(&launcher).await }.boxed())
    }
}

/// A configured host with the config it was made from.
struct Configured {
    config: Value,
    close: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    /// Work that ends with the host.
    task: Option<JoinHandle<()>>,
}

impl Configured {
    async fn close(self) {
        if let Some(task) = self.task {
            task.abort();
        }
        (self.close)().await;
    }
}

fn unchanged(current: &Value, previous: &Value) -> bool {
    if current["kind"] == "ssh" && previous["kind"] == "ssh" {
        let same = |key: &str| current.get(key) == previous.get(key);
        return ["label", "target", "port", "identityFile"]
            .into_iter()
            .all(same);
    }
    current == previous
}

/// Each kind has its own settings list; an id two lists share stays the first one's.
pub(super) fn configured_hosts(settings: &Value) -> Vec<Value> {
    let is_simlock_on = settings["simlockDeviceHostsEnabled"] == true;
    let lists = [
        ("deviceHosts", "ssh", true),
        ("easDeviceHosts", "eas", true),
        ("simlockDeviceHosts", "simlock", is_simlock_on),
    ];
    let mut hosts: Vec<Value> = Vec::new();
    for (list, kind, _) in lists.into_iter().filter(|(_, _, is_on)| *is_on) {
        for host in items(settings, list) {
            if hosts.iter().any(|existing| existing["id"] == host["id"]) {
                continue;
            }
            let mut host = host.clone();
            host["kind"] = json!(kind);
            hosts.push(host);
        }
    }
    hosts
}

fn simlock_config(host: &Value) -> SimlockDeviceHostConfig {
    let field = |key: &str| text(host, key).unwrap_or_default().to_owned();
    let max_leases = host["maxLeases"].as_u64();
    let max_leases = max_leases.and_then(|leases| usize::try_from(leases).ok());
    SimlockDeviceHostConfig {
        id: field("id"),
        label: field("label"),
        gateway_url: field("gatewayUrl"),
        agent_token: secret_value(host.get("agentToken")),
        max_leases: max_leases.unwrap_or(2),
        max_lease_minutes: host["maxLeaseMinutes"].as_i64().unwrap_or(60),
    }
}

fn eas_config(host: &Value) -> EasDeviceHostConfig {
    let field = |key: &str| text(host, key).map(str::to_owned);
    EasDeviceHostConfig {
        id: field("id").unwrap_or_default(),
        label: field("label").unwrap_or_default(),
        app_id: field("appId"),
        max_session_minutes: host["maxSessionMinutes"].as_i64().unwrap_or(30),
        idle_minutes: host["idleMinutes"].as_i64().unwrap_or(10),
        max_concurrent_sessions: host["maxConcurrentSessions"].as_u64().unwrap_or(2),
    }
}

/// A random number from 0 to 0xffffff.
fn random() -> u32 {
    getrandom::u32().unwrap_or_default() & 0x00ff_ffff
}

struct Live {
    shared: Arc<Shared>,
    service: DeviceServiceWithHosts,
    hosts: Hosts,
    configured: Mutex<IndexMap<String, Configured>>,
}

impl Live {
    fn make_ssh_host(&self, config: SshDeviceHostConfig) -> DeviceHost {
        let shared = &self.shared;
        let (agents, host_id) = (Arc::clone(shared), config.id.clone());
        let (service, status_host_id) = (self.service.clone(), config.id.clone());
        let options = SshDeviceHostOptions {
            services: shared.ssh.ssh.clone(),
            http: Arc::clone(&shared.http),
            wait_for_http_ready: Arc::clone(&shared.wait_for_http_ready),
            release_agent_device_session: Arc::clone(&shared.release_agent_device_session),
            clock: Arc::clone(&shared.clock),
            on_ready: Arc::new(move |ready| {
                let (agents, host_id) = (Arc::clone(&agents), host_id.clone());
                Box::pin(async move {
                    let Some(daemon) = ready.agent_device else {
                        return Ok(());
                    };
                    let endpoint = ConfiguredAgentEndpoint {
                        base_url: daemon.base_url,
                        token: daemon.token,
                        state_dir: None,
                    };
                    let configured = agents.configure_agent(&host_id, &endpoint, None).await;
                    configured.map(drop).map_err(|error| {
                        let mut cause = error.0.clone();
                        cause["message"] = json!(error.message());
                        DeviceHostError {
                            host_id,
                            step: "configuring agent access".to_owned(),
                            cause,
                        }
                    })
                })
            }),
            on_status: Arc::new(move |status, detail| {
                let (service, host_id) = (service.clone(), status_host_id.clone());
                let detail = detail
                    .filter(|detail| !detail.is_empty())
                    .map(str::to_owned);
                let status = status.to_owned();
                Box::pin(async move {
                    let detail = detail.as_deref();
                    service.set_host_status(&host_id, &status, detail).await;
                })
            }),
        };
        unhealthy::make(config, options)
    }

    fn make_simlock_host(&self, host: &Value) -> DeviceHost {
        let shared = &self.shared;
        let config = simlock_config(host);
        let environment = shared.process.environment.clone();
        let secrets = Arc::clone(&shared.secrets);
        let (runner, cli, id) = (
            Arc::clone(&shared.runner),
            Arc::clone(shared),
            config.id.clone(),
        );
        let services = SimlockServices {
            http: Arc::clone(&shared.http),
            run: Arc::new(move |input| {
                let runner = Arc::clone(&runner);
                Box::pin(async move { runner.run(input).await })
            }),
            state_dir: shared.state_dir.clone(),
            resolve_token: config_token(&config, secrets, environment.clone()),
            environment,
            agent_device_cli: Arc::new(move || {
                let (cli, id) = (Arc::clone(&cli), id.clone());
                Box::pin(async move { cli.simlock_agent_cli(&id).await })
            }),
            clock: Arc::clone(&shared.clock),
            random: Arc::new(random),
        };
        open_lease::make(config, services)
    }

    fn make_eas_host(&self, host: &Value) -> ConfiguredHost {
        let shared = &self.shared;
        let credential = resolve_saved_expo_credential(
            Arc::clone(&shared.secrets),
            secret_value(host.get("accessToken")),
            shared.process.environment.clone(),
            shared.home.clone(),
        );
        let http = Arc::clone(&shared.expo_http);
        let state = EasDeviceHost::make(eas_config(host), shared.state_dir(), http, credential);
        let clock = Arc::clone(&shared.clock);
        let options = EasSessionOptions {
            now_ms: Arc::new(move || u64::try_from(clock.now_ms()).unwrap_or_default()),
            random: Arc::new(random),
            node_path: shared.process.executable_path.clone(),
        };
        let sessions = EasSessions::new(Arc::new(state), options);
        ConfiguredHost {
            host: sessions.device_host(),
            close: Arc::new(move || {
                let sessions = Arc::clone(&sessions);
                async move { sessions.close().await }.boxed()
            }),
        }
    }

    /// Makes `host` and adds it to the hosts. Held under the lifecycle lock.
    async fn add(&self, host: Value) -> Result<(), DeviceError> {
        let id = text(&host, "id").unwrap_or_default().to_owned();
        let mut task = None;
        let made = match host["kind"].as_str() {
            // Closing it releases the host's leases back to the pool.
            Some("simlock") => {
                let instance = self.make_simlock_host(&host);
                let settings = super::read_device_settings(&self.shared.get_settings).await?;
                // Ask the gateway now, so a refused token shows in Settings before anyone opens a
                // device.
                if settings.enabled {
                    let (service, instance) = (self.service.clone(), instance.clone());
                    task = Some(tokio::spawn(async move {
                        instance.platform_availability("ios").await;
                        let _permit = service.lifecycle_lock().await;
                        if let Err(error) = service.refresh_hosts().await {
                            tracing::warn!(%error, "could not refresh the device hosts");
                        }
                    }));
                }
                ConfiguredHost::stopping(instance)
            }
            // Closing it stops the host's running sessions, so a changed limit or token never
            // leaves a billed session behind.
            Some("eas") => self.make_eas_host(&host),
            _ => match serde_json::from_value(host.clone()) {
                Ok(config) => ConfiguredHost::stopping(self.make_ssh_host(config)),
                Err(error) => {
                    tracing::warn!(%error, id, "ignored an unreadable SSH device host");
                    return Ok(());
                }
            },
        };
        locked(&self.hosts).insert(id.clone(), made.host);
        let configured = Configured {
            config: host,
            close: made.close,
            task,
        };
        locked(&self.configured).insert(id, configured);
        Ok(())
    }

    async fn reconcile(&self, configured_hosts: Vec<Value>) -> Result<(), DeviceError> {
        let addresses = Arc::new(self.shared.ssh.addresses().await);
        let is_local = |host: &Value| {
            let config = serde_json::from_value::<SshDeviceHostConfig>(host.clone());
            let (shared, addresses) = (Arc::clone(&self.shared), Arc::clone(&addresses));
            async move {
                match config {
                    Ok(config) => is_this_machine(&shared.ssh.ssh, &addresses, &config).await,
                    Err(_) => false,
                }
            }
        };
        let is_ssh = |host: &Value| host["kind"] == "ssh";
        let next = remote_ssh_device_hosts(configured_hosts, is_ssh, is_local).await;
        let removed = {
            let _permit = self.service.lifecycle_lock().await;
            let removed: Vec<(String, Configured)> = {
                let mut configured = locked(&self.configured);
                let is_gone = |id: &String, previous: &Configured| {
                    !next
                        .iter()
                        .any(|host| host["id"] == id.as_str() && unchanged(host, &previous.config))
                };
                let gone = configured.iter().filter(|(id, host)| is_gone(id, host));
                let gone: Vec<String> = gone.map(|(id, _)| id.clone()).collect();
                let removed = gone.into_iter().filter_map(|id| {
                    locked(&self.hosts).shift_remove(&id);
                    configured.shift_remove_entry(&id)
                });
                removed.collect()
            };
            if !removed.is_empty() {
                self.service.refresh_hosts().await?;
            }
            removed
        };
        let has_removed = !removed.is_empty();
        // Stop old writers before deleting config files or publishing replacements, without
        // blocking healthy hosts.
        let closing = removed.into_iter().map(|(id, host)| async move {
            host.close().await;
            let file = agent_device_config_path(&self.shared.state_dir, &id, None);
            // Best effort: a host that never had an agent has no file.
            let _ = tokio::fs::remove_file(file).await;
        });
        let closing: Vec<BoxFuture<'_, ()>> = closing.map(FutureExt::boxed).collect();
        let closing = futures::stream::iter(closing).buffer_unordered(CLOSE_CONCURRENCY);
        closing.collect::<()>().await;

        let _permit = self.service.lifecycle_lock().await;
        let mut added = false;
        for host in next {
            let id = text(&host, "id").unwrap_or_default();
            if locked(&self.configured).contains_key(id) {
                continue;
            }
            added = true;
            self.add(host).await?;
        }
        // Refresh again after removed hosts closed so a late status write from an old host cannot
        // linger.
        if added || has_removed {
            self.service.refresh_hosts().await?;
        }
        Ok(())
    }
}

/// `make`'s service, and what follows the settings for it.
pub struct LiveDeviceService {
    live: Arc<Live>,
    ending: Arc<Notify>,
    following: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl LiveDeviceService {
    pub fn service(&self) -> &DeviceServiceWithHosts {
        &self.live.service
    }

    /// The finalizers: stops following the settings, then closes every configured host.
    pub async fn close(&self) {
        self.ending.notify_one();
        if let Some(following) = self.following.lock().await.take()
            && let Err(error) = following.await
        {
            tracing::warn!(%error, "following the device settings failed");
        }
        let configured = std::mem::take(&mut *locked(&self.live.configured));
        let closing = futures::stream::iter(configured.into_values().map(Configured::close));
        closing
            .buffer_unordered(CLOSE_CONCURRENCY)
            .collect::<()>()
            .await;
    }
}

pub async fn make(services: DeviceServiceServices) -> Result<LiveDeviceService, BoxError> {
    let mut changes = services.settings_changes;
    let local_host = services.local_host;
    let shared = Arc::new(Shared {
        base_dir: services.base_dir,
        state_dir: services.state_dir,
        process: services.process,
        own_launcher: services.own_launcher,
        home: services.home,
        runner: services.runner,
        get_settings: services.get_settings,
        secrets: services.secrets,
        ssh: services.ssh,
        http: services.http,
        expo_http: services.expo_http,
        wait_for_http_ready: services.wait_for_http_ready,
        release_agent_device_session: services.release_agent_device_session,
        clock: services.clock,
    });
    let initial = IndexMap::from([(local_host.id.clone(), local_host.clone())]);
    let hosts: Hosts = Arc::new(Mutex::new(initial));

    let agents = Arc::clone(&shared);
    let configure_agent: ConfigureAgent = Arc::new(move |host_id, endpoint, device_id| {
        let agents = Arc::clone(&agents);
        let configure = async move {
            let device_id = device_id.as_deref();
            agents.configure_agent(&host_id, &endpoint, device_id).await
        };
        configure.boxed()
    });
    let tools = Arc::clone(&shared);
    let install_tool: InstallTool = Arc::new(move |tool| {
        let tools = Arc::clone(&tools);
        async move { tools.install_tool(&tool).await }.boxed()
    });
    let probes = Arc::clone(&shared);
    let test_host: TestHost = Arc::new(move |config| {
        let (probes, local_host) = (Arc::clone(&probes), local_host.clone());
        async move { probes.test_host(&local_host, &config).await }.boxed()
    });
    let accounts = Arc::clone(&shared);
    let eas_account: CheckAccount = Arc::new(move |input| {
        let accounts = Arc::clone(&accounts);
        let check = async move {
            let account = accounts.eas_account(&input).await;
            account.map_err(|reason| json!({ "_tag": "DeviceEasAccountError", "reason": reason }))
        };
        check.boxed()
    });
    let identities = Arc::clone(&shared);
    let simlock_identity: CheckAccount = Arc::new(move |input| {
        let identities = Arc::clone(&identities);
        let check = async move {
            let identity = identities.simlock_identity(&input).await;
            identity
                .map_err(|reason| json!({ "_tag": "DeviceSimlockIdentityError", "reason": reason }))
        };
        check.boxed()
    });
    let service = DeviceServiceWithHosts::make(MakeWithHostsInput {
        get_settings: Arc::clone(&shared.get_settings),
        update_settings: services.update_settings,
        hosts: Arc::clone(&hosts),
        test_host: Some(test_host),
        configure_agent: Some(configure_agent),
        install_tool: Some(install_tool),
        launchers: Some(Arc::new(Launchers(Arc::clone(&shared)))),
        eas_account: Some(eas_account),
        simlock_identity: Some(simlock_identity),
        is_without_node: shared.own_launcher.is_some(),
    });
    let live = Arc::new(Live {
        shared,
        service: service.await?,
        hosts,
        configured: Mutex::default(),
    });

    let settings = (live.shared.get_settings)().await;
    let settings =
        settings.map_err(|cause| DeviceError::operation("settings", "settings_failed", cause))?;
    live.reconcile(configured_hosts(&settings)).await?;
    let ending = Arc::new(Notify::new());
    let (follower, ended) = (Arc::clone(&live), Arc::clone(&ending));
    let following = tokio::spawn(async move {
        loop {
            // Only waiting is interrupted, so a host is never left half made or half closed.
            let settings = tokio::select! {
                biased;
                () = ended.notified() => break,
                settings = changes.next() => settings,
            };
            let Some(settings) = settings else { break };
            if let Err(error) = follower.reconcile(configured_hosts(&settings)).await {
                tracing::warn!(%error, "could not apply the device host settings");
            }
        }
    });
    Ok(LiveDeviceService {
        live,
        ending,
        following: tokio::sync::Mutex::new(Some(following)),
    })
}

/// `stateStream`: the state now, then every change.
pub fn state_stream(service: &dyn DeviceService) -> BoxStream<'static, Value> {
    // Subscribe before reading so no change is lost.
    let subscription = service.subscribe();
    let initial = futures::stream::iter([service.state()]);
    let changes = futures::stream::unfold(subscription, |mut subscription| async move {
        Some((subscription.recv().await?, subscription))
    });
    initial.chain(changes).boxed()
}

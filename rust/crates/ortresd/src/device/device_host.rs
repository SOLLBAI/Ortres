#![allow(dead_code)]
// Service fields mirror the TS callbacks one to one; naming each type adds nothing.
#![allow(clippy::type_complexity)]

use serde_json::Value;

/// `DeviceHostError` (Schema.TaggedError "DeviceHostError").
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceHostError {
    pub host_id: String,
    pub step: String,
    pub cause: Value,
}

impl DeviceHostError {
    pub fn message(&self) -> String {
        format!("Device host {} failed while {}.", self.host_id, self.step)
    }
}

impl std::fmt::Display for DeviceHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DeviceHostError {}

/// `DeviceHostTimeoutError` (Schema.TaggedError "DeviceHostTimeoutError").
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceHostTimeoutError {
    pub host_id: String,
    pub timeout_ms: f64,
}

impl DeviceHostTimeoutError {
    pub fn message(&self) -> String {
        format!(
            "Device host {} did not start agent tools within {} ms.",
            self.host_id, self.timeout_ms
        )
    }
}

impl std::fmt::Display for DeviceHostTimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DeviceHostTimeoutError {}

/// `AgentDeviceStartError` (Schema.TaggedError "AgentDeviceStartError").
/// `reason` is one of "daemon_lock_not_directory", "daemon_registration_unproven",
/// "daemon_retirement_unconfirmed", or "command_failed".
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDeviceStartError {
    pub host_id: String,
    pub state_dir: String,
    pub exit_code: Option<i64>,
    pub reason: String,
    pub cause: Value,
}

impl AgentDeviceStartError {
    pub fn message(&self) -> String {
        let exit = match self.exit_code {
            None => String::new(),
            Some(exit_code) => format!(" (exit code {exit_code})"),
        };
        let detail = match self.reason.as_str() {
            "daemon_lock_not_directory" => {
                "Daemon registration ownership could not be verified: daemon.lock is not a directory."
            }
            "daemon_registration_unproven" => {
                "Daemon registration ownership could not be verified."
            }
            "daemon_retirement_unconfirmed" => "Daemon replacement could not be confirmed.",
            _ => "The AgentDevice startup command failed.",
        };
        let recovery = match self.reason.as_str() {
            "command_failed" => format!("Inspect daemon diagnostics in {}.", self.state_dir),
            _ => format!(
                "Inspect daemon.lock and daemon diagnostics in {}. Stop older clients and daemons with their original CLI before manually repairing retained state.",
                self.state_dir
            ),
        };
        format!("Agent tools failed to start{exit}. {detail} {recovery}")
    }
}

impl std::fmt::Display for AgentDeviceStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for AgentDeviceStartError {}

/// `DeviceHubEndpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceHubEndpoint {
    pub origin: String,
    pub token: Option<String>,
}

/// `AgentDeviceEndpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeviceEndpoint {
    pub base_url: String,
    pub token: String,
    pub entry_path: String,
}

/// `DeviceOpenContext`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceOpenContext {
    pub workspace_root: Option<String>,
}

/// `AgentDaemonEndpoint` (Pick<AgentDeviceEndpoint, "baseUrl" | "token">).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDaemonEndpoint {
    pub base_url: String,
    pub token: String,
}

/// `AgentDeviceBinding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeviceBinding {
    pub base_url: String,
    pub token: String,
    pub agent_device_id: Option<String>,
    pub session: Option<String>,
    pub state_dir: Option<String>,
    pub install_directory: Option<String>,
}

/// `HubUpstream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubUpstream {
    pub url: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub protocols: Vec<String>,
}

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use crate::device::device_hub_operations::HostDevice;

type ActionFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;
type PhaseCallback = Arc<dyn Fn(&str, Option<&str>) -> ActionFuture<()> + Send + Sync>;

/// Discovery and lifecycle for the devices a ready host can run.
#[derive(Clone)]
pub struct DeviceOperations {
    pub list: Arc<dyn Fn() -> ActionFuture<Result<Value, BoxError>> + Send + Sync>,
    pub boot: Arc<
        dyn Fn(HostDevice, Option<DeviceOpenContext>) -> ActionFuture<Result<String, BoxError>>
            + Send
            + Sync,
    >,
    pub attach: Arc<dyn Fn(HostDevice) -> ActionFuture<Result<(), BoxError>> + Send + Sync>,
    pub shutdown: Arc<dyn Fn(Value) -> ActionFuture<Result<(), BoxError>> + Send + Sync>,
    pub screenshot:
        Arc<dyn Fn(HostDevice) -> ActionFuture<Result<Vec<u8>, BoxError>> + Send + Sync>,
    pub agent_endpoint: Option<
        Arc<dyn Fn(String) -> ActionFuture<Result<AgentDeviceBinding, BoxError>> + Send + Sync>,
    >,
    pub ends_devices: bool,
}

impl DeviceOperations {
    pub async fn list(&self) -> Result<Value, BoxError> {
        (self.list)().await
    }

    pub async fn boot(
        &self,
        device: &HostDevice,
        context: Option<DeviceOpenContext>,
    ) -> Result<String, BoxError> {
        (self.boot)(device.clone(), context).await
    }

    pub async fn attach(&self, device: &HostDevice) -> Result<(), BoxError> {
        (self.attach)(device.clone()).await
    }

    pub async fn shutdown(&self, device: Value) -> Result<(), BoxError> {
        (self.shutdown)(device).await
    }

    pub async fn screenshot(&self, device: &HostDevice) -> Result<Vec<u8>, BoxError> {
        (self.screenshot)(device.clone()).await
    }

    pub async fn agent_endpoint(
        &self,
        device_id: &str,
    ) -> Option<Result<AgentDeviceBinding, BoxError>> {
        let agent_endpoint = self.agent_endpoint.as_ref()?;
        Some(agent_endpoint(device_id.to_owned()).await)
    }
}

#[derive(Clone)]
pub struct DeviceHostReady {
    pub node_path: String,
    pub release_agent_session:
        Option<Arc<dyn Fn(String, String) -> ActionFuture<Result<(), BoxError>> + Send + Sync>>,
    pub hub: DeviceHubEndpoint,
    pub devices: DeviceOperations,
    pub run: Arc<
        dyn Fn(String, Vec<String>, Option<Value>) -> ActionFuture<Result<Value, BoxError>>
            + Send
            + Sync,
    >,
    pub helpers: Value,
    pub upstream: Option<
        Arc<
            dyn Fn(
                    String,
                    BTreeMap<String, String>,
                ) -> ActionFuture<Result<Option<HubUpstream>, BoxError>>
                + Send
                + Sync,
        >,
    >,
}

impl DeviceHostReady {
    pub async fn release_agent_session(
        &self,
        session: &str,
        device_id: &str,
    ) -> Option<Result<(), BoxError>> {
        let release = self.release_agent_session.as_ref()?;
        Some(release(session.to_owned(), device_id.to_owned()).await)
    }

    pub async fn run(
        &self,
        command: &str,
        args: Vec<String>,
        options: Option<Value>,
    ) -> Result<Value, BoxError> {
        (self.run)(command.to_owned(), args, options).await
    }

    pub async fn upstream(
        &self,
        hub_path: &str,
        search: BTreeMap<String, String>,
    ) -> Option<Result<Option<HubUpstream>, BoxError>> {
        let upstream = self.upstream.as_ref()?;
        Some(upstream(hub_path.to_owned(), search).await)
    }
}

#[derive(Clone)]
pub struct DeviceHostAgentReady {
    pub node_path: String,
    pub release_agent_session:
        Option<Arc<dyn Fn(String, String) -> ActionFuture<Result<(), BoxError>> + Send + Sync>>,
    pub hub: DeviceHubEndpoint,
    pub devices: DeviceOperations,
    pub run: Arc<
        dyn Fn(String, Vec<String>, Option<Value>) -> ActionFuture<Result<Value, BoxError>>
            + Send
            + Sync,
    >,
    pub helpers: Value,
    pub upstream: Option<
        Arc<
            dyn Fn(
                    String,
                    BTreeMap<String, String>,
                ) -> ActionFuture<Result<Option<HubUpstream>, BoxError>>
                + Send
                + Sync,
        >,
    >,
    /// Null when each device has its own daemon.
    pub agent_device: Option<AgentDeviceEndpoint>,
}

#[derive(Clone)]
pub struct DeviceHost {
    pub id: String,
    /// The name errors and the Device panel show for this host.
    pub label: String,
    pub summary: Arc<dyn Fn() -> ActionFuture<Result<Value, BoxError>> + Send + Sync>,
    pub inspect:
        Option<Arc<dyn Fn() -> ActionFuture<Result<Value, DeviceHostError>> + Send + Sync>>,
    pub platform_availability: Arc<dyn Fn(String) -> ActionFuture<Value> + Send + Sync>,
    pub ensure_ready:
        Arc<dyn Fn(PhaseCallback) -> ActionFuture<Result<DeviceHostReady, BoxError>> + Send + Sync>,
    pub ensure_agent_ready: Arc<
        dyn Fn(PhaseCallback) -> ActionFuture<Result<DeviceHostAgentReady, BoxError>> + Send + Sync,
    >,
    pub current: Arc<dyn Fn() -> ActionFuture<Option<DeviceHostReady>> + Send + Sync>,
    pub stop_agent: Arc<dyn Fn() -> ActionFuture<()> + Send + Sync>,
    pub stop: Arc<dyn Fn() -> ActionFuture<()> + Send + Sync>,
}

impl DeviceHost {
    pub async fn summary(&self) -> Result<Value, BoxError> {
        (self.summary)().await
    }

    pub async fn inspect(&self) -> Option<Result<Value, DeviceHostError>> {
        let inspect = self.inspect.as_ref()?;
        Some(inspect().await)
    }

    pub async fn platform_availability(&self, platform: &str) -> Value {
        (self.platform_availability)(platform.to_owned()).await
    }

    pub async fn ensure_ready(&self, on_phase: PhaseCallback) -> Result<DeviceHostReady, BoxError> {
        (self.ensure_ready)(on_phase).await
    }

    pub async fn ensure_agent_ready(
        &self,
        on_phase: PhaseCallback,
    ) -> Result<DeviceHostAgentReady, BoxError> {
        (self.ensure_agent_ready)(on_phase).await
    }

    pub async fn current(&self) -> Option<DeviceHostReady> {
        (self.current)().await
    }

    pub async fn stop_agent(&self) {
        (self.stop_agent)().await
    }

    pub async fn stop(&self) {
        (self.stop)().await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const STATE_DIR: &str = "/tmp/agent-device-state";

    #[test]
    fn device_host_error_message() {
        let error = DeviceHostError {
            host_id: "host-1".to_string(),
            step: "starting".to_string(),
            cause: Value::Null,
        };
        assert_eq!(error.message(), "Device host host-1 failed while starting.");
        assert_eq!(
            error.to_string(),
            "Device host host-1 failed while starting."
        );
    }

    #[test]
    fn device_host_timeout_error_message() {
        let error = DeviceHostTimeoutError {
            host_id: "host-1".to_string(),
            timeout_ms: 5000.0,
        };
        assert_eq!(
            error.message(),
            "Device host host-1 did not start agent tools within 5000 ms."
        );
        let fractional = DeviceHostTimeoutError {
            host_id: "host-2".to_string(),
            timeout_ms: 250.5,
        };
        assert_eq!(
            fractional.message(),
            "Device host host-2 did not start agent tools within 250.5 ms."
        );
    }

    fn start_error(exit_code: Option<i64>, reason: &str) -> AgentDeviceStartError {
        AgentDeviceStartError {
            host_id: "host-1".to_string(),
            state_dir: STATE_DIR.to_string(),
            exit_code,
            reason: reason.to_string(),
            cause: Value::Null,
        }
    }

    #[test]
    fn agent_device_start_error_messages() {
        assert_eq!(
            start_error(Some(1), "command_failed").message(),
            "Agent tools failed to start (exit code 1). The AgentDevice startup command failed. Inspect daemon diagnostics in /tmp/agent-device-state."
        );
        assert_eq!(
            start_error(None, "daemon_lock_not_directory").message(),
            "Agent tools failed to start. Daemon registration ownership could not be verified: daemon.lock is not a directory. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
        assert_eq!(
            start_error(None, "daemon_registration_unproven").message(),
            "Agent tools failed to start. Daemon registration ownership could not be verified. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
        assert_eq!(
            start_error(Some(2), "daemon_retirement_unconfirmed").message(),
            "Agent tools failed to start (exit code 2). Daemon replacement could not be confirmed. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
    }

    #[test]
    fn endpoint_shapes() {
        let hub = DeviceHubEndpoint {
            origin: "http://127.0.0.1:4310".to_string(),
            token: None,
        };
        assert_eq!(hub.origin, "http://127.0.0.1:4310");
        assert_eq!(hub.token, None);
        let endpoint = AgentDeviceEndpoint {
            base_url: "http://127.0.0.1:4311".to_string(),
            token: "t".to_string(),
            entry_path: "/mcp".to_string(),
        };
        assert_eq!(endpoint.base_url, "http://127.0.0.1:4311");
        assert_eq!(endpoint.token, "t");
        assert_eq!(endpoint.entry_path, "/mcp");
        assert_eq!(DeviceOpenContext::default().workspace_root, None);
        let daemon = AgentDaemonEndpoint {
            base_url: endpoint.base_url.clone(),
            token: endpoint.token.clone(),
        };
        assert_eq!(daemon.base_url, "http://127.0.0.1:4311");
        let binding = AgentDeviceBinding {
            base_url: daemon.base_url.clone(),
            token: daemon.token.clone(),
            agent_device_id: Some("dev-1".to_string()),
            session: Some("s".to_string()),
            state_dir: Some("/state".to_string()),
            install_directory: Some("/install".to_string()),
        };
        assert_eq!(binding.agent_device_id.as_deref(), Some("dev-1"));
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("authorization".to_string(), "Bearer t".to_string());
        let upstream = HubUpstream {
            url: "ws://127.0.0.1:4312".to_string(),
            headers,
            protocols: vec!["mcp".to_string()],
        };
        assert_eq!(upstream.url, "ws://127.0.0.1:4312");
        assert_eq!(upstream.headers["authorization"], "Bearer t");
        assert_eq!(upstream.protocols, vec!["mcp".to_string()]);
    }
}

#[cfg(test)]
mod device_host_service_tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn ready<T: Send + 'static>(value: T) -> ActionFuture<T> {
        Box::pin(async move { value })
    }

    fn host_device() -> HostDevice {
        HostDevice {
            id: "device-1".to_owned(),
            name: "iPhone 16".to_owned(),
            version: "18.0".to_owned(),
            platform: "ios".to_owned(),
            booted: false,
            physical: false,
        }
    }

    fn operations() -> DeviceOperations {
        DeviceOperations {
            list: Arc::new(|| {
                ready(Ok::<_, BoxError>(json!({
                    "devices": [],
                    "detail": Value::Null,
                    "androidDiscoveryIncomplete": true
                })))
            }),
            boot: Arc::new(|device, context| {
                ready(Ok::<_, BoxError>(format!(
                    "{}:{}",
                    device.id,
                    context
                        .and_then(|context| context.workspace_root)
                        .unwrap_or_default()
                )))
            }),
            attach: Arc::new(|_device| ready(Ok(()))),
            shutdown: Arc::new(|device| {
                ready({
                    {
                        let _ = device;
                    };
                    Ok::<_, BoxError>(())
                })
            }),
            screenshot: Arc::new(|_device| ready(Ok::<_, BoxError>(vec![1, 2, 3]))),
            agent_endpoint: Some(Arc::new(|device_id| {
                ready(Ok::<_, BoxError>(AgentDeviceBinding {
                    base_url: format!("http://127.0.0.1/{device_id}"),
                    token: "t".to_owned(),
                    agent_device_id: Some(device_id),
                    session: Some("s".to_owned()),
                    state_dir: Some("/state".to_owned()),
                    install_directory: None,
                }))
            })),
            ends_devices: true,
        }
    }

    fn device_host_ready() -> DeviceHostReady {
        DeviceHostReady {
            node_path: "/usr/local/bin/node".to_owned(),
            release_agent_session: Some(Arc::new(|session, device_id| {
                ready({
                    {
                        let _ = (session, device_id);
                    };
                    Ok::<_, BoxError>(())
                })
            })),
            hub: DeviceHubEndpoint {
                origin: "http://127.0.0.1:4310".to_owned(),
                token: Some("hub-token".to_owned()),
            },
            devices: operations(),
            run: Arc::new(|command, args, options| {
                ready(Ok::<_, BoxError>(json!({
                    "stdout": command,
                    "stderr": args.join(" "),
                    "code": options.is_some() as u8
                })))
            }),
            helpers: json!({
                "serveSimAxSettings": Value::Null,
                "serveSimCli": "/usr/local/bin/serve-sim"
            }),
            upstream: Some(Arc::new(|hub_path, search| {
                ready(Ok(Some(HubUpstream {
                    url: format!("ws://127.0.0.1/{hub_path}"),
                    headers: BTreeMap::from([("x-count".to_owned(), search.len().to_string())]),
                    protocols: vec!["mcp".to_owned()],
                })))
            })),
        }
    }

    #[tokio::test]
    async fn device_operations_call_each_operation() {
        let operations = operations();
        let list = operations.list().await;
        assert!(list.is_ok(), "list succeeds");
        let Ok(list) = list else { return };
        assert_eq!(list["androidDiscoveryIncomplete"], json!(true));
        let device = host_device();
        let boot = operations
            .boot(
                &device,
                Some(DeviceOpenContext {
                    workspace_root: Some("/work".to_owned()),
                }),
            )
            .await;
        assert!(boot.is_ok(), "boot succeeds");
        let Ok(boot) = boot else { return };
        assert_eq!(boot, "device-1:/work");
        let attach = operations.attach(&device).await;
        assert!(attach.is_ok(), "attach succeeds");
        let shutdown = operations
            .shutdown(json!({"id": "device-1", "platform": "ios"}))
            .await;
        assert!(shutdown.is_ok(), "shutdown succeeds");
        let screenshot = operations.screenshot(&device).await;
        assert!(screenshot.is_ok(), "screenshot succeeds");
        let Ok(screenshot) = screenshot else { return };
        assert_eq!(screenshot, vec![1, 2, 3]);
        let endpoint = operations.agent_endpoint("device-1").await;
        let Some(endpoint) = endpoint else {
            assert!(!operations.ends_devices);
            return;
        };
        assert!(endpoint.is_ok(), "agent endpoint succeeds");
        let Ok(endpoint) = endpoint else { return };
        assert_eq!(endpoint.base_url, "http://127.0.0.1/device-1");
        assert!(operations.ends_devices);
    }

    #[tokio::test]
    async fn device_operations_allow_missing_agent_endpoint() {
        let mut operations = operations();
        operations.agent_endpoint = None;
        operations.ends_devices = false;
        assert!(operations.agent_endpoint("device-1").await.is_none());
        assert!(!operations.ends_devices);
    }

    #[tokio::test]
    async fn device_host_ready_calls_run_upstream_and_release() {
        let ready = device_host_ready();
        assert_eq!(ready.node_path, "/usr/local/bin/node");
        assert_eq!(ready.hub.token.as_deref(), Some("hub-token"));
        assert_eq!(
            ready.helpers["serveSimCli"],
            json!("/usr/local/bin/serve-sim")
        );
        let run = ready
            .run("echo", vec!["hi".to_owned()], Some(json!({"timeoutMs": 5})))
            .await;
        assert!(run.is_ok(), "run succeeds");
        let Ok(run) = run else { return };
        assert_eq!(run, json!({"stdout": "echo", "stderr": "hi", "code": 1}));
        let released = ready.release_agent_session("s", "device-1").await;
        assert!(released.is_some_and(|result| result.is_ok()));
        let upstream = ready
            .upstream("hub", BTreeMap::from([("a".to_owned(), "b".to_owned())]))
            .await;
        let Some(upstream) = upstream else {
            assert_eq!(ready.hub.origin, "");
            return;
        };
        assert!(upstream.is_ok(), "upstream succeeds");
        let Ok(Some(upstream)) = upstream else { return };
        assert_eq!(upstream.url, "ws://127.0.0.1/hub");
        assert_eq!(upstream.headers["x-count"], "1");
        assert_eq!(upstream.protocols, vec!["mcp".to_owned()]);
    }

    #[tokio::test]
    async fn device_host_ready_optional_hooks_are_absent_when_unset() {
        let mut ready = device_host_ready();
        ready.release_agent_session = None;
        ready.upstream = None;
        assert!(ready.release_agent_session("s", "device-1").await.is_none());
        assert!(ready.upstream("hub", BTreeMap::new()).await.is_none());
    }

    #[tokio::test]
    async fn device_host_agent_ready_carries_the_agent_device() {
        let base = device_host_ready();
        let ready = DeviceHostAgentReady {
            node_path: base.node_path,
            release_agent_session: base.release_agent_session,
            hub: base.hub,
            devices: base.devices,
            run: base.run,
            helpers: base.helpers,
            upstream: base.upstream,
            agent_device: Some(AgentDeviceEndpoint {
                base_url: "http://127.0.0.1:4311".to_owned(),
                token: "agent-token".to_owned(),
                entry_path: "/mcp".to_owned(),
            }),
        };
        let Some(agent_device) = ready.agent_device.as_ref() else {
            return;
        };
        assert_eq!(agent_device.base_url, "http://127.0.0.1:4311");
        assert_eq!(agent_device.entry_path, "/mcp");
        assert!(ready.agent_device.is_some());
    }

    fn service_host(has_inspect: bool) -> (DeviceHost, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
        let phases = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let host = DeviceHost {
            id: "host-1".to_owned(),
            label: "Simulator".to_owned(),
            summary: Arc::new(|| {
                ready(Ok::<_, BoxError>(json!({
                    "id": "host-1",
                    "label": "Simulator",
                    "available": true
                })))
            }),
            inspect: if has_inspect {
                Some(Arc::new(|| {
                    ready(Ok::<_, DeviceHostError>(json!({
                        "id": "host-1",
                        "label": "Simulator",
                        "available": false
                    })))
                }))
            } else {
                None
            },
            platform_availability: Arc::new(|platform| {
                ready(json!({"platform": platform, "available": platform == "ios"}))
            }),
            ensure_ready: {
                let phases_for_phase = Arc::clone(&phases);
                Arc::new(move |on_phase| {
                    let phases_for_phase = Arc::clone(&phases_for_phase);
                    Box::pin(async move {
                        on_phase("installing", Some("node runtime")).await;
                        on_phase("starting", None).await;
                        {
                            let mut recorded = match phases_for_phase.lock() {
                                Ok(recorded) => recorded,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            recorded.push("ensure_ready".to_owned());
                        }
                        Ok(device_host_ready())
                    })
                })
            },
            ensure_agent_ready: {
                let phases_for_phase = Arc::clone(&phases);
                Arc::new(move |on_phase| {
                    let phases_for_phase = Arc::clone(&phases_for_phase);
                    Box::pin(async move {
                        on_phase("starting", None).await;
                        {
                            let mut recorded = match phases_for_phase.lock() {
                                Ok(recorded) => recorded,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            recorded.push("ensure_agent_ready".to_owned());
                        }
                        let base = device_host_ready();
                        Ok(DeviceHostAgentReady {
                            node_path: base.node_path,
                            release_agent_session: base.release_agent_session,
                            hub: base.hub,
                            devices: base.devices,
                            run: base.run,
                            helpers: base.helpers,
                            upstream: base.upstream,
                            agent_device: Some(AgentDeviceEndpoint {
                                base_url: "http://127.0.0.1:4311".to_owned(),
                                token: "agent-token".to_owned(),
                                entry_path: "/mcp".to_owned(),
                            }),
                        })
                    })
                })
            },
            current: Arc::new(|| ready(Some(device_host_ready()))),
            stop_agent: {
                let stopped_for_stop = Arc::clone(&stopped);
                Arc::new(move || {
                    let stopped_for_stop = Arc::clone(&stopped_for_stop);
                    Box::pin(async move {
                        stopped_for_stop.store(true, Ordering::SeqCst);
                    })
                })
            },
            stop: {
                let stopped_for_stop = Arc::clone(&stopped);
                Arc::new(move || {
                    let stopped_for_stop = Arc::clone(&stopped_for_stop);
                    Box::pin(async move {
                        stopped_for_stop.store(true, Ordering::SeqCst);
                    })
                })
            },
        };
        (host, phases, stopped)
    }

    #[tokio::test]
    async fn device_host_exposes_summary_inspect_availability_ready_and_stop() {
        let (host, phases, stopped) = service_host(true);
        assert_eq!(host.id, "host-1");
        assert_eq!(host.label, "Simulator");
        let summary = host.summary().await;
        assert!(summary.is_ok(), "summary succeeds");
        let Ok(summary) = summary else { return };
        assert_eq!(summary["id"], json!("host-1"));
        let inspect = host.inspect().await;
        let Some(inspect) = inspect else { return };
        assert!(inspect.is_ok(), "inspect succeeds");
        let Ok(inspect) = inspect else { return };
        assert_eq!(inspect["available"], json!(false));
        assert_eq!(
            host.platform_availability("ios").await,
            json!({"platform": "ios", "available": true})
        );
        assert_eq!(
            host.platform_availability("android").await,
            json!({"platform": "android", "available": false})
        );

        let recorded_phases = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded_for_callback = Arc::clone(&recorded_phases);
        let on_phase: PhaseCallback = Arc::new(move |phase, detail| {
            let recorded_for_callback = Arc::clone(&recorded_for_callback);
            let phase = phase.to_owned();
            let detail = detail.map(str::to_owned);
            Box::pin(async move {
                let mut recorded = match recorded_for_callback.lock() {
                    Ok(recorded) => recorded,
                    Err(poisoned) => poisoned.into_inner(),
                };
                recorded.push(match detail {
                    Some(detail) => format!("{phase}:{detail}"),
                    None => phase,
                });
            })
        });
        let ready = host.ensure_ready(on_phase).await;
        assert!(ready.is_ok(), "ensure_ready succeeds");
        let Ok(ready) = ready else { return };
        assert_eq!(ready.node_path, "/usr/local/bin/node");
        let agent_ready = host
            .ensure_agent_ready({
                let phases_for_callback = Arc::clone(&phases);
                Arc::new(move |phase, detail| {
                    let phases_for_callback = Arc::clone(&phases_for_callback);
                    let phase = phase.to_owned();
                    let detail = detail.map(str::to_owned);
                    Box::pin(async move {
                        let mut recorded = match phases_for_callback.lock() {
                            Ok(recorded) => recorded,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        recorded.push(format!("{phase}:{}", detail.unwrap_or_default()));
                    })
                })
            })
            .await;
        assert!(agent_ready.is_ok(), "ensure_agent_ready succeeds");
        let Ok(agent_ready) = agent_ready else { return };
        assert!(agent_ready.agent_device.is_some());
        let current = host.current().await;
        assert!(current.is_some());
        host.stop_agent().await;
        assert!(stopped.load(Ordering::SeqCst));
        let recorded = match recorded_phases.lock() {
            Ok(recorded) => recorded.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        assert_eq!(
            recorded,
            vec!["installing:node runtime".to_owned(), "starting".to_owned()]
        );
        let phases = match phases.lock() {
            Ok(recorded) => recorded.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        assert!(phases.contains(&"starting:".to_owned()));
        assert_eq!(
            phases.last().map(String::as_str),
            Some("ensure_agent_ready")
        );
        assert_eq!(
            phases
                .iter()
                .filter(|entry| entry.as_str() == "ensure_ready")
                .count(),
            1
        );
        let stopped_before = stopped.load(Ordering::SeqCst);
        host.stop().await;
        assert!(stopped.load(Ordering::SeqCst));
        assert!(stopped_before);
    }

    #[tokio::test]
    async fn device_host_inspect_is_none_when_absent_and_current_can_be_none() {
        let (mut host, _phases, _stopped) = service_host(false);
        assert!(host.inspect().await.is_none());
        host.current = Arc::new(|| ready(None));
        assert!(host.current().await.is_none());
        assert_eq!(host.id, "host-1");
    }
}

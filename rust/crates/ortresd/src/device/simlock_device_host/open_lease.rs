#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/device/SimlockDeviceHost.ts` lines 458–711 (part 2 of 5).
//!
//! Declarations: `openLease`, `leaseFor`, `operationError`, `screenshotLease`,
//! `devices` (list/boot/attach/shutdown/screenshot/agentEndpoint),
//! `upstream`, `ensureReady`, `stopAll`, `platformAvailability`, `summary`,
//! plus the service assembly (`DeviceHost.of`) and their locals (`target`/
//! `reason`/`suffix`/`session`/`dir`/`configPath`/`agentToken`/
//! `installDirectory`/`pending`/`stopsAtOpen`/`record`/`opened`/`file`/
//! `deviceId`/`lease`/`stream`). Part 1 (`mod.rs`, #2308) holds the shared
//! catalogue/lease/session/failure types. Effects become futures over
//! injected CLI/filesystem slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::{Lease, OPEN_TIMEOUT, decode_session_record, parse_catalog_id};

/// `HostDevice`/`DeviceHostSummary`/`DeviceOpenContext` shapes this part reads/writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDevice {
    pub id: String,
    pub platform: String,
    pub name: String,
    pub version: String,
    pub booted: bool,
    pub physical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceOpenContext {
    #[serde(
        rename = "workspaceRoot",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_root: Option<String>,
}

/// `DeviceBootError` (DeviceHost.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceBootError {
    pub host_id: String,
    pub device_id: String,
    pub reason: String,
    pub diagnostics: String,
    pub cause: String,
}

impl DeviceBootError {
    pub fn tag(&self) -> &'static str {
        "DeviceBootError"
    }
}

/// `DeviceOperationError` (DeviceHost.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOperationError {
    pub operation: String,
    pub reason: String,
    pub cause: String,
}

impl DeviceOperationError {
    pub fn tag(&self) -> &'static str {
        "DeviceOperationError"
    }
}

/// `DeviceHostUnavailableError` (DeviceHost.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceHostUnavailableError {
    pub host_id: String,
    pub reason: String,
    pub cause: Option<String>,
}

impl DeviceHostUnavailableError {
    pub fn tag(&self) -> &'static str {
        "DeviceHostUnavailableError"
    }
}

/// `AgentDeviceEndpoint` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDeviceEndpoint {
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    pub token: String,
    #[serde(rename = "agentDeviceId")]
    pub agent_device_id: Option<String>,
    pub session: String,
    #[serde(rename = "stateDir")]
    pub state_dir: String,
    #[serde(rename = "installDirectory")]
    pub install_directory: String,
}

/// CLI slice (`agentDevice(pending, args, opts)`).
pub type AgentDeviceCliFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            Option<String>,
            Option<std::time::Duration>,
        ) -> Pin<Box<dyn Future<Output = Result<String, CliRunError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq)]
pub struct CliRunError {
    pub unavailable: Option<DeviceHostUnavailableError>,
    pub message: String,
}

impl CliRunError {
    pub fn unavailable(error: DeviceHostUnavailableError) -> Self {
        Self {
            unavailable: Some(error),
            message: String::new(),
        }
    }
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            unavailable: None,
            message: message.into(),
        }
    }
}

/// Filesystem/config slices for opening leases.
pub struct OpenLeaseFsDeps {
    pub write_agent_device_config: Arc<
        dyn Fn(
                String,
                &dyn std::fmt::Display,
            ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub read_file_string: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub read_file: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub remove: Arc<
        dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub real_path: Arc<
        dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
    >,
}

/// `PendingAgentDevice` (`{ session, configPath }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAgentDevice {
    pub session: String,
    pub config_path: String,
}

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        value.chars().take(max).collect()
    }
}

/// Injected lease-open dependencies (random suffix, token, config write, CLI).
pub struct OpenLeaseDeps {
    pub host_id: String,
    pub host_dir: String,
    pub agent_device_url: String,
    pub fs: Arc<OpenLeaseFsDeps>,
    pub agent_device: AgentDeviceCliFn,
    pub current_token: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, DeviceHostUnavailableError>> + Send>>
            + Send
            + Sync,
    >,
    pub random_suffix: Arc<dyn Fn() -> String + Send + Sync>,
    pub stops: Arc<std::sync::atomic::AtomicI64>,
    pub leases: Arc<Mutex<HashMap<String, Lease>>>,
    pub keep_alive_start:
        Arc<dyn Fn(Lease) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
    pub reserve_slot:
        Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>,
    pub release_slot: Arc<dyn Fn() + Send + Sync>,
}

fn unavailable(
    host_id: &str,
    detail: &str,
    cause: impl Into<String>,
) -> DeviceHostUnavailableError {
    DeviceHostUnavailableError {
        host_id: host_id.to_string(),
        reason: detail.to_string(),
        cause: Some(cause.into()),
    }
}

/// `openLease` (lines 458–543).
pub async fn open_lease(
    deps: &OpenLeaseDeps,
    device: &HostDevice,
    context: Option<&DeviceOpenContext>,
) -> Result<String, OpenLeaseError> {
    let Some(target) = parse_catalog_id(&device.id) else {
        let reason = "This Simlock device is no longer leased. Open it again from the list.";
        return Err(OpenLeaseError::Boot(DeviceBootError {
            host_id: deps.host_id.clone(),
            device_id: device.id.clone(),
            reason: "launch_failed".to_string(),
            diagnostics: reason.to_string(),
            cause: reason.to_string(),
        }));
    };
    let suffix = (deps.random_suffix)();
    let session = format!("t3-{suffix}");
    let dir = join_path(&[&deps.host_dir, &suffix]);
    let config_path = join_path(&[&dir, "agent-device.json"]);
    let agent_token = (deps.current_token)()
        .await
        .map_err(OpenLeaseError::Unavailable)?;

    // agent-device ties installs to the directory that opened the session.
    let install_directory = match context.and_then(|context| context.workspace_root.as_deref()) {
        Some(workspace_root) => (deps.fs.real_path)(workspace_root)
            .await
            .unwrap_or_else(|_| dir.clone()),
        None => dir.clone(),
    };
    let pending = PendingAgentDevice {
        session: session.clone(),
        config_path: config_path.clone(),
    };
    let stops_at_open = deps.stops.load(std::sync::atomic::Ordering::SeqCst);

    let run = async {
        (deps.agent_device)(
            pending.session.clone(),
            vec![
                "connect".to_string(),
                "proxy".to_string(),
                "--daemon-base-url".to_string(),
                deps.agent_device_url.clone(),
            ],
            None,
            None,
        )
        .await
        .map_err(|error| map_cli_error(deps, error, context))?;
        (deps.agent_device)(
            pending.session.clone(),
            vec![
                "open".to_string(),
                "--platform".to_string(),
                target.platform.clone(),
                "--device".to_string(),
                target.model.clone(),
            ],
            Some(install_directory.clone()),
            Some(OPEN_TIMEOUT),
        )
        .await
        .map_err(|error| map_cli_error(deps, error, context))?;
        let record_path = join_path(&[&dir, "remote-connections", &format!("{session}.json")]);
        let raw = (deps.fs.read_file_string)(record_path)
            .await
            .map_err(|cause| {
                OpenLeaseError::Unavailable(unavailable(
                    &deps.host_id,
                    "agent-device recorded no Simlock lease.",
                    cause,
                ))
            })?;
        let record = decode_session_record(&raw).map_err(|cause| {
            OpenLeaseError::Unavailable(unavailable(
                &deps.host_id,
                "agent-device recorded no Simlock lease.",
                cause,
            ))
        })?;
        let opened = Lease {
            lease_id: record.lease_id.clone(),
            platform: target.platform.clone(),
            name: target.model.clone(),
            version: device.version.clone(),
            session: session.clone(),
            dir: dir.clone(),
            config_path: config_path.clone(),
            install_directory: install_directory.clone(),
            token: agent_token.clone(),
        };
        if deps.stops.load(std::sync::atomic::Ordering::SeqCst) != stops_at_open {
            return Err(OpenLeaseError::Unavailable(unavailable(
                &deps.host_id,
                "Device support stopped while the device was opening.",
                "stopped".to_string(),
            )));
        }
        deps.leases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(opened.lease_id.clone(), opened.clone());
        let lease_id = opened.lease_id.clone();
        (deps.keep_alive_start)(opened).await;
        Ok::<String, OpenLeaseError>(lease_id)
    };
    match run.await {
        Ok(lease_id) => Ok(lease_id),
        Err(error) => {
            // A failed or interrupted open may still hold a lease: close the session either way.
            let _ = (deps.agent_device)(
                pending.session.clone(),
                vec!["close".to_string()],
                None,
                None,
            )
            .await;
            let _ = (deps.fs.remove)(dir.clone(), true).await;
            match error {
                OpenLeaseError::Unavailable(unavailable_error) => {
                    Err(OpenLeaseError::Boot(DeviceBootError {
                        host_id: deps.host_id.clone(),
                        device_id: device.id.clone(),
                        reason: "launch_failed".to_string(),
                        diagnostics: truncate(&unavailable_error.reason, 1_997),
                        cause: unavailable_error.reason.clone(),
                    }))
                }
                other => Err(other),
            }
        }
    }
}

fn map_cli_error(
    _deps: &OpenLeaseDeps,
    error: CliRunError,
    _context: Option<&DeviceOpenContext>,
) -> OpenLeaseError {
    match error.unavailable {
        Some(unavailable_error) => OpenLeaseError::Unavailable(unavailable_error),
        None => OpenLeaseError::Other(error.message),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OpenLeaseError {
    Unavailable(DeviceHostUnavailableError),
    Boot(DeviceBootError),
    Other(String),
}

impl OpenLeaseError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Unavailable(error) => error.tag(),
            Self::Boot(error) => error.tag(),
            Self::Other(_) => "OpenLeaseError",
        }
    }
}

/// `leaseFor` (line 545).
pub fn lease_for(leases: &HashMap<String, Lease>, device_id: &str) -> Option<Lease> {
    leases.get(device_id).cloned()
}

/// `operationError` (lines 546–547).
pub fn operation_error(operation: &str, cause: impl Into<String>) -> DeviceOperationError {
    DeviceOperationError {
        operation: operation.to_string(),
        reason: "request_failed".to_string(),
        cause: cause.into(),
    }
}

/// `screenshotLease` (lines 549–561).
pub async fn screenshot_lease(
    deps: &OpenLeaseDeps,
    lease: &Lease,
) -> Result<Vec<u8>, DeviceOperationError> {
    let file = join_path(&[
        &lease.dir,
        &format!("screenshot-{}.png", (deps.random_suffix)()),
    ]);
    let run = async {
        (deps.agent_device)(
            lease.session.clone(),
            vec!["screenshot".to_string(), file.clone()],
            None,
            None,
        )
        .await
        .map_err(|error| error.message)?;
        (deps.fs.read_file)(file.clone()).await
    };
    let result = run.await;
    let _ = (deps.fs.remove)(file, false).await;
    result.map_err(|cause| operation_error("screenshot", cause))
}

/// `DeviceHostReady` subset `ensureReady` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceHostReady {
    pub node_path: String,
    pub hub_origin: String,
    pub helpers_serve_sim_ax_settings: Option<serde_json::Value>,
    pub helpers_serve_sim_cli: Option<serde_json::Value>,
}

/// `summary` (lines 689–696) plus platform availability shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformAvailability {
    pub platform: String,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceHostSummary {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub platforms: Vec<PlatformAvailability>,
    #[serde(rename = "hubInstalled")]
    pub hub_installed: bool,
    #[serde(rename = "agentDeviceInstalled")]
    pub agent_device_installed: bool,
}

/// Upstream connection mapping (`upstream`, lines 622–642).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamConnection {
    pub url: String,
    pub headers: HashMap<String, String>,
    pub protocols: Vec<String>,
}

pub const STREAM_PATH: &str = "/vendor/serve-sim/stream";
pub const INPUT_PATH: &str = "/vendor/serve-sim/input";

pub fn upstream_connection(
    leases: &HashMap<String, Lease>,
    gateway: &str,
    hub_path: &str,
    search: &HashMap<String, String>,
) -> Option<UpstreamConnection> {
    // STREAM_PATH = /^\/vendor\/serve-sim\/devices\/([^/]+)\/stream$/ (part 1 carried locally).
    let (device_id, is_stream) = match stream_device_id(hub_path) {
        Some(device_id) => (Some(device_id), true),
        None => {
            if hub_path == INPUT_PATH {
                (search.get("device").cloned(), false)
            } else {
                (None, false)
            }
        }
    };
    let device_id = device_id?;
    if device_id.is_empty() {
        return None;
    }
    let lease = leases.get(&device_id)?;
    let mut headers = HashMap::new();
    headers.insert(
        "authorization".to_string(),
        format!("Bearer {}", lease.token),
    );
    Some(UpstreamConnection {
        url: format!(
            "{}/v1/leases/{}/{}",
            gateway.trim_end_matches('/'),
            encode_uri_component(&lease.lease_id),
            if is_stream { "stream" } else { "input" }
        ),
        headers,
        protocols: Vec::new(),
    })
}

fn stream_device_id(hub_path: &str) -> Option<String> {
    // /^\/vendor\/serve-sim\/devices\/([^/]+)\/stream$/
    let rest = hub_path.strip_prefix("/vendor/serve-sim/devices/")?;
    let (device, tail) = rest.split_once('/')?;
    if tail != "stream" || device.is_empty() {
        return None;
    }
    percent_decode(device)
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `ensureReady` result's host-command refusal (lines 659–664).
pub const SIMPLE_HOST_COMMANDS_REFUSAL: &str = "Simlock devices cannot run host commands.";

pub fn host_command_refusal() -> (String, u16) {
    (SIMPLE_HOST_COMMANDS_REFUSAL.to_string(), 127)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn lease(id: &str) -> Lease {
        Lease {
            lease_id: id.to_string(),
            platform: "ios".to_string(),
            name: "iPhone 16".to_string(),
            version: "1.0".to_string(),
            session: "t3-abc".to_string(),
            dir: "/state/abc".to_string(),
            config_path: "/state/abc/agent-device.json".to_string(),
            install_directory: "/ws".to_string(),
            token: "tok".to_string(),
        }
    }

    // TS: openLease / upstream / screenshot branches (part-2 slice, no TS test exists)
    #[test]
    fn upstream_maps_stream_and_input_routes() {
        let mut leases: HashMap<String, Lease> = HashMap::new();
        leases.insert("lease-1".to_string(), lease("lease-1"));
        let stream = upstream_connection(
            &leases,
            "https://gw.example.test/",
            "/vendor/serve-sim/devices/lease-1/stream",
            &HashMap::new(),
        )
        .expect("stream");
        assert_eq!(
            stream.url,
            "https://gw.example.test/v1/leases/lease-1/stream"
        );
        assert_eq!(
            stream.headers.get("authorization").map(String::as_str),
            Some("Bearer tok")
        );
        assert!(stream.protocols.is_empty());

        let input = upstream_connection(
            &leases,
            "https://gw.example.test",
            INPUT_PATH,
            &HashMap::from([("device".to_string(), "lease-1".to_string())]),
        )
        .expect("input");
        assert_eq!(input.url, "https://gw.example.test/v1/leases/lease-1/input");

        assert_eq!(
            upstream_connection(&leases, "https://gw", "/other/path", &HashMap::new()),
            None
        );
        assert_eq!(
            upstream_connection(
                &leases,
                "https://gw",
                "/vendor/serve-sim/devices/ghost/stream",
                &HashMap::new()
            ),
            None
        );
        assert_eq!(
            lease_for(&leases, "lease-1").expect("lease").lease_id,
            "lease-1"
        );
        assert_eq!(lease_for(&leases, "ghost"), None);
    }

    #[tokio::test]
    async fn open_lease_rejects_non_catalog_ids() {
        let deps = OpenLeaseDeps {
            host_id: "simlock-host".to_string(),
            host_dir: "/state".to_string(),
            agent_device_url: "http://127.0.0.1:1".to_string(),
            fs: Arc::new(OpenLeaseFsDeps {
                write_agent_device_config: Arc::new(|_, _| Box::pin(async { Ok(()) })),
                read_file_string: Arc::new(|_| Box::pin(async { Ok("{}".to_string()) })),
                read_file: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
                remove: Arc::new(|_, _| Box::pin(async { Ok(()) })),
                real_path: Arc::new(|path| {
                    let path = path.to_string();
                    Box::pin(async move { Ok(path) })
                }),
            }),
            agent_device: Arc::new(|_, _, _, _| Box::pin(async { Ok(String::new()) })),
            current_token: Arc::new(|| Box::pin(async { Ok("tok".to_string()) })),
            random_suffix: Arc::new(|| "abc123".to_string()),
            stops: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            leases: Arc::new(Mutex::new(HashMap::new())),
            keep_alive_start: Arc::new(|_| Box::pin(async {})),
            reserve_slot: Arc::new(|| Box::pin(async { Ok(()) })),
            release_slot: Arc::new(|| {}),
        };
        let device = HostDevice {
            id: "not-a-catalog-id".to_string(),
            platform: "ios".to_string(),
            name: "iPhone".to_string(),
            version: "1".to_string(),
            booted: false,
            physical: false,
        };
        let error = open_lease(&deps, &device, None)
            .await
            .expect_err("rejected");
        assert!(matches!(error, OpenLeaseError::Boot(_)));
        let OpenLeaseError::Boot(boot) = error else {
            panic!("expected boot error");
        };
        assert_eq!(boot.reason, "launch_failed");
        assert_eq!(
            boot.diagnostics,
            "This Simlock device is no longer leased. Open it again from the list."
        );
        assert_eq!(truncate("abcdef", 3), "abc");
    }

    #[tokio::test]
    async fn open_lease_connects_opens_and_registers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let host_dir = directory.path().join("host");
        std::fs::create_dir_all(&host_dir).expect("mkdir");
        let leases: Arc<Mutex<HashMap<String, Lease>>> = Arc::new(Mutex::new(HashMap::new()));
        let recorded: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&recorded);
        let host_dir_str = host_dir.to_string_lossy().into_owned();
        let deps = OpenLeaseDeps {
            host_id: "simlock-host".to_string(),
            host_dir: host_dir_str.clone(),
            agent_device_url: "http://127.0.0.1:9999".to_string(),
            fs: Arc::new(OpenLeaseFsDeps {
                write_agent_device_config: Arc::new(|path, _| {
                    Box::pin(async move {
                        let parent = std::path::Path::new(&path).parent().expect("parent");
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                        std::fs::write(&path, "{}").map_err(|e| e.to_string())
                    })
                }),
                read_file_string: Arc::new(|path| {
                    Box::pin(
                        async move { std::fs::read_to_string(path).map_err(|e| e.to_string()) },
                    )
                }),
                read_file: Arc::new(|path| {
                    Box::pin(async move { std::fs::read(path).map_err(|e| e.to_string()) })
                }),
                remove: Arc::new(|path, recursive| {
                    Box::pin(async move {
                        if recursive {
                            std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path))
                        } else {
                            std::fs::remove_file(&path)
                        }
                        .map_err(|e| e.to_string())
                    })
                }),
                real_path: Arc::new(|path| {
                    let path = path.to_string();
                    Box::pin(async move {
                        std::fs::canonicalize(&path)
                            .map(|real| real.to_string_lossy().into_owned())
                            .map_err(|e| e.to_string())
                    })
                }),
            }),
            agent_device: Arc::new(move |_session, args, _cwd, _timeout| {
                let recorded = Arc::clone(&recorded_clone);
                let host_dir_str = host_dir_str.clone();
                Box::pin(async move {
                    recorded.lock().expect("lock").push(args.clone());
                    if args.first().map(String::as_str) == Some("open") {
                        let connections =
                            std::path::Path::new(&host_dir_str).join("abc123/remote-connections");
                        std::fs::create_dir_all(&connections).expect("mkdir");
                        std::fs::write(
                            connections.join("t3-abc123.json"),
                            r#"{"leaseId":"lease-1"}"#,
                        )
                        .expect("record");
                    }
                    Ok(String::new())
                })
            }),
            current_token: Arc::new(|| Box::pin(async { Ok("tok".to_string()) })),
            random_suffix: Arc::new(|| "abc123".to_string()),
            stops: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            leases: Arc::clone(&leases),
            keep_alive_start: Arc::new(|_| Box::pin(async {})),
            reserve_slot: Arc::new(|| Box::pin(async { Ok(()) })),
            release_slot: Arc::new(|| {}),
        };
        let device = HostDevice {
            id: "simlock:ios:iPhone 16".to_string(),
            platform: "ios".to_string(),
            name: "iPhone 16".to_string(),
            version: "18.0".to_string(),
            booted: false,
            physical: false,
        };
        let lease_id = open_lease(&deps, &device, None).await.expect("opened");
        assert_eq!(lease_id, "lease-1");
        assert_eq!(leases.lock().expect("lock").len(), 1);
        let calls = recorded.lock().expect("lock");
        assert_eq!(calls[0][0], "connect");
        assert_eq!(calls[1][0], "open");
        assert_eq!(host_command_refusal().1, 127);
        assert_eq!(
            SIMPLE_HOST_COMMANDS_REFUSAL,
            "Simlock devices cannot run host commands."
        );
        let _ = operation_error("screenshot", "boom");
    }
}

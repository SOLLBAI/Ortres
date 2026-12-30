//! Port of `apps/server/src/cloud/ManagedEndpointRuntime.ts` lines 1–501: the shared types,
//! the services the runtime calls, and the connector supervisor and installer.
// Nothing calls the runtime until the cloud routes are ported.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_shared::logging::{RotatingFileSink, RotatingFileSinkOptions};
use ortres_shared::relay_client::{
    AvailableRelayClient, CLOUDFLARED_VERSION, RelayClientExecutableSource,
    RelayClientInstallError, RelayClientStatus, is_pinned_managed_relay_client,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, OwnedMutexGuard, watch};
use tokio::task::AbortHandle;

use crate::auth_server_secret_store as server_secret_store;
use crate::cloud::relay_client_ledger;

pub mod ensure_pinned_relay_client;
#[cfg(test)]
mod tests;

/// `RelayManagedEndpointRuntimeConfig`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayManagedEndpointRuntimeConfig {
    pub provider_kind: String,
    pub connector_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_name: Option<String>,
}

impl fmt::Debug for RelayManagedEndpointRuntimeConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RelayManagedEndpointRuntimeConfig")
            .field("provider_kind", &self.provider_kind)
            .field("connector_token", &"<redacted>")
            .field("tunnel_id", &self.tunnel_id)
            .field("tunnel_name", &self.tunnel_name)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum CloudManagedEndpointRuntimeStatus {
    Disabled,
    Failed {
        provider_kind: String,
        /// `"unsupported-platform" | "not-installed" | "spawn-failed"`.
        failure: &'static str,
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tunnel_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tunnel_name: Option<String>,
    },
    Running {
        provider_kind: String,
        pid: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        tunnel_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tunnel_name: Option<String>,
    },
    Unsupported {
        provider_kind: String,
    },
}

/// What the running cloudflared reports about itself. `None` fields are not known yet.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorFacts {
    pub pid: u32,
    pub ready_connections: Option<f64>,
    /// The public tunnel hostname from the remote config cloudflared receives once it connects.
    pub hostname: Option<String>,
    /// The local origin that remote config routes the public hostname to.
    pub origin: Option<String>,
    pub protocol: Option<String>,
}

/// `ChildProcess.make`: what the connector is started with.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectorCommand {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub detached: bool,
    pub shell: bool,
    pub stderr: &'static str,
    pub stdout: &'static str,
}

/// `ChildProcessSpawner.ChildProcessHandle`.
pub trait ChildProcessHandle: Send + Sync + 'static {
    fn pid(&self) -> u32;
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>>;
    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>>;
    fn kill(&self) -> BoxFuture<'static, Result<(), String>>;
    /// stdout and stderr together. Only the first call gets the stream.
    fn all(&self) -> BoxStream<'static, Result<Vec<u8>, String>>;
}

pub trait ChildProcessSpawner: Send + Sync + 'static {
    fn spawn(
        &self,
        command: ConnectorCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>>;
}

/// The `RelayClient.RelayClient` methods the runtime calls.
pub trait RelayClient: Send + Sync + 'static {
    fn resolve(&self) -> BoxFuture<'static, RelayClientStatus>;
    fn install(&self) -> BoxFuture<'static, Result<AvailableRelayClient, RelayClientInstallError>>;
    fn prune_managed_versions(&self) -> BoxFuture<'static, ()>;
}

/// Forgets a recorded relay client once it has stopped.
pub type ForgetRelayClient = Box<dyn FnOnce() + Send>;

pub trait RelayClientLedger: Send + Sync + 'static {
    fn track(&self, pid: u32) -> BoxFuture<'static, ForgetRelayClient>;
}

impl RelayClientLedger for relay_client_ledger::RelayClientLedger {
    fn track(&self, pid: u32) -> BoxFuture<'static, ForgetRelayClient> {
        // A pid the ledger cannot hold is not recorded.
        let forget = match i32::try_from(pid) {
            Ok(pid) => relay_client_ledger::RelayClientLedger::track(self, pid),
            Err(_) => Box::new(|| {}),
        };
        futures::future::ready(forget).boxed()
    }
}

/// The `ServerSecretStore` methods the runtime calls.
pub trait ServerSecretStore: Send + Sync + 'static {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, name: &str, value: &[u8]) -> Result<(), String>;
}

impl ServerSecretStore for server_secret_store::ServerSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        server_secret_store::ServerSecretStore::get(self, name).map_err(|error| error.to_string())
    }

    fn set(&self, name: &str, value: &[u8]) -> Result<(), String> {
        server_secret_store::ServerSecretStore::set(self, name, value)
            .map_err(|error| error.to_string())
    }
}

/// `HttpClient.get`: the status and body of the connector's metrics server.
pub type HttpGet =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(u16, Vec<u8>), String>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
}

impl LogLevel {
    fn label(self) -> &'static str {
        match self {
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
        }
    }
}

/// The server's own loggers.
pub type Logger = Arc<dyn Fn(LogLevel, &str, Option<&Value>) + Send + Sync>;

pub struct CloudManagedEndpointRuntimeDependencies {
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub relay_client: Arc<dyn RelayClient>,
    pub relay_client_ledger: Arc<dyn RelayClientLedger>,
    pub secrets: Arc<dyn ServerSecretStore>,
    pub http_client: HttpGet,
    /// `ManagedLimits.allowsConnect(policy)`.
    pub connect_allowed: bool,
    /// `HostProcess.Environment`.
    pub env: HashMap<String, String>,
    pub logs_dir: String,
    pub logger: Logger,
    /// Whether the server's minimum log level lets debug entries through.
    pub debug_logging: bool,
    /// `Clock.currentTimeMillis`.
    pub current_time_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Turns `true` once the server has received SIGINT or SIGTERM.
    pub shutdown_signal_received: watch::Receiver<bool>,
}

/// `Queue.sliding(1)`.
pub(crate) struct SlidingQueue<T> {
    slot: Mutex<Option<T>>,
    offered: Notify,
}

impl<T: Send + 'static> SlidingQueue<T> {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(None),
            offered: Notify::new(),
        })
    }

    pub(crate) fn offer(&self, value: T) {
        *lock(&self.slot) = Some(value);
        self.offered.notify_one();
    }

    /// `Stream.fromQueue`.
    pub(crate) fn stream(self: &Arc<Self>) -> BoxStream<'static, T> {
        stream::unfold(Arc::clone(self), |queue| async move {
            loop {
                let value = lock(&queue.slot).take();
                if let Some(value) = value {
                    return Some((value, queue));
                }
                queue.offered.notified().await;
            }
        })
        .boxed()
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tasks and finalizers `ActiveConnector.scope` owns.
#[derive(Default)]
pub(crate) struct ConnectorScope {
    pub(crate) tasks: Vec<AbortHandle>,
    pub(crate) forget_relay_client: Option<ForgetRelayClient>,
    /// The connector this one replaces, stopped once this one registers or stops.
    pub(crate) retiring: Option<Arc<ActiveConnector>>,
}

pub(crate) struct ActiveConnector {
    pub(crate) child: Arc<dyn ChildProcessHandle>,
    pub(crate) executable: AvailableRelayClient,
    pub(crate) scope: Mutex<ConnectorScope>,
    pub(crate) config_key: String,
    pub(crate) config: RelayManagedEndpointRuntimeConfig,
    pub(crate) started_at_millis: i64,
    pub(crate) registered: watch::Sender<bool>,
    pub(crate) metrics_address: watch::Sender<Option<String>>,
    pub(crate) protocol: Mutex<Option<String>>,
}

// An instantly failing relay client otherwise respawns ~100 times/sec.
const RELAY_RESTART_STABLE_UPTIME_MS: i64 = 30_000;
const RELAY_RESTART_BACKOFF_BASE_MS: u64 = 1_000;
const RELAY_RESTART_BACKOFF_MAX_MS: u64 = 60_000;
// Newly created tunnels can fail authorization briefly while Cloudflare propagates their token.
pub(crate) const TUNNEL_AUTHORIZATION_FAILURES_BEFORE_RECOVERY: u32 = 4;
// Unknown rejection wording can leave a dead tunnel unconnected; periodically request recovery.
pub(crate) const CONNECTOR_REGISTRATION_TIMEOUT: Duration = Duration::from_secs(3 * 60);
// cloudflared resolves edges only at startup and can keep dialing stale addresses after a network change.
pub(crate) const CONNECTOR_READINESS_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const CONNECTOR_READINESS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const CONNECTOR_NOT_READY_CHECKS_BEFORE_RESTART: u32 = 6;
pub(crate) const CONNECTOR_NOT_READY_CHECKS_MAX: u32 = 60;
pub(crate) static RELAY_CLIENT_METRICS_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)Starting metrics server on (127\.0\.0\.1:[0-9]+)/metrics(?-u:\b)").ok()
});
pub(crate) static RELAY_CLIENT_PROTOCOL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u:\b)protocol=([0-9A-Za-z_]+)").ok());
// cloudflared's metrics server: `/ready` answers 200 or 503 with this body, and
// `/config` holds the ingress rules the edge pushed after the first connection.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectorReadyBody {
    pub(crate) ready_connections: f64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ConnectorConfigBody {
    pub(crate) config: ConnectorConfig,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ConnectorConfig {
    #[serde(default)]
    pub(crate) ingress: Option<Vec<ConnectorIngressRule>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ConnectorIngressRule {
    pub(crate) hostname: Option<String>,
    pub(crate) service: Option<String>,
}

// Registration resets cloudflared's own fallback, even when QUIC stalls again
// immediately. Keep that evidence across registrations and connector restarts.
pub(crate) const QUIC_STALLS_BEFORE_HTTP2: usize = 30;
pub(crate) const QUIC_STALL_WINDOW_MS: i64 = 5 * 60_000;
// Retry QUIC on a later startup after transient failures or network changes; reuse never renews this hint.
const HTTP2_FALLBACK_TTL_MS: f64 = 24.0 * 60.0 * 60_000.0;
pub(crate) const HTTP2_FALLBACK_STATE: &str = "cloud-endpoint-http2-fallback";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Http2Fallback {
    fell_back_at: f64,
}

fn decode_http2_fallback(bytes: &[u8]) -> Option<Http2Fallback> {
    serde_json::from_str(&String::from_utf8_lossy(bytes)).ok()
}

pub(crate) fn encode_http2_fallback(fell_back_at: i64) -> String {
    format!("{{\"fellBackAt\":{fell_back_at}}}")
}

// A failed background install of the pinned relay client is retried no sooner
// than this, so a crash-looping connector or an offline host does not redownload
// on every reconcile.
pub(crate) const RELAY_CLIENT_INSTALL_RETRY_INTERVAL_MS: i64 = 10 * 60_000;
pub const RELAY_CLIENT_LOG_FILE: &str = "relay-client.ndjson";
const RELAY_CLIENT_LOG_MAX_BYTES: usize = 1024 * 1024;

/// Preserve user-chosen PATH binaries and overrides; CLI downloads require consent.
pub(crate) fn needs_pinned_relay_client(executable: &RelayClientStatus) -> bool {
    match executable {
        RelayClientStatus::Missing { .. } => true,
        RelayClientStatus::Available {
            executable_path,
            source,
            version,
        } => needs_pinned_available(&AvailableRelayClient {
            executable_path: executable_path.clone(),
            source: *source,
            version: version.clone(),
        }),
        RelayClientStatus::Unsupported { .. } => false,
    }
}

pub(crate) fn needs_pinned_available(executable: &AvailableRelayClient) -> bool {
    executable.source == RelayClientExecutableSource::Managed
        && !is_pinned_managed_relay_client(executable)
}

static REGISTERED_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)Registered tunnel connection(?-u:\b)").ok());
// cloudflared logs a browser closing its request mid-stream as ERR; the tunnel itself is fine.
static ABANDONED_REQUEST_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?-u:\b)ERR\s+(?:Request failed\s+)?error="Incoming request ended abruptly: context canceled"(?:\s|$)"#,
    )
    .ok()
});
// cloudflared uses zerolog FTL/PNC for fatal/panic; classify them above debug too.
static WARNING_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u:\b)(?:ERR|WRN|FTL|PNC)(?-u:\b)").ok());
static UNREGISTERED_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)INF(?-u:\b).*(?-u:\b)Unregistered tunnel connection(?-u:\b)").ok()
});
static REGISTER_ERROR_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)Register tunnel error from server side(?-u:\b)").ok()
});
static REJECTED_ERROR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)error="(?:Unauthorized:[^"]*|Failed to get tunnel|Tunnel not found|Record for tunnel not found|Invalid tunnel secret)""#,
    )
    .ok()
});

fn matches(pattern: &LazyLock<Option<Regex>>, line: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(line))
}

/// Returns `"connected" | "unregistered" | "warning" | "debug"`.
pub fn classify_relay_client_output(line: &str) -> &'static str {
    if matches(&REGISTERED_LINE, line) {
        return "connected";
    }
    if matches(&ABANDONED_REQUEST_LINE, line) {
        return "debug";
    }
    if matches(&WARNING_LINE, line) {
        return "warning";
    }
    if matches(&UNREGISTERED_LINE, line) {
        "unregistered"
    } else {
        "debug"
    }
}

/// Edge rejection wording varies; any Unauthorized registration error counts.
pub fn is_rejected_relay_client_tunnel_output(line: &str) -> bool {
    matches(&REGISTER_ERROR_LINE, line) && matches(&REJECTED_ERROR, line)
}

pub fn is_retryable_managed_endpoint_runtime_status(status: &Value) -> bool {
    status.get("status").and_then(Value::as_str) == Some("failed")
        && matches!(
            status.get("failure").and_then(Value::as_str),
            Some("not-installed" | "spawn-failed")
        )
}

pub(crate) fn runtime_config_key(config: &RelayManagedEndpointRuntimeConfig) -> String {
    json!({
        "providerKind": config.provider_kind,
        "connectorToken": config.connector_token,
        "tunnelId": config.tunnel_id,
        "tunnelName": config.tunnel_name,
    })
    .to_string()
}

/// `{ pid, tunnelId, tunnelName, ...extra }`; unset ids are left out as JSON does.
pub(crate) fn connector_attributes(
    pid: Option<u32>,
    config: &RelayManagedEndpointRuntimeConfig,
    extra: Value,
) -> Value {
    let mut attributes = Map::new();
    if let Some(pid) = pid {
        attributes.insert("pid".to_owned(), json!(pid));
    }
    if let Value::Object(extra) = extra {
        attributes.extend(extra);
    }
    if let Some(tunnel_id) = &config.tunnel_id {
        attributes.insert("tunnelId".to_owned(), json!(tunnel_id));
    }
    if let Some(tunnel_name) = &config.tunnel_name {
        attributes.insert("tunnelName".to_owned(), json!(tunnel_name));
    }
    Value::Object(attributes)
}

struct RelayClientLogFile {
    sink: RotatingFileSink,
    write_failure_reported: bool,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) active: Option<Arc<ActiveConnector>>,
    pub(crate) desired_config: Option<RelayManagedEndpointRuntimeConfig>,
    pub(crate) restart_delay: u64,
    pub(crate) install_in_flight: bool,
    pub(crate) last_install_failure_at: Option<i64>,
    pub(crate) pruned: bool,
    pub(crate) retry_loop_running: bool,
    pub(crate) not_ready_checks_before_restart: u32,
    pub(crate) http2: bool,
    pub(crate) quic_stalls: Vec<i64>,
    /// The tasks forked into the runtime's own scope.
    pub(crate) runtime_scope: Vec<AbortHandle>,
    /// A link that was still under way at the end must not start a connector.
    pub(crate) is_shut_down: bool,
}

pub struct CloudManagedEndpointRuntime {
    pub(crate) deps: CloudManagedEndpointRuntimeDependencies,
    pub(crate) state: Mutex<State>,
    pub(crate) reconcile_semaphore: Arc<tokio::sync::Mutex<()>>,
    link_state_semaphore: tokio::sync::Mutex<()>,
    pub(crate) recovery_requests: Arc<SlidingQueue<RelayManagedEndpointRuntimeConfig>>,
    pub(crate) tunnel_connections: Arc<SlidingQueue<()>>,
    pub(crate) readiness_changes: Arc<SlidingQueue<()>>,
    pub(crate) transport_chosen_by_user: bool,
    relay_client_log: Option<Mutex<RelayClientLogFile>>,
    relay_client_log_path: String,
}

/// `make`. Call `shutdown` where the TypeScript scope closes.
pub fn make(deps: CloudManagedEndpointRuntimeDependencies) -> Arc<CloudManagedEndpointRuntime> {
    let relay_client_log_path = std::path::Path::new(&deps.logs_dir)
        .join(RELAY_CLIENT_LOG_FILE)
        .to_string_lossy()
        .into_owned();
    let transport_chosen_by_user = deps.env.contains_key("TUNNEL_TRANSPORT_PROTOCOL");
    let previous_fallback = if transport_chosen_by_user {
        None
    } else {
        deps.secrets
            .get(HTTP2_FALLBACK_STATE)
            .ok()
            .flatten()
            .and_then(|bytes| decode_http2_fallback(&bytes))
    };
    let now = (deps.current_time_millis)() as f64;
    let http2 = previous_fallback.is_some_and(|previous| {
        now >= previous.fell_back_at && now - previous.fell_back_at < HTTP2_FALLBACK_TTL_MS
    });
    // Synchronous appends avoid a flush timer for this low-volume log.
    let relay_client_log = match RotatingFileSink::new(RotatingFileSinkOptions {
        file_path: relay_client_log_path.clone(),
        max_bytes: RELAY_CLIENT_LOG_MAX_BYTES as i64,
        max_files: 2,
        throw_on_error: Some(true),
    }) {
        Ok(sink) => Some(Mutex::new(RelayClientLogFile {
            sink,
            write_failure_reported: false,
        })),
        Err(error) => {
            (deps.logger)(
                LogLevel::Warn,
                "Relay client log unavailable",
                Some(&json!({
                    "filePath": relay_client_log_path,
                    "cause": error.to_string(),
                })),
            );
            None
        }
    };
    Arc::new(CloudManagedEndpointRuntime {
        deps,
        state: Mutex::new(State {
            not_ready_checks_before_restart: CONNECTOR_NOT_READY_CHECKS_BEFORE_RESTART,
            http2,
            ..State::default()
        }),
        reconcile_semaphore: Arc::new(tokio::sync::Mutex::new(())),
        link_state_semaphore: tokio::sync::Mutex::new(()),
        recovery_requests: SlidingQueue::new(),
        tunnel_connections: SlidingQueue::new(),
        readiness_changes: SlidingQueue::new(),
        transport_chosen_by_user,
        relay_client_log,
        relay_client_log_path,
    })
}

impl CloudManagedEndpointRuntime {
    /// Logs to the server's loggers and to the relay client's own log.
    pub(crate) fn log(&self, level: LogLevel, message: &str, attributes: Option<Value>) {
        (self.deps.logger)(level, message, attributes.as_ref());
        if level == LogLevel::Debug && !self.deps.debug_logging {
            return;
        }
        let Some(log) = &self.relay_client_log else {
            return;
        };
        let timestamp =
            crate::iso::format((self.deps.current_time_millis)() as f64).unwrap_or_default();
        let entry = json!({
            "message": match attributes {
                Some(attributes) => json!([message, attributes]),
                None => json!(message),
            },
            "level": level.label(),
            "timestamp": timestamp,
        })
        .to_string();
        let bytes = entry.len() + 1;
        let line = if bytes <= RELAY_CLIENT_LOG_MAX_BYTES {
            format!("{entry}\n")
        } else {
            let omitted = json!({
                "timestamp": timestamp,
                "level": level.label(),
                "message": [
                    "Relay client log entry omitted: exceeds 1 MiB",
                    { "bytes": bytes },
                ],
            });
            format!("{omitted}\n")
        };
        let mut log = lock(log);
        if log.sink.write(line.as_bytes()).is_err() && !log.write_failure_reported {
            log.write_failure_reported = true;
            (self.deps.logger)(
                LogLevel::Warn,
                "Relay client log unavailable",
                Some(&json!({ "filePath": self.relay_client_log_path })),
            );
        }
    }

    pub(crate) fn now(&self) -> i64 {
        (self.deps.current_time_millis)()
    }

    pub(crate) fn active(&self) -> Option<Arc<ActiveConnector>> {
        lock(&self.state).active.clone()
    }

    pub(crate) fn desired_config(&self) -> Option<RelayManagedEndpointRuntimeConfig> {
        lock(&self.state).desired_config.clone()
    }

    pub(crate) async fn lock_reconcile(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.reconcile_semaphore).lock_owned().await
    }

    /// `Effect.forkIn(effect, runtimeScope)`.
    pub(crate) fn fork_in_runtime_scope(&self, effect: impl Future<Output = ()> + Send + 'static) {
        let task = tokio::spawn(effect).abort_handle();
        let mut state = lock(&self.state);
        state.runtime_scope.retain(|task| !task.is_finished());
        state.runtime_scope.push(task);
    }

    /// Closes the runtime scope: the connector is removed and every forked task ends.
    pub async fn shutdown(self: &Arc<Self>) {
        lock(&self.state).is_shut_down = true;
        self.apply_config(None).await;
        let tasks = std::mem::take(&mut lock(&self.state).runtime_scope);
        for task in tasks {
            task.abort();
        }
    }

    /// Serializes updates to the persisted cloud link state.
    pub async fn with_link_state_lock<A>(&self, effect: impl Future<Output = A>) -> A {
        let _permit = self.link_state_semaphore.lock().await;
        effect.await
    }

    /// `stopConnector`. The calling task is left running: it may be one the connector owns.
    pub(crate) fn stop_connector<'a>(
        &'a self,
        connector: Option<Arc<ActiveConnector>>,
    ) -> BoxFuture<'a, ()> {
        async move {
            let Some(connector) = connector else {
                return;
            };
            let (tasks, forget, retiring) = {
                let mut scope = lock(&connector.scope);
                (
                    std::mem::take(&mut scope.tasks),
                    scope.forget_relay_client.take(),
                    scope.retiring.take(),
                )
            };
            let current = tokio::task::try_id();
            for task in tasks {
                if Some(task.id()) != current {
                    task.abort();
                }
            }
            self.stop_connector(retiring).await;
            let killed = connector.child.kill().await;
            if let Some(forget) = forget {
                forget();
            }
            if killed.is_ok() {
                self.log(
                    LogLevel::Info,
                    "Relay client stopped",
                    Some(json!({ "pid": connector.child.pid() })),
                );
            }
        }
        .boxed()
    }

    pub(crate) async fn stop_active(&self) {
        let active = lock(&self.state).active.take();
        self.stop_connector(active).await;
    }

    fn is_current(&self, connector: &ActiveConnector) -> bool {
        self.active().is_some_and(|active| {
            active.child.pid() == connector.child.pid() && active.config_key == connector.config_key
        })
    }

    /// Lives until connector exit and starts replacements.
    pub(crate) fn supervise_connector(
        self: Arc<Self>,
        connector: Arc<ActiveConnector>,
    ) -> BoxFuture<'static, ()> {
        async move {
            let result = connector.child.exit_code().await;
            if !self.is_current(&connector) {
                return;
            }
            let uptime_millis = self.now() - connector.started_at_millis;
            // Back off outside the semaphore so config changes remain responsive; recheck config afterwards.
            let restart_delay_millis = {
                let mut state = lock(&self.state);
                let current = state.restart_delay;
                if uptime_millis >= RELAY_RESTART_STABLE_UPTIME_MS {
                    state.restart_delay = 0;
                    0
                } else {
                    state.restart_delay = if current == 0 {
                        RELAY_RESTART_BACKOFF_BASE_MS
                    } else {
                        (current * 2).min(RELAY_RESTART_BACKOFF_MAX_MS)
                    };
                    current
                }
            };
            let pid = connector.child.pid();
            if restart_delay_millis > 0 {
                self.log(
                    LogLevel::Warn,
                    "Relay client is crash-looping; delaying restart",
                    Some(connector_attributes(
                        Some(pid),
                        &connector.config,
                        json!({
                            "uptimeMillis": uptime_millis,
                            "restartDelayMillis": restart_delay_millis,
                        }),
                    )),
                );
                tokio::time::sleep(Duration::from_millis(restart_delay_millis)).await;
            }
            let _permit = self.lock_reconcile().await;
            if !self.is_current(&connector) {
                return;
            }
            lock(&self.state).active = None;
            self.stop_connector(Some(Arc::clone(&connector))).await;

            let Some(desired_config) = self.desired_config() else {
                return;
            };
            if *self.deps.shutdown_signal_received.borrow()
                || desired_config.provider_kind != "cloudflare_tunnel"
                || runtime_config_key(&desired_config) != connector.config_key
            {
                return;
            }

            let exit = match result {
                Ok(exit_code) => json!({ "exitCode": exit_code }),
                Err(cause) => json!({ "cause": cause }),
            };
            self.log(
                LogLevel::Warn,
                "Relay client exited; restarting",
                Some(connector_attributes(Some(pid), &connector.config, exit)),
            );
            self.recovery_requests.offer(connector.config.clone());
            self.reconcile_config(Some(desired_config)).await;
        }
        .boxed()
    }

    /// Keep the old connector until its replacement registers, preserving the relay connection.
    pub(crate) fn install_pinned_relay_client(self: Arc<Self>) -> BoxFuture<'static, ()> {
        async move {
            if std::mem::replace(&mut lock(&self.state).install_in_flight, true) {
                return;
            }
            let _in_flight = InstallInFlight(Arc::clone(&self));
            self.log(
                LogLevel::Info,
                "Installing the pinned relay client",
                Some(json!({ "version": CLOUDFLARED_VERSION })),
            );
            match self.deps.relay_client.install().await {
                Ok(installed) => {
                    lock(&self.state).last_install_failure_at = None;
                    self.move_to_installed(installed).await;
                }
                Err(error) => {
                    let failed_at = self.now();
                    lock(&self.state).last_install_failure_at = Some(failed_at);
                    self.log(
                        LogLevel::Warn,
                        "Could not install the pinned relay client",
                        Some(json!({
                            "reason": error.reason.as_str(),
                            "message": error.message,
                            "cause": error.cause,
                        })),
                    );
                }
            }
        }
        .boxed()
    }

    async fn move_to_installed(self: &Arc<Self>, installed: AvailableRelayClient) {
        let _permit = self.lock_reconcile().await;
        let Some(desired_config) = self.desired_config() else {
            return;
        };
        if desired_config.provider_kind != "cloudflare_tunnel" {
            return;
        }
        let active = self.active();
        // Self-updated binaries share the pinned path; compare versions to detect replacements.
        if active.as_ref().is_some_and(|active| {
            active.executable.executable_path == installed.executable_path
                && active.executable.version == installed.version
        }) {
            return;
        }
        // A scanner can block a fresh binary's probe; retry instead of restarting onto the older binary.
        let resolved = self.deps.relay_client.resolve().await;
        let ready = matches!(
            &resolved,
            RelayClientStatus::Available { executable_path, version, .. }
                if *executable_path == installed.executable_path && *version == installed.version
        );
        if !ready {
            return;
        }
        let mut moving = json!({ "version": installed.version });
        if let Some(active) = &active {
            moving["previousVersion"] = json!(active.executable.version);
        }
        self.log(
            LogLevel::Info,
            "Relay client installed; moving the connector to it",
            Some(moving),
        );
        let previous = lock(&self.state).active.take();
        let status = self.reconcile_config(Some(desired_config.clone())).await;
        let Some(next) = self.active() else {
            self.log(
                LogLevel::Warn,
                "Relay client did not start after the update",
                serde_json::to_value(&status).ok(),
            );
            // The supervisor skips exits while detached; request recovery explicitly.
            let previous_running = match &previous {
                Some(previous) => previous.child.is_running().await.unwrap_or(false),
                None => false,
            };
            if previous_running {
                lock(&self.state).active = previous;
            } else {
                self.stop_connector(previous).await;
                self.recovery_requests.offer(desired_config);
            }
            return;
        };
        if previous.is_some() {
            lock(&next.scope).retiring = previous;
            let runtime = Arc::clone(self);
            let replacement = Arc::clone(&next);
            let task = tokio::spawn(async move {
                let mut registered = replacement.registered.subscribe();
                if registered.wait_for(|registered| *registered).await.is_ok() {
                    let previous = lock(&replacement.scope).retiring.take();
                    // Its own task: stopping the replacement aborts this one, and the
                    // older connector's kill and ledger entry must still finish.
                    let stop = tokio::spawn(async move { runtime.stop_connector(previous).await });
                    let _ = stop.await;
                }
            });
            lock(&next.scope).tasks.push(task.abort_handle());
        }
    }
}

struct InstallInFlight(Arc<CloudManagedEndpointRuntime>);

impl Drop for InstallInFlight {
    fn drop(&mut self) {
        lock(&self.0.state).install_in_flight = false;
    }
}

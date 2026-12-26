#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/mcp/McpSessionRegistry.ts` lines 1–426: MCP credentials and
//! inference gateway credentials, their liveness and their revocation.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ortres_provider::provider_core::server_inference_gateway::{CredentialLease, ThreadOf};
use ortres_provider::provider_failure::encode_uri_component;
use ortres_provider::server_mcp_session::{InferenceGatewayCredential, McpProviderSessionConfig};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::auth_utils::base64_url_encode;
use crate::mcp::mcp_invocation_context::{McpCapability, McpInvocationScope, McpThreadCaller};

#[derive(Debug, Clone, Default)]
pub struct McpCredentialRequest {
    pub thread_id: String,
    pub provider_instance_id: String,
    pub browser_tools_available: Option<bool>,
    pub capabilities: Option<HashSet<McpCapability>>,
    pub subagent: Option<bool>,
    pub inference_server: Option<PinnedInferenceServer>,
}

#[derive(Clone, PartialEq)]
pub struct PinnedInferenceServer {
    pub id: String,
    pub config: Value,
}

impl std::fmt::Debug for PinnedInferenceServer {
    /// Leaves out `config`, which holds the server's API key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedInferenceServer")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq)]
pub struct InferenceCaller {
    pub server_id: String,
    pub pinned: Value,
    pub thread_id: Option<String>,
    pub provider_session_id: Option<String>,
    pub provider_instance_id: Option<String>,
}

impl std::fmt::Debug for InferenceCaller {
    /// Leaves out `pinned`, which holds the server's API key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferenceCaller")
            .field("server_id", &self.server_id)
            .field("thread_id", &self.thread_id)
            .field("provider_session_id", &self.provider_session_id)
            .field("provider_instance_id", &self.provider_instance_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct McpIssuedCredential {
    pub config: McpProviderSessionConfig,
}

pub trait McpSessionRegistryShape: Send + Sync {
    fn issue(&self, request: &McpCredentialRequest) -> McpIssuedCredential;
    fn resolve(&self, raw_token: &str) -> Option<McpInvocationScope>;
    fn resolve_inference(&self, raw_token: &str) -> Option<InferenceCaller>;
    fn issue_background_inference(
        &self,
        server: &PinnedInferenceServer,
        provider_instance_id: Option<&str>,
    ) -> (InferenceGatewayCredential, CredentialLease);
    fn attribute_harness_sessions(
        &self,
        provider_instance_id: &str,
        thread_of: ThreadOf,
    ) -> CredentialLease;
    fn harness_session_thread(
        &self,
        provider_instance_id: &str,
        harness_session_id: &str,
    ) -> Option<String>;
    fn touch(&self, thread_id: &str);
    fn revoke_provider_session(&self, provider_session_id: &str);
    fn revoke_thread(&self, thread_id: &str);
    fn revoke_all(&self);
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct AliveMark {
    wall_ms: f64,
    monotonic_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialKind {
    Mcp,
    Inference,
}

enum CredentialRecord {
    Mcp {
        token_hash: String,
        scope: McpInvocationScope,
        last_alive: AliveMark,
        expired: bool,
    },
    Inference {
        token_hash: String,
        caller: InferenceCaller,
        last_alive: AliveMark,
        expired: bool,
        expires_at: Option<f64>,
    },
}

fn thread_of(record: &CredentialRecord) -> Option<&str> {
    match record {
        CredentialRecord::Mcp { scope, .. } => scope
            .thread
            .as_ref()
            .map(|thread| thread.thread_id.as_str()),
        CredentialRecord::Inference { caller, .. } => caller.thread_id.as_deref(),
    }
}

fn provider_session_of(record: &CredentialRecord) -> Option<&str> {
    match record {
        CredentialRecord::Mcp { scope, .. } => scope
            .thread
            .as_ref()
            .map(|thread| thread.provider_session_id.as_str()),
        CredentialRecord::Inference { caller, .. } => caller.provider_session_id.as_deref(),
    }
}

impl CredentialRecord {
    fn token_hash(&self) -> &str {
        match self {
            Self::Mcp { token_hash, .. } | Self::Inference { token_hash, .. } => token_hash,
        }
    }

    fn kind(&self) -> CredentialKind {
        match self {
            Self::Mcp { .. } => CredentialKind::Mcp,
            Self::Inference { .. } => CredentialKind::Inference,
        }
    }

    fn last_alive(&self) -> AliveMark {
        match self {
            Self::Mcp { last_alive, .. } | Self::Inference { last_alive, .. } => *last_alive,
        }
    }

    fn set_last_alive(&mut self, alive: AliveMark) {
        match self {
            Self::Mcp { last_alive, .. } | Self::Inference { last_alive, .. } => {
                *last_alive = alive
            }
        }
    }

    fn is_expired(&self) -> bool {
        match self {
            Self::Mcp { expired, .. } | Self::Inference { expired, .. } => *expired,
        }
    }

    fn set_expired(&mut self, value: bool) {
        match self {
            Self::Mcp { expired, .. } | Self::Inference { expired, .. } => *expired = value,
        }
    }

    fn expires_at(&self) -> Option<f64> {
        match self {
            Self::Mcp { .. } => None,
            Self::Inference { expires_at, .. } => *expires_at,
        }
    }
}

enum ResolvedRecord {
    Mcp(Box<McpInvocationScope>),
    Inference(InferenceCaller),
}

struct RegistryState {
    records: HashMap<String, CredentialRecord>,
}

#[derive(Clone, Default)]
pub struct McpSessionRegistryOptions {
    pub liveness_window_ms: Option<f64>,
    pub now: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
}

/// `/mcp` is outside environment auth, so idle tokens stop authenticating.
const DEFAULT_LIVENESS_WINDOW_MS: f64 = 24.0 * 60.0 * 60.0 * 1_000.0;

/// Discovery and text generation finish well inside this; their scope usually revokes sooner.
pub const BACKGROUND_INFERENCE_TTL_MS: f64 = 15.0 * 60.0 * 1_000.0;

fn bytes_to_hex(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

fn token_from_bytes(bytes: &[u8]) -> String {
    base64_url_encode(bytes)
}

fn idle_ms(since: AliveMark, now: AliveMark) -> f64 {
    (now.wall_ms - since.wall_ms).max(now.monotonic_ms - since.monotonic_ms)
}

pub fn get_http_mcp_endpoint_host(address: IpAddr) -> String {
    if address.is_unspecified() {
        "127.0.0.1".to_owned()
    } else {
        match address {
            IpAddr::V4(ipv4) => ipv4.to_string(),
            IpAddr::V6(ipv6) => format!("[{ipv6}]"),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hash_token(token: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(token.as_bytes());
    bytes_to_hex(&digest.finalize())
}

fn mint_token() -> (String, String) {
    let mut bytes = [0u8; 32];
    // TS uses Effect.orDie here; the shared sync API has no error channel and this crate
    // forbids unwrap/expect/panic, so a failed OS read falls back to UUID bytes.
    if getrandom::fill(&mut bytes).is_err() {
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    let raw_token = token_from_bytes(&bytes);
    let token_hash = hash_token(&raw_token);
    (raw_token, token_hash)
}

enum ClockSource {
    /// `options.now`: read once per mark and use the same timestamp for both clocks.
    Now(Arc<dyn Fn() -> f64 + Send + Sync>),
    Separate {
        wall_ms: Box<dyn Fn() -> f64 + Send + Sync>,
        monotonic_ms: Box<dyn Fn() -> f64 + Send + Sync>,
    },
}

struct Inner {
    environment_id: String,
    endpoint: String,
    liveness_window_ms: f64,
    clock: ClockSource,
    state: Mutex<RegistryState>,
    harness_sessions: Mutex<HashMap<String, Vec<ThreadOf>>>,
}

#[derive(Clone)]
pub struct McpSessionRegistry {
    inner: Arc<Inner>,
}

fn make_with_clock_source(
    environment_id: &str,
    http_server_address: Option<SocketAddr>,
    options: &McpSessionRegistryOptions,
    clock: ClockSource,
) -> McpSessionRegistry {
    let endpoint = match http_server_address {
        Some(address) => format!(
            "http://{}:{}/mcp",
            get_http_mcp_endpoint_host(address.ip()),
            address.port()
        ),
        None => "http://127.0.0.1/mcp".to_owned(),
    };
    McpSessionRegistry {
        inner: Arc::new(Inner {
            environment_id: environment_id.to_owned(),
            endpoint,
            liveness_window_ms: options
                .liveness_window_ms
                .unwrap_or(DEFAULT_LIVENESS_WINDOW_MS),
            clock,
            state: Mutex::new(RegistryState {
                records: HashMap::new(),
            }),
            harness_sessions: Mutex::new(HashMap::new()),
        }),
    }
}

fn make_with_clocks(
    environment_id: &str,
    http_server_address: Option<SocketAddr>,
    options: &McpSessionRegistryOptions,
    wall_ms: Box<dyn Fn() -> f64 + Send + Sync>,
    monotonic_ms: Box<dyn Fn() -> f64 + Send + Sync>,
) -> McpSessionRegistry {
    make_with_clock_source(
        environment_id,
        http_server_address,
        options,
        ClockSource::Separate {
            wall_ms,
            monotonic_ms,
        },
    )
}

/// `makeWithOptions`: the registry swallows the two `HttpServer` address shapes into an optional
/// inet address, and reads `environment.getEnvironmentId` through the passed id.
pub fn make_with_options(
    environment_id: &str,
    http_server_address: Option<SocketAddr>,
    options: &McpSessionRegistryOptions,
) -> McpSessionRegistry {
    let clock = match options.now.as_ref() {
        Some(now) => ClockSource::Now(Arc::clone(now)),
        None => {
            let base = Instant::now();
            ClockSource::Separate {
                wall_ms: Box::new(|| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_secs_f64() * 1_000.0)
                        .unwrap_or(0.0)
                }),
                monotonic_ms: Box::new(move || base.elapsed().as_secs_f64() * 1_000.0),
            }
        }
    };
    make_with_clock_source(environment_id, http_server_address, options, clock)
}

impl McpSessionRegistry {
    fn current_alive_mark(&self) -> AliveMark {
        match &self.inner.clock {
            ClockSource::Now(now) => {
                let timestamp = now();
                AliveMark {
                    wall_ms: timestamp,
                    monotonic_ms: timestamp,
                }
            }
            ClockSource::Separate {
                wall_ms,
                monotonic_ms,
            } => AliveMark {
                wall_ms: wall_ms(),
                monotonic_ms: monotonic_ms(),
            },
        }
    }

    fn gateway_base_url(&self, server_id: &str) -> String {
        let prefix = self
            .inner
            .endpoint
            .strip_suffix("/mcp")
            .unwrap_or(self.inner.endpoint.as_str());
        format!("{prefix}/inference/{}/v1", encode_uri_component(server_id))
    }

    fn store(&self, record: CredentialRecord) {
        let token_hash = record.token_hash().to_owned();
        let _ = lock(&self.inner.state).records.insert(token_hash, record);
    }

    fn resolve_record(&self, raw_token: &str, kind: CredentialKind) -> Option<ResolvedRecord> {
        if raw_token.is_empty() {
            return None;
        }
        let token_hash = hash_token(raw_token);
        let alive = self.current_alive_mark();
        let mut state = lock(&self.inner.state);
        let mut record = state.records.remove(&token_hash)?;
        if record.kind() != kind || record.is_expired() {
            let _ = state.records.insert(token_hash, record);
            return None;
        }
        let absolute_expired = record
            .expires_at()
            .is_some_and(|expires_at| alive.wall_ms > expires_at);
        if idle_ms(record.last_alive(), alive) > self.inner.liveness_window_ms || absolute_expired {
            if absolute_expired {
                let _ = state.records.insert(token_hash, record);
                return None;
            }
            record.set_expired(true);
            let _ = state.records.insert(token_hash, record);
            return None;
        }
        let result = match &record {
            CredentialRecord::Mcp { scope, .. } => ResolvedRecord::Mcp(Box::new(scope.clone())),
            CredentialRecord::Inference { caller, .. } => ResolvedRecord::Inference(caller.clone()),
        };
        record.set_last_alive(alive);
        let _ = state.records.insert(token_hash, record);
        Some(result)
    }

    fn revoke_where(&self, predicate: impl Fn(&CredentialRecord) -> bool) {
        let mut state = lock(&self.inner.state);
        state.records.retain(|_, record| !predicate(record));
    }
}

impl McpSessionRegistryShape for McpSessionRegistry {
    fn issue(&self, request: &McpCredentialRequest) -> McpIssuedCredential {
        let issued_alive = self.current_alive_mark();
        let provider_session_id = uuid::Uuid::new_v4().to_string();
        let (raw_token, token_hash) = mint_token();
        let browser_tools_available = request.browser_tools_available.unwrap_or(true);
        let mut capabilities: HashSet<McpCapability> = [
            McpCapability::Orchestration,
            McpCapability::Worktree,
            McpCapability::PullRequests,
            McpCapability::Issues,
        ]
        .into_iter()
        .collect();
        match &request.capabilities {
            Some(requested) => capabilities.extend(requested.iter().copied()),
            None => {
                if browser_tools_available {
                    capabilities.insert(McpCapability::Preview);
                }
            }
        }
        let scope = McpInvocationScope {
            environment_id: self.inner.environment_id.clone(),
            capabilities,
            issued_at: issued_alive.wall_ms,
            request_namespace: provider_session_id.clone(),
            thread: Some(McpThreadCaller {
                thread_id: request.thread_id.clone(),
                provider_session_id: provider_session_id.clone(),
                provider_instance_id: request.provider_instance_id.clone(),
                subagent: request.subagent == Some(true),
            }),
            client: None,
            // TS leaves these optional fields unset; None matches unset, and the shared
            // non-optional `workflows` bool defaults to off when unset.
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        };
        let browser_tools_granted = scope.capabilities.contains(&McpCapability::Preview);
        let scope_capabilities: HashSet<String> = scope
            .capabilities
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect();
        self.store(CredentialRecord::Mcp {
            token_hash,
            scope,
            last_alive: issued_alive,
            expired: false,
        });
        let mut inference_gateway = None;
        if let Some(server) = &request.inference_server {
            let (gateway_token, gateway_token_hash) = mint_token();
            self.store(CredentialRecord::Inference {
                token_hash: gateway_token_hash,
                caller: InferenceCaller {
                    server_id: server.id.clone(),
                    pinned: server.config.clone(),
                    thread_id: Some(request.thread_id.clone()),
                    provider_session_id: Some(provider_session_id.clone()),
                    provider_instance_id: Some(request.provider_instance_id.clone()),
                },
                last_alive: issued_alive,
                expired: false,
                expires_at: None,
            });
            inference_gateway = Some(InferenceGatewayCredential {
                server_id: server.id.clone(),
                base_url: self.gateway_base_url(&server.id),
                token: gateway_token,
            });
        }
        McpIssuedCredential {
            config: McpProviderSessionConfig {
                environment_id: self.inner.environment_id.clone(),
                thread_id: request.thread_id.clone(),
                provider_session_id,
                provider_instance_id: request.provider_instance_id.clone(),
                project_id: None,
                agent_profile_id: None,
                endpoint: self.inner.endpoint.clone(),
                authorization_header: format!("Bearer {raw_token}"),
                browser_tools_available: browser_tools_granted,
                capabilities: Some(scope_capabilities),
                agent_device_environment: None,
                inference_gateway,
                has_pending_wake: None,
            },
        }
    }

    fn resolve(&self, raw_token: &str) -> Option<McpInvocationScope> {
        match self.resolve_record(raw_token, CredentialKind::Mcp) {
            Some(ResolvedRecord::Mcp(scope)) => Some(*scope),
            _ => None,
        }
    }

    fn resolve_inference(&self, raw_token: &str) -> Option<InferenceCaller> {
        match self.resolve_record(raw_token, CredentialKind::Inference) {
            Some(ResolvedRecord::Inference(caller)) => Some(caller),
            _ => None,
        }
    }

    fn issue_background_inference(
        &self,
        server: &PinnedInferenceServer,
        provider_instance_id: Option<&str>,
    ) -> (InferenceGatewayCredential, CredentialLease) {
        let issued_alive = self.current_alive_mark();
        let (raw_token, token_hash) = mint_token();
        let expires_at = if provider_instance_id.is_none() {
            Some(issued_alive.wall_ms + BACKGROUND_INFERENCE_TTL_MS)
        } else {
            None
        };
        self.store(CredentialRecord::Inference {
            token_hash: token_hash.clone(),
            caller: InferenceCaller {
                server_id: server.id.clone(),
                pinned: server.config.clone(),
                thread_id: None,
                provider_session_id: None,
                provider_instance_id: provider_instance_id.map(str::to_owned),
            },
            last_alive: issued_alive,
            expired: false,
            expires_at,
        });
        let inner = Arc::clone(&self.inner);
        // Revoked here, not in the future: a dropped lease only spawns the future.
        let lease = CredentialLease::new(move || {
            let _ = lock(&inner.state).records.remove(&token_hash);
            Box::pin(std::future::ready(()))
        });
        (
            InferenceGatewayCredential {
                server_id: server.id.clone(),
                base_url: self.gateway_base_url(&server.id),
                token: raw_token,
            },
            lease,
        )
    }

    fn attribute_harness_sessions(
        &self,
        provider_instance_id: &str,
        thread_of: ThreadOf,
    ) -> CredentialLease {
        let instance = provider_instance_id.to_owned();
        {
            let mut sessions = lock(&self.inner.harness_sessions);
            let held = sessions.entry(instance.clone()).or_default();
            if !held
                .iter()
                .any(|registered| Arc::ptr_eq(registered, &thread_of))
            {
                held.push(Arc::clone(&thread_of));
            }
        }
        let inner = Arc::clone(&self.inner);
        CredentialLease::new(move || {
            let mut sessions = lock(&inner.harness_sessions);
            if let Some(held) = sessions.get_mut(&instance) {
                held.retain(|registered| !Arc::ptr_eq(registered, &thread_of));
                if held.is_empty() {
                    let _ = sessions.remove(&instance);
                }
            }
            Box::pin(std::future::ready(()))
        })
    }

    fn harness_session_thread(
        &self,
        provider_instance_id: &str,
        harness_session_id: &str,
    ) -> Option<String> {
        let held = lock(&self.inner.harness_sessions)
            .get(provider_instance_id)?
            .clone();
        held.iter()
            .find_map(|thread_of| thread_of(harness_session_id))
    }

    fn touch(&self, thread_id: &str) {
        let alive = self.current_alive_mark();
        let mut state = lock(&self.inner.state);
        let matching: Vec<String> = state
            .records
            .iter()
            .filter(|(_, record)| thread_of(record) == Some(thread_id))
            .map(|(token_hash, _)| token_hash.clone())
            .collect();
        for token_hash in matching {
            if let Some(record) = state.records.get_mut(&token_hash) {
                record.set_last_alive(alive);
                record.set_expired(false);
            }
        }
    }

    fn revoke_provider_session(&self, provider_session_id: &str) {
        self.revoke_where(|record| provider_session_of(record) == Some(provider_session_id));
    }

    fn revoke_thread(&self, thread_id: &str) {
        self.revoke_where(|record| thread_of(record) == Some(thread_id));
    }

    fn revoke_all(&self) {
        lock(&self.inner.state).records.clear();
    }
}

static ACTIVE_MCP_SESSION_REGISTRY: LazyLock<Mutex<Option<McpSessionRegistry>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn make(
    environment_id: &str,
    http_server_address: Option<SocketAddr>,
) -> (McpSessionRegistry, CredentialLease) {
    let registry = make_with_options(
        environment_id,
        http_server_address,
        &McpSessionRegistryOptions {
            liveness_window_ms: None,
            now: None,
        },
    );
    *lock(&ACTIVE_MCP_SESSION_REGISTRY) = Some(registry.clone());
    let inner = Arc::clone(&registry.inner);
    let lease = CredentialLease::new(move || {
        let mut active = lock(&ACTIVE_MCP_SESSION_REGISTRY);
        if active
            .as_ref()
            .is_some_and(|registry| Arc::ptr_eq(&registry.inner, &inner))
        {
            *active = None;
        }
        drop(active);
        Box::pin(std::future::ready(()))
    });
    (registry, lease)
}

pub fn layer(
    environment_id: &str,
    http_server_address: Option<SocketAddr>,
) -> (McpSessionRegistry, CredentialLease) {
    make(environment_id, http_server_address)
}

pub fn touch_active_mcp_thread(thread_id: &str) {
    let registry = lock(&ACTIVE_MCP_SESSION_REGISTRY).clone();
    if let Some(registry) = registry {
        registry.touch(thread_id);
    }
}

pub mod __testing {
    #[allow(unused_imports)]
    pub use super::make_with_options;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use ortres_provider::provider_core::server_inference_gateway::ThreadOf;

    use super::*;

    const ENVIRONMENT_ID: &str = "environment-1";
    const PORT: u16 = 43123;

    struct TestClockState {
        wall_ms: f64,
        monotonic_ms: f64,
    }

    fn pinned() -> Value {
        json!({
            "baseUrl": "http://localhost:8888/v1",
            "apiKey": "",
            "enabled": true,
        })
    }

    fn request(thread_id: &str, provider_instance_id: &str) -> McpCredentialRequest {
        McpCredentialRequest {
            thread_id: thread_id.to_owned(),
            provider_instance_id: provider_instance_id.to_owned(),
            browser_tools_available: None,
            capabilities: None,
            subagent: None,
            inference_server: None,
        }
    }

    fn make_fake_http_server(hostname: &str) -> Option<SocketAddr> {
        let ip: IpAddr = hostname.parse().expect("a fixed IP");
        Some(SocketAddr::new(ip, PORT))
    }

    fn fake_http_server() -> Option<SocketAddr> {
        make_fake_http_server("127.0.0.1")
    }

    fn token_of(config: &McpProviderSessionConfig) -> String {
        config
            .authorization_header
            .strip_prefix("Bearer ")
            .unwrap_or(&config.authorization_header)
            .trim_start()
            .to_owned()
    }

    fn fixed_clock(start: f64) -> (Arc<Mutex<f64>>, Arc<dyn Fn() -> f64 + Send + Sync>) {
        let timestamp = Arc::new(Mutex::new(start));
        let now = Arc::clone(&timestamp);
        let now: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(move || *now.lock().unwrap());
        (timestamp, now)
    }

    fn make_registry(
        now: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
        http_server: Option<SocketAddr>,
        liveness_window_ms: f64,
    ) -> McpSessionRegistry {
        make_with_options(
            ENVIRONMENT_ID,
            http_server,
            &McpSessionRegistryOptions {
                liveness_window_ms: Some(liveness_window_ms),
                now,
            },
        )
    }

    fn make_clock_registry(
        clock: Arc<Mutex<TestClockState>>,
        liveness_window_ms: f64,
    ) -> McpSessionRegistry {
        let wall_clock = Arc::clone(&clock);
        let monotonic_clock = Arc::clone(&clock);
        make_with_clocks(
            ENVIRONMENT_ID,
            fake_http_server(),
            &McpSessionRegistryOptions {
                liveness_window_ms: Some(liveness_window_ms),
                now: None,
            },
            Box::new(move || wall_clock.lock().unwrap().wall_ms),
            Box::new(move || monotonic_clock.lock().unwrap().monotonic_ms),
        )
    }

    fn set_time(clock: &Arc<Mutex<TestClockState>>, wall_ms: f64) {
        clock.lock().unwrap().wall_ms = wall_ms;
    }

    fn adjust(clock: &Arc<Mutex<TestClockState>>, delta_ms: f64) {
        let mut state = clock.lock().unwrap();
        state.wall_ms += delta_ms;
        state.monotonic_ms += delta_ms;
    }

    fn active_registry_is(registry: &McpSessionRegistry) -> bool {
        lock(&ACTIVE_MCP_SESSION_REGISTRY)
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(&active.inner, &registry.inner))
    }

    #[test]
    fn now_is_read_once_per_alive_mark() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let now: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            1_000.0
        });
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let mut issued_request = request("thread-once", "codex");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = registry.issue(&issued_request);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let token = token_of(&issued.config);
        let resolved = registry.resolve(&token).expect("resolved");
        assert_eq!(resolved.issued_at, 1_000.0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        registry.touch("thread-once");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn make_sets_the_active_registry_until_the_matching_scope_releases() {
        let (first, first_lease) = make(ENVIRONMENT_ID, fake_http_server());
        assert!(active_registry_is(&first));
        let mut issued_request = request("thread-active", "codex");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = first.issue(&issued_request);
        let token = token_of(&issued.config);
        touch_active_mcp_thread("thread-active");
        assert_eq!(
            first
                .resolve(&token)
                .and_then(|scope| scope.thread.map(|thread| thread.thread_id)),
            Some("thread-active".to_owned())
        );

        let (second, second_lease) = make(ENVIRONMENT_ID, fake_http_server());
        assert!(active_registry_is(&second));
        first_lease.release().await;
        assert!(active_registry_is(&second));
        second_lease.release().await;
        assert!(lock(&ACTIVE_MCP_SESSION_REGISTRY).is_none());
        touch_active_mcp_thread("thread-after-release");

        let (layered, layered_lease) = layer(ENVIRONMENT_ID, fake_http_server());
        assert!(active_registry_is(&layered));
        layered_lease.release().await;
        assert!(lock(&ACTIVE_MCP_SESSION_REGISTRY).is_none());
    }

    #[test]
    fn stores_only_a_token_hash_resolves_the_bearer_token_and_revokes_by_thread() {
        let (timestamp, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let thread_id = "thread-1";
        let mut issued_request = request(thread_id, "codex");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = registry.issue(&issued_request);
        assert_eq!(issued.config.endpoint, "http://127.0.0.1:43123/mcp");
        let token = token_of(&issued.config);
        assert!(token.len() > 20);

        let resolved = registry.resolve(&token).expect("resolved");
        assert_eq!(
            resolved
                .thread
                .as_ref()
                .map(|thread| thread.thread_id.as_str()),
            Some(thread_id)
        );
        assert_eq!(
            resolved.capabilities,
            HashSet::from([
                McpCapability::Preview,
                McpCapability::Orchestration,
                McpCapability::Worktree,
                McpCapability::PullRequests,
                McpCapability::Issues,
            ])
        );

        registry.revoke_thread(thread_id);
        assert!(registry.resolve(&token).is_none());

        *timestamp.lock().unwrap() += 2_000.0;
    }

    #[test]
    fn always_grants_pull_requests_and_gates_browser_and_device_access_independently() {
        let (_, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let issue_with = |thread_id: &str, capabilities: HashSet<McpCapability>| {
            let mut issued_request = request(thread_id, "codex");
            issued_request.capabilities = Some(capabilities);
            registry.issue(&issued_request)
        };
        let with_preview = issue_with("thread-preview", HashSet::from([McpCapability::Preview]));
        let without_preview = issue_with("thread-no-preview", HashSet::new());
        let with_device = issue_with("thread-device", HashSet::from([McpCapability::Device]));
        let capabilities_of = |issued: &McpIssuedCredential| {
            let token = token_of(&issued.config);
            let scope = registry.resolve(&token).expect("resolved");
            let mut capabilities: Vec<&'static str> = scope
                .capabilities
                .iter()
                .map(|capability| capability.as_str())
                .collect();
            capabilities.sort_unstable();
            capabilities
        };

        assert_eq!(
            capabilities_of(&with_preview),
            [
                "issues",
                "orchestration",
                "preview",
                "pull-requests",
                "worktree"
            ]
        );
        assert_eq!(
            capabilities_of(&without_preview),
            ["issues", "orchestration", "pull-requests", "worktree"]
        );
        assert_eq!(
            capabilities_of(&with_device),
            [
                "device",
                "issues",
                "orchestration",
                "pull-requests",
                "worktree"
            ]
        );
    }

    #[test]
    fn builds_mcp_endpoints_from_the_bound_server_host() {
        for (hostname, expected_endpoint) in [
            ("100.64.0.40", "http://100.64.0.40:43123/mcp"),
            ("0.0.0.0", "http://127.0.0.1:43123/mcp"),
            ("::", "http://127.0.0.1:43123/mcp"),
            ("::1", "http://[::1]:43123/mcp"),
            ("127.0.0.1", "http://127.0.0.1:43123/mcp"),
        ] {
            let (_, now) = fixed_clock(1_000.0);
            let registry = make_registry(Some(now), make_fake_http_server(hostname), 100.0);
            let mut issued_request = request(&format!("thread-{hostname}"), "codex");
            issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
            let issued = registry.issue(&issued_request);
            assert_eq!(issued.config.endpoint, expected_endpoint);
        }
    }

    #[test]
    fn expires_credentials_once_their_session_stops_showing_signs_of_life() {
        let (timestamp, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let mut issued_request = request("thread-2", "claude");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = registry.issue(&issued_request);
        let token = token_of(&issued.config);
        *timestamp.lock().unwrap() += 101.0;
        assert!(registry.resolve(&token).is_none());
        *timestamp.lock().unwrap() = 1_000.0;
        assert!(registry.resolve(&token).is_none());
        registry.touch("thread-2");
        assert_eq!(
            registry
                .resolve(&token)
                .and_then(|scope| scope.thread.map(|thread| thread.thread_id)),
            Some("thread-2".to_owned())
        );
    }

    #[test]
    fn a_backward_wall_clock_step_neither_extends_nor_revives_credentials() {
        let clock = Arc::new(Mutex::new(TestClockState {
            wall_ms: 0.0,
            monotonic_ms: 0.0,
        }));
        let registry = make_clock_registry(Arc::clone(&clock), 100.0);
        let issue_token = |thread_id: &str| {
            let mut issued_request = request(thread_id, "codex");
            issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
            token_of(&registry.issue(&issued_request).config)
        };

        set_time(&clock, 10_000.0);
        let extended = issue_token("thread-extended");
        set_time(&clock, 1_000.0);
        adjust(&clock, 101.0);
        assert!(registry.resolve(&extended).is_none());

        let revived = issue_token("thread-revived");
        adjust(&clock, 101.0);
        assert!(registry.resolve(&revived).is_none());
        let active = issue_token("thread-active");
        set_time(&clock, 0.0);
        assert!(registry.resolve(&revived).is_none());
        assert_eq!(
            registry
                .resolve(&active)
                .and_then(|scope| scope.thread.map(|thread| thread.thread_id)),
            Some("thread-active".to_owned())
        );
    }

    #[test]
    fn does_not_keep_credentials_of_other_threads_alive() {
        let (timestamp, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let mut issued_request = request("thread-4", "codex");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = registry.issue(&issued_request);
        let token = token_of(&issued.config);

        *timestamp.lock().unwrap() += 99.0;
        registry.touch("thread-unrelated");
        *timestamp.lock().unwrap() += 2.0;

        assert!(registry.resolve(&token).is_none());
    }

    #[test]
    fn only_a_trusted_touch_restores_an_expired_token_with_its_original_scope() {
        let (timestamp, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let thread_id = "thread-idle";
        let mut issued_request = request(thread_id, "claude");
        issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
        let issued = registry.issue(&issued_request);
        let token = token_of(&issued.config);
        let scope = registry.resolve(&token);
        assert!(scope.is_some());

        *timestamp.lock().unwrap() += 101.0;
        assert!(registry.resolve(&token).is_none());
        let other_thread_id = "thread-active";
        let mut other_request = request(other_thread_id, "codex");
        other_request.capabilities = Some(HashSet::from([McpCapability::Device]));
        let other = registry.issue(&other_request);
        registry.touch(other_thread_id);
        assert_eq!(
            registry
                .resolve(&token_of(&other.config))
                .and_then(|scope| scope.thread.map(|thread| thread.thread_id)),
            Some(other_thread_id.to_owned())
        );
        assert!(registry.resolve("unknown-token").is_none());
        assert!(registry.resolve(&token).is_none());

        registry.touch(thread_id);
        assert_eq!(registry.resolve(&token), scope);
        *timestamp.lock().unwrap() += 101.0;
        assert!(registry.resolve(&token).is_none());
    }

    #[test]
    fn never_restores_an_expired_token_after_provider_session_thread_or_all_revocation() {
        for revocation in ["provider-session", "thread", "all"] {
            let (timestamp, now) = fixed_clock(1_000.0);
            let registry = make_registry(Some(now), fake_http_server(), 100.0);
            let thread_id = "thread-revoked";
            let mut issued_request = request(thread_id, "codex");
            issued_request.capabilities = Some(HashSet::from([McpCapability::Preview]));
            let issued = registry.issue(&issued_request);
            let token = token_of(&issued.config);

            *timestamp.lock().unwrap() += 101.0;
            if revocation == "provider-session" {
                registry.revoke_provider_session(&issued.config.provider_session_id);
            } else if revocation == "thread" {
                registry.revoke_thread(thread_id);
            } else {
                registry.revoke_all();
            }
            registry.touch(thread_id);
            assert!(registry.resolve(&token).is_none(), "{revocation}");
        }
    }

    #[test]
    fn keeps_inference_credentials_apart_from_mcp_and_revokes_them_with_the_session() {
        let (_, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let thread_id = "thread-local";
        let server_id = "rtx";
        let pinned = pinned();
        let mut issued_request = request(thread_id, "pi");
        issued_request.capabilities = Some(HashSet::new());
        issued_request.inference_server = Some(PinnedInferenceServer {
            id: server_id.to_owned(),
            config: pinned.clone(),
        });
        let issued = registry.issue(&issued_request);
        let gateway = issued.config.inference_gateway.as_ref().expect("gateway");
        assert_eq!(gateway.base_url, "http://127.0.0.1:43123/inference/rtx/v1");
        let mcp_token = token_of(&issued.config);
        let inference_token = gateway.token.clone();
        assert_ne!(inference_token, mcp_token);

        assert!(registry.resolve(&inference_token).is_none());
        assert!(registry.resolve_inference(&mcp_token).is_none());
        assert_eq!(
            registry.resolve_inference(&inference_token),
            Some(InferenceCaller {
                server_id: server_id.to_owned(),
                pinned: pinned.clone(),
                thread_id: Some(thread_id.to_owned()),
                provider_session_id: Some(issued.config.provider_session_id.clone()),
                provider_instance_id: Some("pi".to_owned()),
            })
        );

        registry.revoke_provider_session(&issued.config.provider_session_id);
        assert!(registry.resolve_inference(&inference_token).is_none());

        let mut reissued_request = request(thread_id, "pi");
        reissued_request.inference_server = Some(PinnedInferenceServer {
            id: server_id.to_owned(),
            config: pinned.clone(),
        });
        let reissued = registry.issue(&reissued_request);
        registry.revoke_thread(thread_id);
        assert!(
            registry
                .resolve_inference(
                    &reissued
                        .config
                        .inference_gateway
                        .as_ref()
                        .expect("gateway")
                        .token
                )
                .is_none()
        );

        let unlinked = registry.issue(&request(thread_id, "pi"));
        assert!(unlinked.config.inference_gateway.is_none());
    }

    #[tokio::test]
    async fn background_inference_credentials_have_no_thread_expire_unless_an_instance_holds_them_and_end_with_their_scope()
     {
        let (timestamp, now) = fixed_clock(1_000.0);
        let registry = make_registry(
            Some(now),
            fake_http_server(),
            2.0 * BACKGROUND_INFERENCE_TTL_MS,
        );
        let server_id = "rtx";
        let pinned = pinned();
        let server = PinnedInferenceServer {
            id: server_id.to_owned(),
            config: pinned.clone(),
        };
        let (background, background_lease) = registry.issue_background_inference(&server, None);
        assert_eq!(
            background.base_url,
            "http://127.0.0.1:43123/inference/rtx/v1"
        );
        assert!(registry.resolve(&background.token).is_none());
        assert_eq!(
            registry.resolve_inference(&background.token),
            Some(InferenceCaller {
                server_id: server_id.to_owned(),
                pinned: pinned.clone(),
                thread_id: None,
                provider_session_id: None,
                provider_instance_id: None,
            })
        );
        background_lease.release().await;
        assert!(registry.resolve_inference(&background.token).is_none());

        let (lingering, lingering_lease) = registry.issue_background_inference(&server, None);
        let instance_id = "opencode";
        let (instance, instance_lease) =
            registry.issue_background_inference(&server, Some(instance_id));
        *timestamp.lock().unwrap() += BACKGROUND_INFERENCE_TTL_MS + 1.0;
        assert!(registry.resolve_inference(&lingering.token).is_none());
        assert_eq!(
            registry.resolve_inference(&instance.token),
            Some(InferenceCaller {
                server_id: server_id.to_owned(),
                pinned: pinned.clone(),
                thread_id: None,
                provider_session_id: None,
                provider_instance_id: Some(instance_id.to_owned()),
            })
        );
        instance_lease.release().await;
        assert!(registry.resolve_inference(&instance.token).is_none());
        drop(lingering_lease);
    }

    #[tokio::test]
    async fn a_dropped_lease_revokes_at_once() {
        let (_, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let server = PinnedInferenceServer {
            id: "rtx".to_owned(),
            config: pinned(),
        };
        let (credential, lease) = registry.issue_background_inference(&server, None);
        assert!(registry.resolve_inference(&credential.token).is_some());
        drop(lease);
        assert!(registry.resolve_inference(&credential.token).is_none());
    }

    #[test]
    fn debug_output_leaves_out_the_inference_servers_key() {
        let config = json!({ "baseUrl": "http://127.0.0.1:1", "apiKey": "sk-secret" });
        let request = McpCredentialRequest {
            inference_server: Some(PinnedInferenceServer {
                id: "rtx".to_owned(),
                config: config.clone(),
            }),
            ..McpCredentialRequest::default()
        };
        let caller = InferenceCaller {
            server_id: "rtx".to_owned(),
            pinned: config,
            thread_id: None,
            provider_session_id: None,
            provider_instance_id: None,
        };
        let shown = format!("{request:?} {caller:?}");
        assert!(shown.contains("rtx"), "{shown}");
        assert!(!shown.contains("sk-secret"), "{shown}");
    }

    #[tokio::test]
    async fn names_a_harness_session_s_thread_only_within_its_instance_until_released() {
        let (_, now) = fixed_clock(1_000.0);
        let registry = make_registry(Some(now), fake_http_server(), 100.0);
        let opencode = "opencode";
        let other = "opencode_work";
        let thread = "thread-1";
        let attribute: ThreadOf = Arc::new(move |session_id: &str| {
            if session_id == "ses_a" {
                Some(thread.to_owned())
            } else {
                None
            }
        });
        let lease = registry.attribute_harness_sessions(opencode, attribute);
        assert_eq!(
            registry.harness_session_thread(opencode, "ses_a"),
            Some(thread.to_owned())
        );
        assert_eq!(registry.harness_session_thread(opencode, "ses_b"), None);
        assert_eq!(registry.harness_session_thread(other, "ses_a"), None);
        lease.release().await;
        assert_eq!(registry.harness_session_thread(opencode, "ses_a"), None);
    }
}

//! The credentials of the agents this server runs, for `/mcp` and the inference gateway:
//! `OrtresdThreadCredentials.ts` and `OrtresdMcpCallers.ts` over the registry here.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::anyhow;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_provider::provider_core::server_inference_gateway::{
    CredentialLease, InferenceApiProtocol, ManagedServerCredential,
};
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use serde::Deserialize;
use serde_json::{Value, json};

use super::turn_answers::resolve_managed_server;
use crate::auth::environment_auth::bootstrap_exchange_result::parse_bearer_token;
use crate::environment::server_environment::make_identity;
use crate::git_without_node::ReadSettings;
use crate::inference::inference_gateway::routing::Snapshots;
use crate::inference::inference_server_registry::routes_alike;
use crate::mcp::caller::CALLER;
use crate::mcp::mcp_invocation_context::{ALL_MCP_CAPABILITIES, McpCapability, McpInvocationScope};
use crate::mcp::mcp_session_registry::{
    McpCredentialRequest, McpSessionRegistry, McpSessionRegistryOptions, McpSessionRegistryShape,
    PinnedInferenceServer, make_with_options,
};
use crate::node_calls::AnswerHere;
use crate::orchestrator_runtime::harness_sessions::HARNESS_SESSIONS;
use crate::orchestrator_runtime::node_credentials::CREDENTIALS;
use crate::orchestrator_runtime::run::made_services;
use crate::owned_tables::{OwnedTables, now_millis};
use crate::provider::codex_adapter_v2::node_host::{ORCHESTRATION_CODEX, managed_credential};
use crate::pull_request::pull_request_service::effect_cache::Cache;
use crate::request_url::request_url;

/// `forgeOfThread` of McpHttpServer.ts.
const FORGES_KEPT: usize = 1_000;
const FORGE_KEPT_MS: i64 = 60_000;

type Answer = Result<Value, Vec<CauseReason>>;
/// Whether the project of a thread is on a forge that is read here. `None` when nobody can say.
pub type ServesThread = Arc<dyn Fn(String) -> BoxFuture<'static, Option<bool>> + Send + Sync>;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Request {
    Issue {
        thread_id: String,
        provider_instance_id: String,
        browser_tools_available: bool,
        capabilities: HashSet<McpCapability>,
        subagent: bool,
        inference_server_id: Option<String>,
    },
    Resolve {
        token: String,
    },
    ResolveInference {
        token: String,
    },
    Touch {
        thread_id: String,
    },
    RevokeThread {
        thread_id: String,
    },
    RevokeProviderSession {
        provider_session_id: String,
    },
}

/// What a harness process that serves many threads asks for itself.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum GatewayRequest {
    GatewayCredential {
        lease_id: String,
        provider_instance_id: String,
        protocol: String,
    },
    GatewayRelease {
        lease_id: String,
    },
}

/// The credential of a harness process, and the naming of the threads behind its sessions.
type GatewayLease = [CredentialLease; 2];

fn is_gateway_lease(payload: &Value) -> bool {
    matches!(
        payload["op"].as_str(),
        Some("gatewayCredential" | "gatewayRelease")
    )
}

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

fn names(is_granted: impl Fn(McpCapability) -> bool) -> Vec<&'static str> {
    let granted = ALL_MCP_CAPABILITIES.into_iter();
    granted
        .filter(|capability| is_granted(*capability))
        .map(McpCapability::as_str)
        .collect()
}

/// `servesProject` of the project that a stored thread belongs to.
pub fn serves_thread(tables: Arc<OwnedTables>) -> ServesThread {
    Arc::new(move |thread_id| {
        let tables = Arc::clone(&tables);
        async move {
            let pull_requests = made_services()?.pull_requests;
            let sql = tables.reader().await?;
            let shell = sql.read(|connection| get_thread_shell_by_value(connection, &thread_id));
            let shell = shell.await.flatten()?;
            let project = shell["projectId"].as_str()?;
            Some(pull_requests.serves_project(project).await)
        }
        .boxed()
    })
}

pub struct ThreadCredentials {
    /// Empty until the address that agents reach this server at is known.
    registry: OnceLock<McpSessionRegistry>,
    pub(super) settings: ReadSettings,
    serves_thread: ServesThread,
    forges: Arc<Cache<Option<bool>>>,
    /// The inference servers as they are now.
    snapshots: Snapshots,
    gateway_leases: Mutex<HashMap<String, GatewayLease>>,
}

impl ThreadCredentials {
    pub fn new(
        settings: ReadSettings,
        serves_thread: ServesThread,
        snapshots: Snapshots,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry: OnceLock::new(),
            settings,
            serves_thread,
            forges: Cache::new(FORGES_KEPT, Arc::new(now_millis)),
            snapshots,
            gateway_leases: Mutex::default(),
        })
    }

    /// `address` is that of the public listener.
    pub fn open(&self, state_dir: &Path, address: SocketAddr) -> anyhow::Result<()> {
        let identity = make_identity(state_dir, &state_dir.join("environment-id"))
            .map_err(|_| anyhow!("the id of this environment cannot be read"))?;
        let options = McpSessionRegistryOptions::default();
        let registry = make_with_options(identity.get_environment_id(), Some(address), &options);
        self.hold(registry)
    }

    fn hold(&self, registry: McpSessionRegistry) -> anyhow::Result<()> {
        let held = self.registry.set(registry);
        held.map_err(|_| anyhow!("the thread credentials are open already"))
    }

    /// For [`crate::node_calls::NodeCalls::answer_here`].
    pub fn answer_here(self: &Arc<Self>) -> AnswerHere {
        let own = Arc::clone(self);
        Box::new(move |tag, payload| {
            type Answering = fn(Arc<ThreadCredentials>, Value) -> BoxFuture<'static, Answer>;
            let answering: Answering = match tag {
                CREDENTIALS => Self::credentials,
                CALLER => Self::caller,
                // The rest of its ops are about Codex itself.
                ORCHESTRATION_CODEX if is_gateway_lease(payload) => Self::gateway_lease,
                _ => return None,
            };
            Some(answering(Arc::clone(&own), payload.clone()))
        })
    }

    fn registry(&self) -> Result<&McpSessionRegistry, Vec<CauseReason>> {
        let registry = self.registry.get();
        registry.ok_or_else(|| defect("The thread credentials are not open yet"))
    }

    /// The credentials for `/mcp` and `/inference`, once they are open.
    pub fn opened(&self) -> Option<McpSessionRegistry> {
        self.registry.get().cloned()
    }

    fn gateway_leases(&self) -> MutexGuard<'_, HashMap<String, GatewayLease>> {
        let leases = self.gateway_leases.lock();
        leases.unwrap_or_else(PoisonError::into_inner)
    }

    /// `credentialFor` of InferenceGatewayAccess.ts: the server that an instance is linked to, with
    /// a credential for it. `None` while the gateway cannot carry the protocol there.
    async fn credential_for(
        &self,
        instance_id: &str,
        protocol: &str,
        holder: Option<&str>,
    ) -> Result<Option<(Value, CredentialLease)>, Vec<CauseReason>> {
        let registry = self.registry()?;
        let Some(settings) = (self.settings)().await else {
            return Ok(None);
        };
        let snapshots = (self.snapshots)();
        let resolution = resolve_managed_server(&settings, &snapshots, instance_id, protocol);
        let Some(mut resolution) = resolution.filter(|resolved| resolved["managed"] == true) else {
            return Ok(None);
        };
        let server = resolution["server"].take();
        let id = server["serverId"].as_str().unwrap_or_default();
        let Some(config) = settings["inferenceServers"].get(id) else {
            return Ok(None);
        };
        let pinned = PinnedInferenceServer {
            id: id.to_owned(),
            config: config.clone(),
        };
        let (credential, lease) = registry.issue_background_inference(&pinned, holder);
        let issued = json!({
            "server": server,
            "credential": {
                "serverId": credential.server_id,
                "baseUrl": credential.base_url,
                "token": credential.token,
            },
        });
        Ok(Some((issued, lease)))
    }

    /// `backgroundCredential`: a short-lived one, revoked with its lease.
    pub async fn background_credential(
        &self,
        instance_id: &str,
        protocol: InferenceApiProtocol,
    ) -> Option<(ManagedServerCredential, CredentialLease)> {
        let issued = self.credential_for(instance_id, protocol.as_str(), None);
        let (issued, lease) = issued.await.ok()??;
        Some((managed_credential(issued)?, lease))
    }

    /// `gatewayCredential` and `gatewayRelease` of OrtresdCodexInstances.ts.
    fn gateway_lease(self: Arc<Self>, payload: Value) -> BoxFuture<'static, Answer> {
        async move {
            let request = serde_json::from_value::<GatewayRequest>(payload);
            let request = request.map_err(|_| defect("Invalid orchestrationCodex payload"))?;
            let (lease_id, instance_id, protocol) = match request {
                GatewayRequest::GatewayCredential {
                    lease_id,
                    provider_instance_id,
                    protocol,
                } => (lease_id, provider_instance_id, protocol),
                GatewayRequest::GatewayRelease { lease_id } => {
                    let held = self.gateway_leases().remove(&lease_id);
                    release(held).await;
                    return Ok(Value::Null);
                }
            };
            let issued = self.credential_for(&instance_id, &protocol, Some(&instance_id));
            let Some((issued, credential)) = issued.await? else {
                return Ok(Value::Null);
            };
            let instance = instance_id.clone();
            let sessions = self.registry()?.attribute_harness_sessions(
                &instance_id,
                Arc::new(move |session_id: &str| HARNESS_SESSIONS.thread_of(&instance, session_id)),
            );
            let lease = [credential, sessions];
            let previous = self.gateway_leases().insert(lease_id, lease);
            release(previous).await;
            Ok(issued)
        }
        .boxed()
    }

    async fn linked_server(&self, id: &str) -> Result<Option<Value>, Vec<CauseReason>> {
        let settings = (self.settings)().await;
        let settings = settings.ok_or_else(|| defect("The settings could not be read"))?;
        let server = settings.get("inferenceServers").and_then(|all| all.get(id));
        Ok(server.cloned())
    }

    fn credentials(self: Arc<Self>, payload: Value) -> BoxFuture<'static, Answer> {
        async move {
            // Without the request: it can hold a token.
            let request = serde_json::from_value(payload);
            let request =
                request.map_err(|_| defect("Invalid orchestrationCredentials payload"))?;
            self.answer(request).await
        }
        .boxed()
    }

    async fn answer(&self, request: Request) -> Answer {
        let registry = self.registry()?;
        match request {
            Request::Issue {
                thread_id,
                provider_instance_id,
                browser_tools_available,
                capabilities,
                subagent,
                inference_server_id,
            } => {
                let inference_server = match inference_server_id {
                    None => None,
                    Some(id) => {
                        let server = self.linked_server(&id).await?;
                        // One that was turned off since then is as if it were not linked.
                        let server = server.filter(|server| server["enabled"] == true);
                        server.map(|config| PinnedInferenceServer { id, config })
                    }
                };
                let issued = registry.issue(&McpCredentialRequest {
                    thread_id,
                    provider_instance_id,
                    browser_tools_available: Some(browser_tools_available),
                    capabilities: Some(capabilities),
                    subagent: Some(subagent),
                    inference_server,
                });
                let config = issued.config;
                let granted = config.capabilities.unwrap_or_default();
                Ok(json!({
                    "environmentId": config.environment_id,
                    "threadId": config.thread_id,
                    "providerSessionId": config.provider_session_id,
                    "providerInstanceId": config.provider_instance_id,
                    "endpoint": config.endpoint,
                    "authorizationHeader": config.authorization_header,
                    "browserToolsAvailable": config.browser_tools_available,
                    "capabilities": names(|capability| granted.contains(capability.as_str())),
                    "inferenceGateway": config.inference_gateway.map(|gateway| json!({
                        "serverId": gateway.server_id,
                        "baseUrl": gateway.base_url,
                        "token": gateway.token,
                    })),
                }))
            }
            Request::Resolve { token } => {
                let scope = registry.resolve(&token);
                let resolved = scope.and_then(|scope| {
                    let thread = scope.thread?;
                    Some(json!({
                        "threadId": thread.thread_id,
                        "providerInstanceId": thread.provider_instance_id,
                        "subagent": thread.subagent,
                        "capabilities": names(|capability| scope.capabilities.contains(&capability)),
                    }))
                });
                Ok(resolved.unwrap_or_default())
            }
            Request::ResolveInference { token } => {
                let Some(caller) = registry.resolve_inference(&token) else {
                    return Ok(Value::Null);
                };
                let server = self.linked_server(&caller.server_id).await?;
                // Compared here, because a changed key does not show in what the threads get.
                let routes = server.is_some_and(|server| routes_alike(&caller.pinned, &server));
                Ok(json!({ "serverId": caller.server_id, "routesToServer": routes }))
            }
            Request::Touch { thread_id } => {
                registry.touch(&thread_id);
                Ok(Value::Null)
            }
            Request::RevokeThread { thread_id } => {
                registry.revoke_thread(&thread_id);
                Ok(Value::Null)
            }
            Request::RevokeProviderSession {
                provider_session_id,
            } => {
                registry.revoke_provider_session(&provider_session_id);
                Ok(Value::Null)
            }
        }
    }

    /// Every request asks, and a remote that is added to a project shows within a minute.
    async fn forge_of(&self, thread_id: &str) -> Option<bool> {
        let (asked, serves_thread) = (thread_id.to_owned(), Arc::clone(&self.serves_thread));
        let look_up = move || async move { Ok(serves_thread(asked).await) };
        let forge = self.forges.get(thread_id, |_| FORGE_KEPT_MS, look_up).await;
        forge.ok().flatten()
    }

    /// The `mcpCaller` handler over `authenticateRequest`. Only an agent's credential is looked for:
    /// `mcp/caller.rs` itself reads those of clients, so the headers that only they send say nothing
    /// here.
    fn caller(self: Arc<Self>, payload: Value) -> BoxFuture<'static, Answer> {
        async move {
            let headers = payload["headers"].as_object();
            let is_read = payload["method"].is_string()
                && headers.is_some_and(|headers| headers.values().all(Value::is_string));
            if !is_read {
                return Err(defect("Invalid mcpCaller payload"));
            }
            let token = parse_bearer_token(&payload).unwrap_or_default();
            let Some(scope) = self.registry()?.resolve(token) else {
                return Ok(Value::Null);
            };
            let settings = (self.settings)().await;
            let is_on = |name: &str| (settings.as_ref()).is_some_and(|all| all[name] == true);
            let forge = match &scope.thread {
                Some(thread) => self.forge_of(&thread.thread_id).await,
                None => None,
            };
            let request = json!({ "url": "/mcp", "headers": payload["headers"] });
            let origin = request_url(&request).map(|url| url.origin().ascii_serialization());
            let mut said = said_of(&scope);
            said["linkedEnvironments"] = json!(is_on("linkedEnvironmentsEnabled"));
            said["workflows"] = json!(is_on("workflowsEnabled"));
            if let Some(origin) = origin {
                said["origin"] = json!(origin);
            }
            if let Some(forge) = forge {
                said["forge"] = json!(forge);
            }
            Ok(said)
        }
        .boxed()
    }
}

async fn release(lease: Option<GatewayLease>) {
    for held in lease.into_iter().flatten() {
        held.release().await;
    }
}

/// The scope as the registry gives it, in the fields of [`McpInvocationScope`].
fn said_of(scope: &McpInvocationScope) -> Value {
    let mut said = json!({
        "environmentId": scope.environment_id,
        "requestNamespace": scope.request_namespace,
        "issuedAt": scope.issued_at as i64,
        "capabilities": names(|capability| scope.capabilities.contains(&capability)),
    });
    if let Some(thread) = &scope.thread {
        said["thread"] = json!({
            "threadId": thread.thread_id,
            "providerSessionId": thread.provider_session_id,
            "providerInstanceId": thread.provider_instance_id,
            "subagent": thread.subagent,
        });
    }
    said
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "thread_credentials_tests.rs"]
mod tests;

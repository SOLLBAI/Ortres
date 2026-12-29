//! The Codex adapter while Node owns the provider instances. Node says how to start a managed
//! Codex, whether a version works and which server the instance is linked to, and takes the usage
//! limits, so ortresd probes nothing and signs in nowhere
//! (`apps/server/src/ortresd/OrtresdCodexInstances.ts`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_core::server_adapter_driver::decode_config;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_inference_gateway::{
    self, InferenceApiProtocol, ManagedInferenceModel, ManagedInferenceServer,
    ManagedServerCredential, ManagedServerResolution,
};
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthScope, ProviderSetupError,
};
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::server_mcp_session::InferenceGatewayCredential;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::create::{CodexAdapterV2DriverEnv, create_codex_adapter_v2};
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::harness_sessions::HARNESS_SESSIONS;
use crate::orchestrator_runtime::node_instances::MakeAdapter;
use crate::provider::codex_gateway::{CredentialLease, InferenceGatewayAccess};
use crate::provider::codex_provider::{CodexSettings, CodexSetupMode};
use crate::provider::drivers::codex_driver::{
    CheckCompatibility, CodexAdapterV2Options, OnUsageLimits, codex_home_config, models_of,
};
use crate::provider::drivers::codex_managed_provider::{
    CodexEffectiveRuntime, ResolveManagedRuntime,
};
use crate::provider::provider_compatibility::CompatibilityAdvisory;

pub const ORCHESTRATION_CODEX: &str = "orchestrationCodex";
/// Past Node's own 30 s wait for a lease.
const RUNTIME_TIMEOUT: Duration = Duration::from_secs(35);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Well inside Node's 20 s `LEASE_TTL`.
const RENEW_EVERY: Duration = Duration::from_secs(5);

/// The `ServerProvider` Node last sent for an instance.
pub type SnapshotOf = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

type Kept = HashMap<String, (ProviderDriverCreateInput<Value>, Arc<dyn ProviderAdapterV2>)>;

/// Keeps each adapter for as long as its input is the same. `env.gateway` is replaced by Node's.
pub fn make_node_codex_adapter(
    node: Arc<NodeCalls>,
    env: CodexAdapterV2DriverEnv,
    snapshot_of: SnapshotOf,
) -> MakeAdapter {
    let env = CodexAdapterV2DriverEnv {
        gateway: Some(Arc::new(NodeGateway(Arc::clone(&node)))),
        ..env
    };
    let kept: Arc<Mutex<Kept>> = Arc::default();
    Arc::new(move |input| {
        let (node, env) = (Arc::clone(&node), env.clone());
        let (snapshot_of, kept) = (Arc::clone(&snapshot_of), Arc::clone(&kept));
        async move {
            let mut kept = kept.lock().await;
            if let Some((made_from, adapter)) = kept.get(&input.instance_id)
                && *made_from == input
            {
                return Ok(Arc::clone(adapter));
            }
            let adapter = make(&node, env, &snapshot_of, input.clone()).await?;
            kept.insert(input.instance_id.clone(), (input, Arc::clone(&adapter)));
            Ok(adapter)
        }
        .boxed()
    })
}

async fn make(
    node: &Arc<NodeCalls>,
    env: CodexAdapterV2DriverEnv,
    snapshot_of: &SnapshotOf,
    input: ProviderDriverCreateInput<Value>,
) -> Result<Arc<dyn ProviderAdapterV2>, String> {
    let config: CodexSettings = decode_config(&input.config)
        .map_err(|_| "The settings of this Codex instance are not valid.".to_owned())?;
    let is_managed = config.setup_mode == Some(CodexSetupMode::Managed);
    let config = if is_managed {
        config
    } else {
        let environment = merge_provider_instance_environment(
            Some(&provider_instance_variables(&input.environment)),
            &env.host_environment,
            &env.codex.home,
            &env.platform,
        );
        codex_home_config(&config, &environment)
    };
    let options = options(node, snapshot_of, &input.instance_id, is_managed);
    let input = ProviderDriverCreateInput {
        instance_id: input.instance_id,
        display_name: input.display_name,
        accent_color: input.accent_color,
        environment: input.environment,
        enabled: input.enabled,
        config,
        inference_server_id: input.inference_server_id,
    };
    // The cause names the home folder, which is a setting.
    create_codex_adapter_v2(env)(input, options)
        .await
        .map_err(|_| "Could not prepare the home folder of this Codex instance.".to_owned())
}

fn options(
    node: &Arc<NodeCalls>,
    snapshot_of: &SnapshotOf,
    instance_id: &str,
    is_managed: bool,
) -> CodexAdapterV2Options {
    let instance_id = instance_id.to_owned();
    let snapshot = {
        let (snapshot_of, instance_id) = (Arc::clone(snapshot_of), instance_id.clone());
        move || snapshot_of(&instance_id)
    };
    CodexAdapterV2Options {
        on_usage_limits: node_usage_limits(Arc::clone(node), instance_id.clone()),
        models: {
            let snapshot = snapshot.clone();
            Arc::new(move || ready(snapshot().map(models_of).unwrap_or_default()).boxed())
        },
        codex_version: Arc::new(move || {
            let version = snapshot().and_then(|snapshot| {
                let version = snapshot["version"].as_str()?;
                Some(version.to_owned())
            });
            ready(version).boxed()
        }),
        resolve_runtime: is_managed.then(|| node_runtime(Arc::clone(node), instance_id.clone())),
        // Node only leases a managed runtime that works.
        compatibility: (!is_managed).then(|| node_compatibility(Arc::clone(node), instance_id)),
    }
}

fn node_usage_limits(node: Arc<NodeCalls>, instance_id: String) -> OnUsageLimits {
    Arc::new(move |report| {
        let node = Arc::clone(&node);
        let payload = json!({
            "op": "usageLimits",
            "providerInstanceId": instance_id,
            "report": usage_report(&report),
        });
        async move {
            let sent = node.call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT).await;
            if sent.is_err() {
                tracing::debug!("Node did not take the usage limits of a Codex session");
            }
        }
        .boxed()
    })
}

pub(crate) fn usage_report(report: &ProviderUsageLimitsReport) -> Value {
    let mut value = json!({ "windows": report.windows, "checkedAt": report.checked_at });
    if let Some(auth_label) = &report.auth_label {
        value["authLabel"] = json!(auth_label);
    }
    if let Some(complete) = report.complete {
        value["complete"] = json!(complete);
    }
    value
}

fn setup_error(instance_id: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: "runtime".to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn node_compatibility(node: Arc<NodeCalls>, instance_id: String) -> CheckCompatibility {
    Arc::new(move |version| {
        let (node, instance_id) = (Arc::clone(&node), instance_id.clone());
        async move {
            let payload = json!({ "op": "compatibility", "version": version });
            let answer = node.call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT).await;
            answer
                .ok()
                .and_then(|answer| {
                    let advisory = answer.get("advisory")?.clone();
                    serde_json::from_value::<Option<CompatibilityAdvisory>>(advisory).ok()
                })
                .ok_or_else(|| {
                    setup_error(
                        &instance_id,
                        "Could not check whether this version of Codex works with Ortres. Try again.",
                    )
                })
        }
        .boxed()
    })
}

#[derive(Deserialize)]
struct Runtime {
    #[serde(flatten)]
    config: CodexSettings,
    environment: HashMap<String, String>,
    revision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum RuntimeAnswer {
    Runtime(Runtime),
    Refused(ProviderSetupError),
}

/// Node keeps the runtime in place until the scope closes.
fn node_runtime(node: Arc<NodeCalls>, instance_id: String) -> ResolveManagedRuntime {
    Arc::new(move |scope| lease_runtime(Arc::clone(&node), instance_id.clone(), scope).boxed())
}

async fn lease_runtime(
    node: Arc<NodeCalls>,
    instance_id: String,
    scope: ProviderAuthScope,
) -> Result<CodexEffectiveRuntime, ProviderSetupError> {
    let unanswered = || {
        setup_error(
            &instance_id,
            "Could not prepare the managed Codex runtime. Try again.",
        )
    };
    let id = uuid::Uuid::new_v4().to_string();
    let mut lease = RuntimeLease {
        node: Arc::clone(&node),
        id: id.clone(),
        renewer: None,
    };
    let payload = json!({ "op": "runtime", "leaseId": id, "providerInstanceId": instance_id });
    let answer = node
        .call(ORCHESTRATION_CODEX, payload, RUNTIME_TIMEOUT)
        .await
        .map_err(|_| unanswered())?;
    // The parse error is dropped: it can quote the environment.
    let runtime = match serde_json::from_value(answer).map_err(|_| unanswered())? {
        RuntimeAnswer::Runtime(runtime) => runtime,
        RuntimeAnswer::Refused(refused) => return Err(refused),
    };
    // The answer may have used up the lease's time, so it counts from a renewal.
    if renew(&node, &id).await != Some(true) {
        return Err(unanswered());
    }
    lease.renewer = Some(tokio::spawn(async move {
        loop {
            tokio::time::sleep(RENEW_EVERY).await;
            if renew(&node, &id).await == Some(false) {
                tracing::warn!("Node gave up the managed Codex runtime of a running session");
                return;
            }
        }
    }));
    scope.add_finalizer(async move { drop(lease) });
    Ok(CodexEffectiveRuntime {
        config: runtime.config,
        environment: runtime.environment,
        revision: runtime.revision,
    })
}

/// Whether Node still has the lease; `None` when it did not say.
async fn renew(node: &NodeCalls, id: &str) -> Option<bool> {
    let payload = json!({ "op": "runtimeRenew", "leaseId": id });
    let answer = node.call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT).await;
    Some(answer.ok()? == Value::Bool(true))
}

struct RuntimeLease {
    node: Arc<NodeCalls>,
    id: String,
    renewer: Option<tokio::task::JoinHandle<()>>,
}

/// Also cancels a lease Node is still waiting on.
impl Drop for RuntimeLease {
    fn drop(&mut self) {
        if let Some(renewer) = self.renewer.take() {
            renewer.abort();
        }
        // Without a runtime the process is ending, and the lease lapses in Node.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let payload = json!({ "op": "runtimeRelease", "leaseId": self.id });
        let node = Arc::clone(&self.node);
        runtime.spawn(async move {
            let released = node.call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT).await;
            if released.is_err() {
                tracing::debug!("Node did not take back a Codex runtime; its lease lapses");
            }
        });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resolution {
    managed: bool,
    server: Option<Server>,
    reason: Option<String>,
    local: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    server_id: String,
    display_name: String,
    models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    id: String,
    context_window: Option<i64>,
    max_output_tokens: Option<i64>,
    reasoning_efforts: Option<Vec<String>>,
    images: Option<bool>,
}

impl From<Server> for ManagedInferenceServer {
    fn from(server: Server) -> Self {
        let models = server
            .models
            .into_iter()
            .map(|model| ManagedInferenceModel {
                id: model.id,
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                reasoning_efforts: model.reasoning_efforts,
                images: model.images,
            });
        Self {
            server_id: server.server_id,
            display_name: server.display_name,
            models: models.collect(),
        }
    }
}

/// The model server Node linked to an instance, for the drivers whose threads take their credential
/// from their MCP session. No other credential comes from Node.
pub fn node_gateway_access(
    node: &Arc<NodeCalls>,
) -> server_inference_gateway::InferenceGatewayAccess {
    let gateway = Arc::new(NodeGateway(Arc::clone(node)));
    let (resolving, managed) = (Arc::clone(&gateway), gateway);
    let credential_node = Arc::clone(node);
    server_inference_gateway::InferenceGatewayAccess {
        resolve: Arc::new(move |instance_id, protocol| {
            let (gateway, instance_id) = (Arc::clone(&resolving), instance_id.to_owned());
            async move { gateway.resolve(&instance_id, protocol).await }.boxed()
        }),
        managed_server: Arc::new(move |instance_id, protocol| {
            let (gateway, instance_id) = (Arc::clone(&managed), instance_id.to_owned());
            async move { gateway.managed_server(&instance_id, protocol).await }.boxed()
        }),
        background_credential: Arc::new(|_, _| ready(None).boxed()),
        instance_credential: Arc::new(move |instance_id, protocol| {
            let node = Arc::clone(&credential_node);
            let instance_id = instance_id.to_owned();
            async move {
                let process = std::process::id();
                let sequence =
                    NEXT_GATEWAY_LEASE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let lease_id = format!("gateway-{process}-{sequence}");
                let payload = json!({
                    "op": "gatewayCredential",
                    "leaseId": lease_id,
                    "providerInstanceId": instance_id,
                    "protocol": protocol.as_str(),
                });
                // Before the call, so that a credential whose answer never arrives is given back.
                let release_node = Arc::clone(&node);
                let lease = server_inference_gateway::CredentialLease::new(move || {
                    let node = Arc::clone(&release_node);
                    let lease_id = lease_id.clone();
                    Box::pin(async move {
                        let release = json!({ "op": "gatewayRelease", "leaseId": lease_id });
                        let _ = node.call(ORCHESTRATION_CODEX, release, CALL_TIMEOUT).await;
                    })
                });
                let answer = node
                    .call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT)
                    .await
                    .ok()?;
                let held: GatewayCredentialAnswer = serde_json::from_value(answer).ok()?;
                Some((
                    ManagedServerCredential {
                        server: held.server.into(),
                        credential: InferenceGatewayCredential {
                            server_id: held.credential.server_id,
                            base_url: held.credential.base_url,
                            token: held.credential.token,
                        },
                    },
                    lease,
                ))
            }
            .boxed()
        }),
        attribute_sessions: Arc::new(|instance_id, thread_of| {
            ready(HARNESS_SESSIONS.attribute(instance_id, thread_of)).boxed()
        }),
    }
}

static NEXT_GATEWAY_LEASE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatewayCredentialAnswer {
    server: Server,
    credential: GatewayCredential,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatewayCredential {
    server_id: String,
    base_url: String,
    token: String,
}

struct NodeGateway(Arc<NodeCalls>);

impl NodeGateway {
    /// `None` when Node did not answer.
    async fn ask(
        &self,
        instance_id: &str,
        protocol: InferenceApiProtocol,
    ) -> Option<Option<ManagedServerResolution>> {
        let payload = json!({
            "op": "gateway",
            "providerInstanceId": instance_id,
            "protocol": protocol.as_str(),
        });
        let answer = self.0.call(ORCHESTRATION_CODEX, payload, CALL_TIMEOUT);
        let resolution = answer.await.ok()?.get("resolution")?.clone();
        let Some(resolution) = serde_json::from_value::<Option<Resolution>>(resolution).ok()?
        else {
            return Some(None);
        };
        Some(Some(if resolution.managed {
            ManagedServerResolution::Managed {
                server: resolution.server?.into(),
            }
        } else {
            ManagedServerResolution::Unmanaged {
                reason: resolution.reason?,
                local: resolution.local,
            }
        }))
    }
}

impl InferenceGatewayAccess for NodeGateway {
    /// Without an answer the instance counts as linked to a local server that is not ready:
    /// anything else would run a linked instance on the cloud login.
    fn resolve<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedServerResolution>> {
        async move {
            self.ask(instance_id, protocol).await.unwrap_or_else(|| {
                Some(ManagedServerResolution::Unmanaged {
                    reason: "Could not check the inference server of this provider. Try again."
                        .to_owned(),
                    local: Some(true),
                })
            })
        }
        .boxed()
    }

    fn managed_server<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedInferenceServer>> {
        async move {
            match self.ask(instance_id, protocol).await? {
                Some(ManagedServerResolution::Managed { server }) => Some(server),
                _ => None,
            }
        }
        .boxed()
    }

    /// Only text generation borrows one, and that stays in Node.
    fn background_credential<'a>(
        &'a self,
        _instance_id: &'a str,
        _protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<(ManagedServerCredential, CredentialLease)>> {
        ready(None).boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_host_tests.rs"]
mod tests;

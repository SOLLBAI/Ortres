//! What the sessions of a turn ask of their provider instance: OrtresdClaudeInstances.ts,
//! OrtresdCodexInstances.ts and the holds of OrtresdInstallation.ts, over the registry here.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::provider_core::server_usage_limits::ServerProviderUsageWindow;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::leases::Leases;
use super::provider_answers::{Providers, Registered, registered};
use super::settings::SettingsService;
use crate::inference::inference_host::INFERENCE;
use crate::node_calls::AnswerHere;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::claude_code_model_routes::ReportedModel;
use crate::provider::codex_adapter_v2::node_host::ORCHESTRATION_CODEX;
use crate::provider::drivers::codex_managed_provider::Scoped;
use crate::provider::model_manifest::{BUNDLED_MODEL_MANIFEST, provider_compatibility};
use crate::provider::runtime_hold::{HOLD, HOLD_RELEASE, HOLD_RENEW};
use crate::provider::session_members::{ClaudeSessions, SessionMembers};
use crate::provider_installation_gate::ExecutionGate as _;

const CLAUDE: &str = "orchestrationClaude";
const CLAUDE_MODELS: &str = "orchestrationClaudeModels";
const EXECUTION: &str = "providerExecutionHold";
const EXECUTION_RENEW: &str = "providerExecutionHoldRenew";
const EXECUTION_RELEASE: &str = "providerExecutionHoldRelease";

const ACQUIRE_WAIT: Duration = Duration::from_secs(30);
/// A session waits this long for a running update.
const EXECUTION_WAIT: Duration = Duration::from_secs(15 * 60);

type Answer = Result<Value, Vec<CauseReason>>;

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

/// Without the payload: it can hold what a user wrote.
fn read<'de, Request: Deserialize<'de>>(payload: &'de Value) -> Result<Request, Vec<CauseReason>> {
    Request::deserialize(payload).map_err(|_| defect("Invalid request about a provider"))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum ClaudeRequest {
    Catalog {
        provider_instance_id: String,
    },
    Worker,
    Started {
        provider_instance_id: String,
        cwd: String,
    },
    UsageLimits {
        provider_instance_id: String,
        report: Report,
    },
    History,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsRequest {
    provider_instance_id: String,
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum CodexRequest {
    Runtime {
        lease_id: String,
        provider_instance_id: String,
    },
    RuntimeRenew {
        lease_id: String,
    },
    RuntimeRelease {
        lease_id: String,
    },
    Compatibility {
        version: String,
    },
    UsageLimits {
        provider_instance_id: String,
        report: Report,
    },
    Gateway {
        provider_instance_id: String,
        protocol: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    windows: Vec<ServerProviderUsageWindow>,
    checked_at: String,
    auth_label: Option<String>,
    complete: Option<bool>,
}

impl From<Report> for ProviderUsageLimitsReport {
    fn from(report: Report) -> Self {
        Self {
            windows: report.windows,
            checked_at: report.checked_at,
            auth_label: report.auth_label,
            complete: report.complete,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LeaseId {
    lease_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionRequest {
    lease_id: String,
    provider_instance_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallRequest {
    lease_id: String,
    driver: Driver,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Driver {
    Codex,
    Antigravity,
}

struct Turns {
    providers: Registered,
    settings: SettingsService,
    runtimes: Arc<Leases>,
    executions: Arc<Leases>,
    installs: Arc<Leases>,
    codex_install: Arc<Mutex<()>>,
    antigravity_install: Arc<Mutex<()>>,
}

/// For [`crate::node_calls::NodeCalls::answer_here`]. The credentials of a linked model server,
/// `gatewayCredential` and `gatewayRelease`, are left to who issues them.
pub fn answer_here(providers: Registered, settings: SettingsService) -> AnswerHere {
    let turns = Arc::new(Turns {
        providers,
        settings,
        runtimes: Arc::default(),
        executions: Arc::default(),
        installs: Arc::default(),
        codex_install: Arc::default(),
        antigravity_install: Arc::default(),
    });
    Box::new(move |tag, payload| {
        type Answering = fn(Arc<Turns>, Value) -> BoxFuture<'static, Answer>;
        let answering: Answering = match tag {
            CLAUDE => |turns, payload| async move { turns.claude(&payload).await }.boxed(),
            CLAUDE_MODELS => {
                |turns, payload| async move { turns.claude_models(&payload).await }.boxed()
            }
            ORCHESTRATION_CODEX => match payload["op"].as_str() {
                Some("gatewayCredential" | "gatewayRelease") => return None,
                _ => |turns, payload| async move { turns.codex(&payload).await }.boxed(),
            },
            HOLD => |turns, payload| async move { turns.hold_install(&payload).await }.boxed(),
            HOLD_RENEW => |turns, payload| async move { renew(&turns.installs, &payload) }.boxed(),
            HOLD_RELEASE => {
                |turns, payload| async move { release(&turns.installs, &payload).await }.boxed()
            }
            EXECUTION => {
                |turns, payload| async move { turns.hold_execution(&payload).await }.boxed()
            }
            EXECUTION_RENEW => {
                |turns, payload| async move { renew(&turns.executions, &payload) }.boxed()
            }
            EXECUTION_RELEASE => {
                |turns, payload| async move { release(&turns.executions, &payload).await }.boxed()
            }
            _ => return None,
        };
        Some(answering(Arc::clone(&turns), payload.clone()))
    })
}

fn renew(leases: &Leases, payload: &Value) -> Answer {
    let LeaseId { lease_id } = read(payload)?;
    Ok(json!(leases.renew(&lease_id)))
}

async fn release(leases: &Leases, payload: &Value) -> Answer {
    let LeaseId { lease_id } = read(payload)?;
    leases.release(&lease_id).await;
    Ok(Value::Null)
}

/// Only what the routes are made from.
fn wire_model(model: ReportedModel) -> Value {
    let mut wire = json!({ "value": model.value });
    if let Some(resolved) = model.resolved_model {
        wire["resolvedModel"] = json!(resolved);
    }
    wire
}

impl Turns {
    async fn providers(&self) -> Result<Arc<Providers>, Vec<CauseReason>> {
        let providers = registered(self.providers.clone()).await;
        providers.ok_or_else(|| defect("The server stops"))
    }

    /// `None` for an instance that is not there any more.
    async fn members(&self, instance_id: &str) -> Result<Option<SessionMembers>, Vec<CauseReason>> {
        let instance = self.providers().await?.instances.get_instance(instance_id);
        Ok(instance.and_then(|instance| {
            let members = instance.driver_members;
            let members = members.downcast_ref::<BuiltInDriverMembers>()?;
            Some(members.sessions.clone())
        }))
    }

    async fn claude_of(
        &self,
        instance_id: &str,
    ) -> Result<(ClaudeSessions, SessionMembers), Vec<CauseReason>> {
        let members = self.members(instance_id).await?;
        let claude = members.and_then(|members| Some((members.claude.clone()?, members)));
        claude.ok_or_else(|| defect("This Claude instance is no longer available"))
    }

    async fn claude(&self, payload: &Value) -> Answer {
        let request: ClaudeRequest = read(payload)?;
        match request {
            ClaudeRequest::Catalog {
                provider_instance_id,
            } => {
                let (claude, _) = self.claude_of(&provider_instance_id).await?;
                let (catalog, overage_included) = (claude.catalog)().await;
                let mut answer = json!({ "models": catalog.models });
                if let Some(name) = overage_included {
                    answer["overageIncluded"] = json!(name);
                }
                Ok(answer)
            }
            ClaudeRequest::Worker => Err(defect("Only Node can run the worker of Claude's SDK")),
            ClaudeRequest::Started {
                provider_instance_id,
                cwd,
            } => {
                let (claude, _) = self.claude_of(&provider_instance_id).await?;
                (claude.started)(cwd);
                Ok(Value::Null)
            }
            ClaudeRequest::UsageLimits {
                provider_instance_id,
                report,
            } => {
                let (_, members) = self.claude_of(&provider_instance_id).await?;
                apply(members, report).await;
                Ok(Value::Null)
            }
            ClaudeRequest::History => Ok(json!({
                "failed": "This server cannot read the settings and sessions of Claude yet.",
            })),
        }
    }

    async fn claude_models(&self, payload: &Value) -> Answer {
        let request: ModelsRequest = read(payload)?;
        let (claude, _) = self.claude_of(&request.provider_instance_id).await?;
        let models = (claude.reported_models)(request.cwd).await;
        let models: Vec<Value> = models.into_iter().map(wire_model).collect();
        Ok(json!({ "models": models }))
    }

    async fn codex(&self, payload: &Value) -> Answer {
        let request: CodexRequest = read(payload)?;
        match request {
            CodexRequest::Runtime {
                lease_id,
                provider_instance_id,
            } => self.codex_runtime(&lease_id, provider_instance_id).await,
            CodexRequest::RuntimeRenew { lease_id } => Ok(json!(self.runtimes.renew(&lease_id))),
            CodexRequest::RuntimeRelease { lease_id } => {
                self.runtimes.release(&lease_id).await;
                Ok(Value::Null)
            }
            CodexRequest::Compatibility { version } => {
                let manifest = BUNDLED_MODEL_MANIFEST.as_ref();
                let manifest = manifest.map_err(|error| defect(error))?;
                let advisory = provider_compatibility(manifest, "codex", Some(&version));
                Ok(json!({ "advisory": advisory }))
            }
            CodexRequest::UsageLimits {
                provider_instance_id,
                report,
            } => {
                if let Some(members) = self.members(&provider_instance_id).await? {
                    apply(members, report).await;
                }
                Ok(Value::Null)
            }
            CodexRequest::Gateway {
                provider_instance_id,
                protocol,
            } => {
                let settings = self.settings.get().await.ok();
                let snapshots = INFERENCE.get().and_then(|host| host.current());
                let snapshots = snapshots.map(|servers| servers.registry.current());
                let resolution = settings.and_then(|settings| {
                    let snapshots = snapshots.unwrap_or_default();
                    resolve_managed_server(&settings, &snapshots, &provider_instance_id, &protocol)
                });
                Ok(json!({ "resolution": resolution }))
            }
        }
    }

    async fn codex_runtime(&self, lease_id: &str, instance_id: String) -> Answer {
        let members = self.members(&instance_id).await?;
        let resolve = members.and_then(|members| members.managed_runtime);
        let take = async move {
            let refused = |error: ProviderSetupError| {
                json!({ "refused": {
                    "instanceId": error.instance_id,
                    "operation": error.operation,
                    "detail": error.detail,
                } })
            };
            let Some(resolve) = resolve else {
                let unmanaged = ProviderSetupError {
                    instance_id,
                    operation: "runtime".to_owned(),
                    detail: "Ortres does not manage the sign-in of this Codex instance.".to_owned(),
                    cause: None,
                };
                return (refused(unmanaged), None);
            };
            let scope = Scoped::make();
            match resolve(scope.0.clone()).await {
                Ok(runtime) => {
                    let answer = json!({ "runtime": {
                        "binaryPath": runtime.config.binary_path,
                        "homePath": runtime.config.home_path,
                        "launchArgs": runtime.config.launch_args,
                        "environment": runtime.environment,
                        "revision": runtime.revision,
                    } });
                    (answer, Some(scope))
                }
                Err(error) => (refused(error), None),
            }
        };
        let held = self.runtimes.acquire(lease_id, ACQUIRE_WAIT, take).await;
        held.map_err(|error| defect(&error))
    }

    async fn hold_execution(&self, payload: &Value) -> Answer {
        let ExecutionRequest {
            lease_id,
            provider_instance_id,
        } = read(payload)?;
        let gate = Arc::clone(&self.providers().await?.upkeep.installation_gate);
        let take = async move {
            let pass = gate.enter(&provider_instance_id).await;
            (pass.is_ok(), pass.ok())
        };
        let held = self
            .executions
            .acquire(&lease_id, EXECUTION_WAIT, take)
            .await;
        match held {
            Ok(true) => Ok(Value::Null),
            Ok(false) => Err(defect("The update gate of a provider is closed")),
            Err(error) => Err(defect(&error)),
        }
    }

    /// Nothing is ever `leased`: the installations of this process know their own leases.
    async fn hold_install(&self, payload: &Value) -> Answer {
        let InstallRequest { lease_id, driver } = read(payload)?;
        // The installs look for programs and tell the providers, so they wait for them.
        self.providers().await?;
        let permit = Arc::clone(match driver {
            Driver::Codex => &self.codex_install,
            Driver::Antigravity => &self.antigravity_install,
        });
        let take = async move { ((), Some(permit.lock_owned().await)) };
        let held = self.installs.acquire(&lease_id, ACQUIRE_WAIT, take).await;
        held.map_err(|error| defect(&error))?;
        Ok(json!({ "leased": [] }))
    }
}

async fn apply(members: SessionMembers, report: Report) {
    if let Some(apply) = members.apply_usage_limits {
        apply(report.into()).await;
    }
}

fn protocol_name(protocol: &str) -> &str {
    match protocol {
        "chat-completions" => "OpenAI Chat Completions",
        "completions" => "OpenAI Completions",
        "responses" => "OpenAI Responses",
        "messages" => "Anthropic Messages",
        other => other,
    }
}

/// [`resolve_server`] for the server that an instance is linked to. `None` when nothing is linked.
pub fn resolve_managed_server(
    settings: &Value,
    snapshots: &[Value],
    instance_id: &str,
    protocol: &str,
) -> Option<Value> {
    let instance = settings["providerInstances"].get(instance_id)?;
    let server_id = instance["inferenceServerId"].as_str()?;
    Some(resolve_server(settings, snapshots, server_id, protocol))
}

/// `resolveManagedServer` of InferenceGatewayAccess.ts.
pub fn resolve_server(
    settings: &Value,
    snapshots: &[Value],
    server_id: &str,
    protocol: &str,
) -> Value {
    let snapshot = snapshots.iter().find(|server| server["id"] == server_id);
    let name = snapshot.and_then(|server| server["displayName"].as_str());
    let name = name.unwrap_or(server_id);
    // Only turning the server off makes the instance cloud again; a removed one still waits.
    let unmanaged = |reason: String| json!({ "managed": false, "reason": reason, "local": true });
    let Some(config) = settings["inferenceServers"].get(server_id) else {
        return unmanaged(format!("Inference server {name} is no longer registered."));
    };
    if config["enabled"] != true {
        let reason = format!("Inference server {name} is disabled.");
        return json!({ "managed": false, "reason": reason });
    }
    let Some(snapshot) = snapshot.filter(|server| server["status"] == "ready") else {
        return unmanaged(format!("Inference server {name} is not ready."));
    };
    let mut protocols = snapshot["apiProtocols"].as_array().into_iter().flatten();
    if !protocols.any(|served| served == protocol) {
        let needed = protocol_name(protocol);
        return unmanaged(format!(
            "Inference server {name} does not serve the {needed} API this provider needs."
        ));
    }
    let models: Vec<Value> = snapshot["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(wire_served_model)
        .collect();
    if models.is_empty() {
        return unmanaged(format!("Inference server {name} lists no models."));
    }
    json!({
        "managed": true,
        "server": { "serverId": server_id, "displayName": name, "models": models },
    })
}

fn wire_served_model(model: &Value) -> Value {
    let mut served = Map::new();
    served.insert("id".to_owned(), model["id"].clone());
    let images = &model["capabilities"]["image"]["supported"];
    let known = [
        ("contextWindow", &model["servedContextWindow"]),
        ("maxOutputTokens", &model["maxOutputTokens"]),
        ("reasoningEfforts", &model["reasoningEfforts"]),
        ("images", images),
    ];
    for (name, value) in known {
        if !value.is_null() {
            served.insert(name.to_owned(), value.clone());
        }
    }
    Value::Object(served)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "turn_answers_tests.rs"]
mod tests;

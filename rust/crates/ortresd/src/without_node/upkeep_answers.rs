//! What Node answers about the upkeep of its providers, from the registry here: the plans and
//! changes of OrtresdInstallation.ts, OrtresdProviderUpdate.ts, OrtresdResetCredits.ts and
//! OrtresdUsagePlan.ts.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::is_local_provider_instance;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use super::provider_answers::{Providers, Registered, registered};
use super::update_commands::UpdateCommands;
use crate::inference::inference_host::INFERENCE;
use crate::node_calls::AnswerHere;
use crate::provider::antigravity_installation::AntigravityInstallationService;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_installation::InstallationChecks;
use crate::provider::provider_instance_registry::Scope;
use crate::provider::provider_maintenance_runner::ok::layer;
use crate::provider::provider_maintenance_runner::{
    ProviderMaintenanceRunner, ProviderMaintenanceRunnerServices, UpdateProviderTarget,
    host_resolve_spawn_command, update_command_spawner,
};
use crate::provider_install;
use crate::provider_installation_gate::{self, ProviderInstallationGate};
use crate::reset_credit_coordinator::ProviderConsumeResetCreditOutcome;

type Answer = Result<Value, Vec<CauseReason>>;

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

/// Without the payload: it can hold what a user wrote.
fn read<'de, Request: Deserialize<'de>>(payload: &'de Value) -> Result<Request, Vec<CauseReason>> {
    Request::deserialize(payload)
        .map_err(|_| defect("Invalid request about the upkeep of a provider"))
}

/// What keeps the programs of the providers up to date.
pub struct Upkeep {
    checks: InstallationChecks,
    /// Sessions pass it, so that no update replaces a program that is about to start.
    pub installation_gate: Arc<ProviderInstallationGate>,
    http_client: Arc<dyn RegistryClient>,
    latest_versions: Arc<ProviderLatestVersions>,
    /// Ends the updates that still run.
    scope: Scope,
    /// Made for the first update: the managed runtimes are taken over after the providers start.
    runner: OnceCell<Arc<ProviderMaintenanceRunner>>,
    /// The leases of the updates that run.
    updating: Mutex<HashSet<String>>,
}

impl Upkeep {
    pub fn new(
        checks: InstallationChecks,
        http_client: Arc<dyn RegistryClient>,
        latest_versions: Arc<ProviderLatestVersions>,
        scope: Scope,
    ) -> Self {
        Self {
            checks,
            installation_gate: Arc::new(provider_installation_gate::layer()),
            http_client,
            latest_versions,
            scope,
            runner: OnceCell::new(),
            updating: Mutex::default(),
        }
    }

    async fn runner(&self) -> Result<Arc<ProviderMaintenanceRunner>, Vec<CauseReason>> {
        let made = self.runner.get_or_try_init(|| async {
            let antigravity = match provider_install::host() {
                Some(installs) => installs.antigravity_runtime().await,
                None => None,
            };
            self.make_runner(antigravity)
        });
        made.await.cloned()
    }

    fn make_runner(
        &self,
        antigravity_installation: Option<Arc<dyn AntigravityInstallationService>>,
    ) -> Result<Arc<ProviderMaintenanceRunner>, Vec<CauseReason>> {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref();
        let manifest = manifest.map_err(|error| defect(error))?;
        Ok(layer(ProviderMaintenanceRunnerServices {
            provider_registry: Arc::clone(&self.checks.providers),
            manifest: Arc::new(manifest.clone()),
            spawner: Arc::new(UpdateCommands(update_command_spawner())),
            resolve_spawn_command: host_resolve_spawn_command(),
            http_client: Arc::clone(&self.http_client),
            latest_versions: Arc::clone(&self.latest_versions),
            installation_gate: Arc::clone(&self.installation_gate),
            antigravity_installation,
            scope: self.scope.clone(),
        }))
    }

    fn updating(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.updating.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanRequest {
    instance_id: String,
    operation: String,
}

#[derive(Deserialize)]
struct ChangedRequest {
    driver: String,
    installed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    lease_id: String,
    input: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    provider: String,
    instance_id: Option<String>,
    target_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreditRequest {
    instance_id: String,
    credit_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfirmRequest {
    instance_id: String,
    outcome: String,
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(providers: Registered) -> AnswerHere {
    Box::new(move |tag, payload| {
        type Answering = fn(Arc<Providers>, Value) -> BoxFuture<'static, Answer>;
        let answering: Answering = match tag {
            "providerInstallPlan" => {
                |providers, payload| async move { install_plan(&providers, &payload).await }.boxed()
            }
            "providerInstallChanged" => |providers, payload| {
                std::future::ready(install_changed(&providers, &payload)).boxed()
            },
            "providerUpdateStart" => {
                |providers, payload| async move { update(&providers, &payload).await }.boxed()
            }
            "providerUpdateRenew" => |providers, payload| {
                let lease_id = payload["leaseId"].as_str().unwrap_or_default();
                let updates = providers.upkeep.updating().contains(lease_id);
                std::future::ready(Ok(json!(updates))).boxed()
            },
            // The program runs inside the update, so whoever still sends this lost the answer.
            "providerUpdateFinish" => {
                |_, _| std::future::ready(Ok(json!({ "stopped": true }))).boxed()
            }
            "providerResetCreditPlan" => {
                |providers, payload| async move { credit_plan(&providers, &payload).await }.boxed()
            }
            "providerResetCreditConfirm" => |providers, payload| {
                async move { credit_confirm(&providers, &payload).await }.boxed()
            },
            "usageSummaryPlan" => |providers, _| {
                async move {
                    let listed = json!(providers.registry.get_providers().await);
                    let servers = INFERENCE.get().and_then(|host| host.current());
                    let servers = servers.map(|servers| servers.registry.current());
                    let models = local_usage_models(&listed, &servers.unwrap_or_default());
                    Ok(json!({ "localModels": models }))
                }
                .boxed()
            },
            _ => return None,
        };
        let (providers, payload) = (providers.clone(), payload.clone());
        // A task of its own, as Node goes on when nobody waits for its answer any more.
        let answered = tokio::spawn(async move {
            let providers = registered(providers).await;
            let providers = providers.ok_or_else(|| defect("The server stops"))?;
            answering(providers, payload).await
        });
        let answered = answered
            .map(|ended| ended.unwrap_or_else(|_| Err(defect("The upkeep of a provider failed"))));
        Some(answered.boxed())
    })
}

async fn install_plan(providers: &Providers, payload: &Value) -> Answer {
    let request: PlanRequest = read(payload)?;
    let checks = &providers.upkeep.checks;
    Ok(
        match checks.plan(&request.instance_id, &request.operation).await {
            Ok(plan) => json!({ "plan": {
                "driver": plan.driver,
                "protectedPaths": plan.protected_paths,
                "updateChecks": plan.update_checks,
            } }),
            Err(error) => json!({ "refused": {
                "_tag": "ProviderSetupError",
                "instanceId": error.instance_id,
                "operation": error.operation,
                "detail": error.detail,
            } }),
        },
    )
}

/// Model checks start agents, which can outlast the time that the installs wait.
fn install_changed(providers: &Arc<Providers>, payload: &Value) -> Answer {
    let ChangedRequest { driver, installed } = read(payload)?;
    let checks = providers.upkeep.checks.clone();
    tokio::spawn(async move {
        if let Err(error) = checks.changed(&driver, installed).await {
            tracing::warn!(detail = %error.detail, "a changed runtime was not taken up");
        }
    });
    Ok(json!({}))
}

/// Runs the whole update, so that it always answers with its end and never with a `run`.
async fn update(providers: &Providers, payload: &Value) -> Answer {
    struct Updating<'a>(&'a Upkeep, String);

    impl Drop for Updating<'_> {
        fn drop(&mut self) {
            self.0.updating().remove(&self.1);
        }
    }

    let StartRequest { lease_id, input } = read(payload)?;
    let named = |input: &UpdateInput| {
        let optional = [&input.instance_id, &input.target_version];
        let mut named = optional.into_iter().flatten().chain([&input.provider]);
        named.all(|text| !js_trim(text).is_empty())
    };
    let input = serde_json::from_value::<UpdateInput>(input).ok();
    let Some(input) = input.filter(named) else {
        return Ok(json!({ "unsupported": true }));
    };
    let upkeep = &providers.upkeep;
    upkeep.updating().insert(lease_id.clone());
    let _updating = Updating(upkeep, lease_id);
    let target = UpdateProviderTarget {
        provider: js_trim(&input.provider).to_owned(),
        instance_id: input.instance_id.map(|id| js_trim(&id).to_owned()),
        target_version: input
            .target_version
            .map(|version| js_trim(&version).to_owned()),
    };
    let updated = upkeep.runner().await?.update_provider(target).await;
    Ok(match updated {
        Ok(updated) => json!({ "providers": updated.providers }),
        Err(error) => json!({ "failed": {
            "provider": error.provider,
            "reason": error.reason,
        } }),
    })
}

fn refused(detail: &str) -> Value {
    json!({ "refused": { "detail": detail } })
}

async fn credit_plan(providers: &Providers, payload: &Value) -> Answer {
    let request: CreditRequest = read(payload)?;
    let Some(instance) = providers.instances.get_instance(&request.instance_id) else {
        return Ok(refused("Provider instance not found."));
    };
    if !instance.enabled {
        return Ok(refused("This provider is disabled."));
    }
    let members = instance.driver_members;
    let members = members.downcast_ref::<BuiltInDriverMembers>();
    let Some(members) = members.filter(|members| members.consume_reset_credit.is_some()) else {
        return Ok(refused("This provider does not bank reset credits."));
    };
    let Some(credit) = &members.sessions.reset_credit else {
        return Ok(json!({}));
    };
    Ok(json!({ "claim": (credit.claim)(request.credit_id).await }))
}

fn outcome(name: &str) -> Option<ProviderConsumeResetCreditOutcome> {
    use ProviderConsumeResetCreditOutcome::{AlreadyRedeemed, NoCredit, NothingToReset, Reset};
    let known = [Reset, NothingToReset, NoCredit, AlreadyRedeemed];
    known.into_iter().find(|outcome| outcome.as_str() == name)
}

async fn credit_confirm(providers: &Providers, payload: &Value) -> Answer {
    let request: ConfirmRequest = read(payload)?;
    let outcome = outcome(&request.outcome);
    let outcome = outcome.ok_or_else(|| defect("Unknown outcome of a reset credit"))?;
    let instance = providers.instances.get_instance(&request.instance_id);
    let credit = instance.and_then(|instance| {
        let members = instance.driver_members;
        let members = members.downcast_ref::<BuiltInDriverMembers>()?;
        members.sessions.reset_credit.clone()
    });
    let Some(credit) = credit else {
        return Ok(json!({}));
    };
    Ok(match (credit.confirm)(outcome).await {
        Ok(()) => json!({}),
        Err(error) => refused(&error.detail),
    })
}

/// `collectLocalUsageModels`, sorted as `Array.sort` does.
fn local_usage_models(providers: &Value, servers: &[Value]) -> Vec<String> {
    let by_id: Map<String, Value> = servers
        .iter()
        .filter_map(|server| Some((server["id"].as_str()?.to_owned(), server.clone())))
        .collect();
    let mut found = BTreeSet::new();
    let mut add = |models: &Value, name: &str| {
        for model in models.as_array().into_iter().flatten() {
            let Some(model) = model[name].as_str() else {
                continue;
            };
            let key = js_trim(model).to_lowercase();
            if let Some((_, last)) = key.rsplit_once('/') {
                found.insert(last.to_owned());
            }
            found.insert(key);
        }
    };
    for server in servers.iter().filter(|server| server["enabled"] == true) {
        add(&server["models"], "id");
    }
    for provider in providers.as_array().into_iter().flatten() {
        if is_local_provider_instance(Some(provider), Some(&by_id)) {
            add(&provider["models"], "slug");
        }
    }
    let mut found: Vec<String> = found.into_iter().collect();
    found.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    found
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "upkeep_answers_tests.rs"]
pub(super) mod tests;

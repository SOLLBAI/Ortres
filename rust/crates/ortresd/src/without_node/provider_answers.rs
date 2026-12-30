//! What Node answers ortresd about the providers it runs (OrtresdServerConfig.ts,
//! OrtresdProviderRefresh.ts, OrtresdProviderList.ts and OrtresdSecrets.ts), from the registry here.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::CauseReason;
use ortres_provider::provider_core::server_snapshot::ServerProvider;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::facts;
use super::feeds::Events;
use super::js_helper::JsHelper;
use super::upkeep_answers::Upkeep;
use crate::node_calls::AnswerHere;
use crate::provider::provider_auth_service::ProviderAuthService;
use crate::provider::provider_instance_registry::ProviderInstanceRegistry;
use crate::provider::provider_registry::{
    InvalidateModelCachesInput, ProviderRegistry, RefreshWorkspaceSnapshotInput,
};
use crate::server_providers::{
    UsageLimits, catalog_digest, catalog_names, with_usage_limits_command,
};
use crate::settings_secret_value::is_secret_reference;

/// The registry and what a refresh and a subscriber need beside it.
pub struct Providers {
    pub registry: Arc<dyn ProviderRegistry>,
    pub instances: Arc<dyn ProviderInstanceRegistry>,
    /// The one of this process, over `instances`. Whatever runs their sessions says so with
    /// [`ProviderAuthService::run_sessions`] before it starts any.
    #[allow(dead_code)]
    pub auth: ProviderAuthService,
    pub upkeep: Upkeep,
    /// Starts the SDKs of Cursor and Muse, and the engine for speech.
    pub js_helper: Arc<JsHelper>,
    /// `invalidateSettingsSecrets`.
    pub forget_secrets: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    pub workspace_scan_directory: Arc<dyn Fn(String) -> BoxFuture<'static, String> + Send + Sync>,
    /// The usage limits now, then each change of them.
    pub usage_limit_sources: Arc<dyn Fn() -> BoxStream<'static, Vec<Value>> + Send + Sync>,
}

/// Empty until the registry is built, which every question waits for.
pub type Registered = watch::Receiver<Option<Arc<Providers>>>;

type Answer = Result<Value, Vec<CauseReason>>;

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

/// The registry once it is built, with its live instances in `instances`. `None` when the server
/// stops before that.
pub async fn registered(mut providers: Registered) -> Option<Arc<Providers>> {
    let found = providers.wait_for(Option::is_some).await.ok()?;
    found.clone()
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(providers: Registered) -> AnswerHere {
    Box::new(move |tag, payload| {
        type Answering = fn(Arc<Providers>, Value) -> BoxFuture<'static, Answer>;
        let answering: Answering = match tag {
            "serverConfigFacts" => |providers, _| {
                async move { Ok(facts_with(json!(providers.registry.get_providers().await)).await) }
                    .boxed()
            },
            "providerRefreshPrepare" => |providers, input| {
                async move {
                    providers.prepare(&input).await;
                    Ok(Value::Null)
                }
                .boxed()
            },
            "providerRefreshRun" => {
                |providers, input| async move { Ok(providers.run_and_list(&input).await) }.boxed()
            }
            "applySecret" => {
                |providers, payload| async move { providers.apply_secret(&payload).await }.boxed()
            }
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
            .map(|ended| ended.unwrap_or_else(|_| Err(defect("The provider registry failed"))));
        Some(answered.boxed())
    })
}

/// What else a client learns with the providers. There is no event loop of Node's to stall.
async fn facts_with(providers: Value) -> Value {
    let interfaces = tokio::task::spawn_blocking(facts::network_interfaces).await;
    let interfaces: Map<String, Value> = interfaces
        .unwrap_or_default()
        .into_iter()
        .map(|(name, entries)| {
            let entries = entries.into_iter().map(|entry| {
                let mut shown = json!({
                    "address": entry.address,
                    "netmask": entry.netmask,
                    "family": entry.family,
                    "mac": entry.mac,
                    "internal": entry.internal,
                    "cidr": entry.cidr,
                });
                if let Some(scope) = entry.scopeid {
                    shown["scopeid"] = json!(scope);
                }
                shown
            });
            (name, entries.collect())
        })
        .collect();
    json!({ "providers": providers, "networkInterfaces": interfaces })
}

fn flag(input: &Value, name: &str) -> bool {
    input[name] == true
}

fn owned(input: &Value, name: &str) -> Option<String> {
    input[name].as_str().map(str::to_owned)
}

impl Providers {
    /// The instances that can scan a folder.
    fn catalogs_per_cwd(&self) -> HashSet<String> {
        let instances = self.instances.list_instances().into_iter();
        instances
            .filter(|instance| instance.snapshot_for_cwd.is_some())
            .map(|instance| instance.instance_id)
            .collect()
    }

    /// `prepareProviderRefresh`.
    async fn prepare(&self, input: &Value) {
        if flag(input, "modelCatalogOnly") {
            return self.registry.refresh_model_catalog().await;
        }
        let instance_id = owned(input, "instanceId");
        let forgets = flag(input, "reloadSecrets") && instance_id.is_none();
        if flag(input, "refreshModels") {
            let input = InvalidateModelCachesInput {
                instance_id,
                cwd: owned(input, "cwd"),
                fresh: input["fresh"].as_bool(),
            };
            self.registry.invalidate_model_caches(input).await;
        }
        if forgets {
            (self.forget_secrets)().await;
        }
    }

    /// `runProviderRefresh`. An error is a `ProviderSetupError`.
    async fn run(&self, input: &Value) -> Result<Vec<ServerProvider>, Value> {
        let instance_id = input["instanceId"].as_str();
        let mut providers = match (instance_id, input["cwd"].as_str()) {
            (Some(instance_id), Some(cwd)) => {
                let scan_cwd = (self.workspace_scan_directory)(cwd.to_owned()).await;
                let input = RefreshWorkspaceSnapshotInput {
                    instance_id: instance_id.to_owned(),
                    cwd: cwd.to_owned(),
                    scan_cwd: Some(scan_cwd),
                    fresh: Some(flag(input, "fresh")),
                };
                self.registry.refresh_workspace_snapshot(input).await
            }
            _ if flag(input, "reloadSecrets") => {
                self.registry.reload_secrets_and_refresh(instance_id).await
            }
            (Some(instance_id), None) => self.registry.refresh_instance(instance_id).await,
            (None, _) => self.registry.refresh(None).await,
        };
        if !flag(input, "refreshModels") {
            return Ok(providers);
        }
        for instance in self.instances.list_instances() {
            let id = instance.instance_id.as_str();
            let Some(refresh_models) = instance.refresh_models.as_ref() else {
                continue;
            };
            let usable = |provider: &ServerProvider| {
                provider.instance_id == id && provider.enabled && provider.installed
            };
            if instance_id.is_some_and(|asked| asked != id) || !providers.iter().any(usable) {
                continue;
            }
            refresh_models().await.map_err(|error| {
                json!({
                    "_tag": "ProviderSetupError",
                    "instanceId": id,
                    "operation": "refresh-models",
                    "detail": error.detail,
                })
            })?;
            providers = self.registry.refresh_instance(id).await;
        }
        Ok(providers)
    }

    /// The `providerRefreshRun` handler, with `OrtresdProviderList`.
    async fn run_and_list(&self, input: &Value) -> Value {
        let providers = match self.run(input).await {
            Ok(providers) => providers,
            Err(failed) => return json!({ "failed": failed }),
        };
        let one_cwd = input["instanceId"].is_string() && input["cwd"].is_string();
        if flag(input, "omitProviders") && !one_cwd {
            return json!({ "providers": [] });
        }
        let mut providers: Vec<Value> = providers.iter().map(|provider| json!(provider)).collect();
        let mut catalogs = Map::new();
        if one_cwd && flag(input, "providerCatalogsOnDemand") {
            let per_cwd = self.catalogs_per_cwd();
            for provider in &providers {
                let id = provider["instanceId"].as_str().unwrap_or_default();
                if per_cwd.contains(id) {
                    let offered = with_usage_limits_command(provider.clone());
                    let digests = json!([catalog_digest(provider), catalog_digest(&offered)]);
                    catalogs.insert(id.to_owned(), digests);
                }
            }
        }
        if flag(input, "workspaceSnapshotsOnDemand") && !one_cwd {
            providers.iter_mut().for_each(drop_workspace_snapshots);
        }
        json!({ "providers": providers, "catalogs": catalogs })
    }

    async fn apply_secret(&self, payload: &Value) -> Answer {
        // Without the payload: it can hold the secret.
        let read = is_secret_reference(&payload["reference"]).zip(payload["value"].as_str());
        let (reference, value) = read.ok_or_else(|| defect("Invalid applySecret payload"))?;
        self.registry
            .apply_secret_and_refresh(&reference, value)
            .await;
        Ok(Value::Null)
    }
}

fn drop_workspace_snapshots(provider: &mut Value) {
    if let Some(provider) = provider.as_object_mut() {
        provider.shift_remove("workspaceSnapshots");
    }
}

/// `withoutWorkspaceSnapshots` for one provider.
fn without_workspace_snapshots(provider: &mut Value, per_cwd: &HashSet<String>, digests: bool) {
    drop_workspace_snapshots(provider);
    if !(provider["instanceId"].as_str()).is_some_and(|id| per_cwd.contains(id)) {
        return;
    }
    let (commands, skills) = if digests {
        provider["catalogDigest"] = json!(catalog_digest(provider));
        (json!([]), json!([]))
    } else {
        catalog_names(provider)
    };
    provider["slashCommands"] = commands;
    provider["skills"] = skills;
}

/// `OrtresdServerConfig.feed`: the facts, then each change of the providers as the options have it.
pub fn feed(providers: Registered, options: Value) -> Events {
    let opened = stream::once(registered(providers)).filter_map(std::future::ready);
    opened
        .flat_map(move |providers| snapshots_for_client(&providers, options.clone()))
        .enumerate()
        .then(|(index, providers)| async move {
            if index == 0 {
                facts_with(providers).await
            } else {
                json!({ "providers": providers })
            }
        })
        .boxed()
}

enum Heard {
    Providers(Vec<Value>),
    Sources(Vec<Value>),
}

/// `providerSnapshotsForClient`.
fn snapshots_for_client(providers: &Arc<Providers>, options: Value) -> Events {
    let commands = flag(&options, "usageLimitsCommand");
    let shown = |providers: Vec<ServerProvider>| {
        let providers = providers.iter().map(|provider| json!(provider));
        Heard::Providers(providers.collect())
    };
    // Subscribed before the first read, so that no change falls between the two.
    let changes = providers.registry.stream_changes();
    let registry = Arc::clone(&providers.registry);
    let now = stream::once(async move { registry.get_providers().await });
    let providers_heard = now.chain(changes).map(shown).boxed();
    let sources_heard = (providers.usage_limit_sources)()
        .map(Heard::Sources)
        .boxed();
    let mut latest: (Option<Vec<Value>>, Option<Vec<Value>>) = (None, None);
    let instances = Arc::clone(providers);
    stream::select(providers_heard, sources_heard)
        .filter_map(move |heard| {
            let changed = match heard {
                Heard::Providers(providers) => {
                    latest.0 = Some(providers);
                    true
                }
                Heard::Sources(sources) => {
                    let differs = latest.1.as_ref().is_none_or(|before| {
                        commands
                            && UsageLimits::of_sources(before) != UsageLimits::of_sources(&sources)
                    });
                    if differs {
                        latest.1 = Some(sources);
                    }
                    differs
                }
            };
            let both = latest.0.as_ref().zip(latest.1.as_ref());
            let composed = both
                .filter(|_| changed)
                .map(|(providers, sources)| composed(&instances, providers, sources, &options));
            std::future::ready(composed)
        })
        .boxed()
}

fn composed(host: &Providers, providers: &[Value], sources: &[Value], options: &Value) -> Value {
    let limits = flag(options, "usageLimitsCommand").then(|| UsageLimits::new(providers, sources));
    let on_demand = flag(options, "workspaceSnapshotsOnDemand");
    let per_cwd = if on_demand && flag(options, "providerCatalogsOnDemand") {
        host.catalogs_per_cwd()
    } else {
        HashSet::new()
    };
    let compose_one = |provider: &Value| {
        let mut composed = provider.clone();
        if limits
            .as_ref()
            .is_some_and(|limits| limits.covers(provider))
        {
            composed = with_usage_limits_command(composed);
        }
        if on_demand {
            let digests = flag(options, "providerCatalogDigests");
            without_workspace_snapshots(&mut composed, &per_cwd, digests);
        }
        composed
    };
    providers.iter().map(compose_one).collect()
}

#[cfg(test)]
#[path = "provider_answers_tests.rs"]
pub(super) mod tests;

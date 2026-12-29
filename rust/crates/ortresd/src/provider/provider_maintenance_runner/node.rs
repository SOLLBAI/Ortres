//! The runner over the provider registry, which Node has
//! (`apps/server/src/ortresd/OrtresdProviderUpdates.ts`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_maintenance::{
    ProviderMaintenanceCapabilities, ProviderMaintenanceCommandAction,
};
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_muse::server_maintenance::compare_muse_versions;
use ortres_types::server::ServerProvider;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::super::codex_installation::ProviderInstallState;
use super::super::provider_compatibility::CompatibilityAdvisory;
use super::super::provider_installation_rpc::ProviderInstallationMethods as _;
use super::super::provider_instance_registry::Scope;
use super::super::provider_registry::SetMaintenanceActionStateInput;
use super::{
    AntigravityUpdates, Asked, ProviderMaintenanceRunner, ProviderMaintenanceRunnerServices,
    RegistryLost, UpdateRegistry, host_resolve_spawn_command, ok, update_command_spawner,
};
use crate::node_calls::NodeCalls;
use crate::provider_install;
use crate::provider_installation_gate::NodeInstallationGate;

const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A probe may first install the agent.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MUSE: &str = "muse";

/// The updates of this process. Closing it stops the installers still running.
pub static UPDATES: LazyLock<Scope> = LazyLock::new(Scope::default);

pub fn runner(node: &Arc<NodeCalls>) -> Arc<ProviderMaintenanceRunner> {
    ok::layer(ProviderMaintenanceRunnerServices {
        provider_registry: Arc::new(NodeRegistry(Arc::clone(node))),
        spawner: Arc::new(update_command_spawner()),
        resolve_spawn_command: host_resolve_spawn_command(),
        http_client: Arc::new(NoRequests),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        installation_gate: Arc::new(NodeInstallationGate(Arc::clone(node))),
        antigravity_installation: Some(Arc::new(ManagedAntigravity)),
        scope: UPDATES.clone(),
    })
}

/// Node looks the latest versions up.
struct NoRequests;

impl RegistryClient for NoRequests {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        std::future::ready(Err("Node looks this up".to_owned())).boxed()
    }
}

struct ManagedAntigravity;

const NO_INSTALLER: &str = "Could not reach the installer. Try again.";

impl AntigravityUpdates for ManagedAntigravity {
    fn start<'a>(
        &'a self,
        instance_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, String>> {
        async move {
            let host = provider_install::host().ok_or(NO_INSTALLER)?;
            let started = host.start(instance_id).await;
            started.map_err(|error| error.detail)
        }
        .boxed()
    }

    fn changes(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, String>> {
        match provider_install::host() {
            Some(host) => host
                .subscribe(instance_id)
                .map(|state| state.map_err(|error| error.detail))
                .boxed(),
            None => futures::stream::once(async { Err(NO_INSTALLER.to_owned()) }).boxed(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAction {
    command: String,
    executable: String,
    args: Vec<String>,
    lock_key: String,
    env: Option<HashMap<String, String>>,
    unset_env: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCapabilities {
    package_name: Option<String>,
    own_comparison: bool,
    update: Option<WireAction>,
}

#[derive(Clone)]
pub struct NodeRegistry(pub Arc<NodeCalls>);

impl NodeRegistry {
    async fn ask<T: DeserializeOwned>(
        &self,
        tag: &'static str,
        payload: Value,
        timeout: Duration,
    ) -> Result<T, RegistryLost> {
        let answer = self.0.call(tag, payload, timeout).await;
        // Not the answer: it can hold the environment of a provider.
        let answer = answer.map_err(|_| {
            tracing::warn!(tag, "Node did not answer a provider update");
            RegistryLost
        })?;
        serde_json::from_value(answer).map_err(|_| {
            tracing::warn!(tag, "Node answered a provider update in an unknown form");
            RegistryLost
        })
    }

    async fn capabilities(
        &self,
        instance_id: &str,
        provider: &str,
        fresh: bool,
    ) -> Result<ProviderMaintenanceCapabilities, RegistryLost> {
        let payload = json!({ "instanceId": instance_id, "provider": provider, "fresh": fresh });
        let found: WireCapabilities = self
            .ask("providerUpdateCapabilities", payload, PROBE_TIMEOUT)
            .await?;
        if found.own_comparison && provider != MUSE {
            return Err(RegistryLost);
        }
        let (registry, instance_id) = (self.clone(), instance_id.to_owned());
        Ok(ProviderMaintenanceCapabilities {
            provider: provider.to_owned(),
            package_name: found.package_name,
            update: found.update.map(|update| ProviderMaintenanceCommandAction {
                command: update.command,
                executable: update.executable,
                args: update.args,
                lock_key: update.lock_key,
                env: update.env,
                unset_env: update.unset_env,
            }),
            // Node's lookup ends with npm itself.
            latest_version: Some(None),
            lookup_latest_version: Some(Arc::new(move || {
                let (registry, instance_id) = (registry.clone(), instance_id.clone());
                Box::pin(async move {
                    let payload = json!({ "instanceId": instance_id });
                    let latest = registry.ask("providerUpdateLatestVersion", payload, READ_TIMEOUT);
                    latest.await.ok().flatten()
                })
            })),
            latest_version_cache_key: None,
            compare_versions: found
                .own_comparison
                .then(|| Box::new(compare_muse_versions) as _),
            install_path: None,
            manual_command: None,
        })
    }
}

impl UpdateRegistry for NodeRegistry {
    fn get_providers(&self) -> Asked<'_, Vec<ServerProvider>> {
        self.ask("providerUpdateProviders", Value::Null, READ_TIMEOUT)
            .boxed()
    }

    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> Asked<'a, Vec<ServerProvider>> {
        let payload = json!({ "instanceId": instance_id });
        self.ask("providerUpdateRefresh", payload, PROBE_TIMEOUT)
            .boxed()
    }

    fn refresh_after_update<'a>(
        &'a self,
        provider: &'a str,
        selected_instance_id: &'a str,
    ) -> Asked<'a, Vec<ServerProvider>> {
        let payload = json!({ "instanceId": selected_instance_id, "provider": provider });
        self.ask("providerUpdateRefreshAfter", payload, PROBE_TIMEOUT)
            .boxed()
    }

    fn maintenance_capabilities<'a>(
        &'a self,
        instance_id: &'a str,
        provider: &'a str,
        fresh: bool,
    ) -> Asked<'a, ProviderMaintenanceCapabilities> {
        self.capabilities(instance_id, provider, fresh).boxed()
    }

    fn invalidate_latest_version<'a>(&'a self, instance_id: &'a str) -> Asked<'a, ()> {
        let payload = json!({ "instanceId": instance_id });
        self.ask("providerUpdateInvalidateLatest", payload, READ_TIMEOUT)
            .boxed()
    }

    fn compatibility<'a>(
        &'a self,
        provider: &'a str,
        version: Option<&'a str>,
    ) -> Asked<'a, Option<CompatibilityAdvisory>> {
        let payload = json!({ "provider": provider, "version": version });
        self.ask("providerUpdateCompatibility", payload, READ_TIMEOUT)
            .boxed()
    }

    fn set_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> Asked<'_, Vec<ServerProvider>> {
        let payload = json!({
            "instanceId": input.instance_id,
            "state": input.state,
            "targetVersion": input.target_version,
        });
        self.ask("providerUpdateState", payload, READ_TIMEOUT)
            .boxed()
    }
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;

#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderInstanceRegistryHydration.ts`: builds the instance
//! registry from the settings, and follows them.
//!
//! With Node its settings service is the one that writes, so [`ServerSettingsService`] is an input.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt as _, join_all};
use futures::stream::{BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_provider_host::ProviderHost;
use ortres_provider::provider_noname::server_status::{
    NoNameProbeServices, no_name_server_answers,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::{
    is_local_provider_instance, resolve_provider_instance_enabled,
};
use ortres_shared::shell::resolve_command_path_on;
use serde_json::{Map, Value, json};

use super::built_in_drivers::{BUILT_IN_DRIVERS, BuiltInDriversEnv, built_in_drivers};
use super::harness_discovery::scan_desktop_apps::{HarnessDiscoveryInput, HarnessDiscoveryService};
use super::provider_host_live::{self, ProviderHostServices};
use super::provider_instance_registry::make_reconcile::{
    ProviderInstanceRegistryInput, ProviderInstanceRegistryServices, SecretReader,
    make_provider_instance_registry,
};
use super::provider_instance_registry::{
    AnyProviderDriver, Scope, provider_instance_config_enabled_flag,
};
use super::provider_instance_registry_mutator::{
    ProviderInstanceConfigMap, ProviderInstanceRegistryMutator,
};
use super::provider_registry::probe::default_instance_id_for_driver;
use crate::list_entries::is_absolute;
use crate::policy::managed_providers::{
    ProviderHostEnvironment, disallowed_driver_reason, provider_host_environment,
};

/// `providerHostLayer`. A call makes a host of its own, so one made earlier without local server
/// discovery is never handed to the drivers.
pub fn provider_host_layer(services: ProviderHostServices) -> ProviderHost {
    provider_host_live::layer(services)
}

/// The `upsert` of `updateProviderInstance`.
#[derive(Clone, PartialEq)]
pub struct ProviderInstanceUpsert {
    pub instance_id: String,
    pub instance: Value,
}

/// The members of `ServerSettingsService` read here. An error is `ServerSettingsError.message`,
/// which names no value.
pub trait ServerSettingsService: Send + Sync {
    /// `getSettings`: the decoded `ServerSettings`.
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, String>>;
    fn update_provider_instance(
        &self,
        update: ProviderInstanceUpsert,
    ) -> BoxFuture<'_, Result<(), String>>;
    /// `subscribeChanges`: every change after this resolves is queued.
    fn subscribe_changes(&self) -> BoxFuture<'_, BoxStream<'static, ()>>;
    fn managed_policy(&self) -> Option<Value>;
}

fn entries<'a>(settings: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    settings
        .get(key)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

fn fields(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// `deriveProviderInstanceConfigMap`.
pub fn derive_provider_instance_config_map(settings: &Value) -> ProviderInstanceConfigMap {
    let mut merged = fields(settings.get("providerInstances"));

    for driver in &BUILT_IN_DRIVERS {
        if driver.has_default_instance == Some(false) {
            continue;
        }
        merged
            .entry(default_instance_id_for_driver(driver.driver_kind))
            .or_insert_with(|| json!({ "driver": driver.driver_kind }));
    }

    // Probe project-enabled instances even if disabled machine-wide; project threads can still
    // route to them.
    for (_, overrides) in entries(settings, "projectSettingsOverrides") {
        for (instance_id, project_override) in entries(overrides, "providerInstances") {
            if project_override.get("enabled") != Some(&Value::Bool(true)) {
                continue;
            }
            let Some(existing) = merged.get_mut(instance_id) else {
                continue;
            };
            if resolve_provider_instance_enabled(existing) {
                continue;
            }
            let disabled =
                provider_instance_config_enabled_flag(existing.get("config")) == Some(false);
            let Some(existing) = existing.as_object_mut() else {
                continue;
            };
            existing.insert("enabled".to_owned(), Value::Bool(true));
            if disabled {
                let mut config = fields(existing.get("config"));
                config.insert("enabled".to_owned(), Value::Bool(true));
                existing.insert("config".to_owned(), Value::Object(config));
            }
        }
    }

    // The registry stamps the envelope's mark, so a link's locality is resolved into it here.
    let inference_servers = settings.get("inferenceServers").and_then(Value::as_object);
    for entry in merged.values_mut() {
        if entry.get("inferenceServerId").is_none() {
            continue;
        }
        let is_local = is_local_provider_instance(Some(entry), inference_servers);
        let marked_local = entry.get("inference").and_then(Value::as_str) == Some("local");
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        if is_local || marked_local {
            entry.shift_remove("inference");
        }
        if is_local {
            entry.insert("inference".to_owned(), json!("local"));
        }
    }

    merged
}

pub const DEV_REPLAY_INSTANCE_ID: &str = "devReplay";

/// What `seedDevReplayInstance` reads from the server's configuration and process.
#[derive(Clone)]
pub struct DevReplayHost {
    /// `ServerConfig.devUrl`.
    pub dev_url: Option<String>,
    /// `apps/server/scripts/dev-replay-agent.ts` of the checkout the server runs from.
    pub agent_path: String,
    /// `HostProcess.ExecutablePath`: the Node that runs the agent.
    pub executable_path: String,
}

/// `seedDevReplayInstance`.
///
/// Dev servers run from source keep a free ACP agent that replays recorded turns, so UI checks
/// need no paid model. Bundled servers, such as desktop dev, have no agent script and skip it.
pub async fn seed_dev_replay_instance(
    host: &DevReplayHost,
    server_settings: &dyn ServerSettingsService,
) -> Result<(), String> {
    if host.dev_url.is_none() {
        return Ok(());
    }
    let has_agent = tokio::fs::try_exists(&host.agent_path).await;
    if !has_agent.map_err(|error| error.to_string())? {
        return Ok(());
    }
    let settings = server_settings.get_settings().await?;
    let existing = settings
        .get("providerInstances")
        .and_then(|instances| instances.get(DEV_REPLAY_INSTANCE_ID));
    let existing_config = existing.and_then(|existing| existing.get("config"));
    // Rewritten only when stale: the node and checkout paths can move.
    if existing_config.is_some_and(|config| {
        config["commandPath"] == host.executable_path && config["commandArgs"][0] == host.agent_path
    }) {
        return Ok(());
    }
    // Keeps user edits, such as turning the provider off.
    let mut instance = fields(Some(&json!({ "displayName": "Replay (dev)" })));
    instance.extend(fields(existing));
    instance.insert("driver".to_owned(), json!(ACP_REGISTRY_DRIVER));
    let mut config = fields(existing_config);
    config.extend([
        ("source".to_owned(), json!("local")),
        ("commandPath".to_owned(), json!(host.executable_path)),
        ("commandArgs".to_owned(), json!([host.agent_path])),
    ]);
    instance.insert("config".to_owned(), Value::Object(config));
    server_settings
        .update_provider_instance(ProviderInstanceUpsert {
            instance_id: DEV_REPLAY_INSTANCE_ID.to_owned(),
            instance: Value::Object(instance),
        })
        .await
}

/// `LocalAgentDetector`.
pub struct LocalAgentDetector {
    pub driver: &'static str,
    pub found: BoxFuture<'static, bool>,
}

/// What the detectors look at.
#[derive(Clone)]
pub struct LocalAgentHost {
    /// `HostProcess.Platform`.
    pub platform: String,
    /// `HostProcess.Environment`.
    pub environment: HashMap<String, String>,
    pub no_name: NoNameProbeServices,
}

fn command_on_path(host: &LocalAgentHost, command: &'static str) -> BoxFuture<'static, bool> {
    let host = host.clone();
    async move {
        let resolving = tokio::task::spawn_blocking(move || {
            resolve_command_path_on(&host.platform, command, &host.environment).is_some()
        });
        resolving.await.unwrap_or(false)
    }
    .boxed()
}

/// `LOCAL_AGENT_DETECTORS`: CLI agents that a configured instance without an on/off choice can use
/// on this machine.
pub fn local_agent_detectors(host: &LocalAgentHost) -> Vec<LocalAgentDetector> {
    let on_path = |driver, command| LocalAgentDetector {
        driver,
        found: command_on_path(host, command),
    };
    let no_name = host.no_name.clone();
    vec![
        on_path("pi", "pi"),
        on_path("omp", "omp"),
        on_path("opencode", "opencode"),
        LocalAgentDetector {
            driver: "noname",
            found: async move { no_name_server_answers(&no_name).await }.boxed(),
        },
        on_path("codex", "codex"),
        on_path("claudeAgent", "claude"),
    ]
}

/// `enableConfiguredLocalAgents`.
///
/// CLI agents start off, even when this machine has the CLI and a login for it: the user connects
/// each one. An instance the user configured before it had an on/off flag is switched on when its
/// CLI is found, so an update does not turn it off.
pub async fn enable_configured_local_agents(
    server_settings: &dyn ServerSettingsService,
    detectors: Vec<LocalAgentDetector>,
) -> Result<(), String> {
    let settings = server_settings.get_settings().await?;
    let policy = server_settings.managed_policy();
    let configured = settings.get("providerInstances");
    let existing_of = |driver: &str| configured?.get(default_instance_id_for_driver(driver));
    let candidates = detectors.into_iter().filter(|detector| {
        disallowed_driver_reason(policy.as_ref(), detector.driver).is_none()
            && existing_of(detector.driver).is_some_and(|existing| {
                existing.get("enabled").is_none()
                    && provider_instance_config_enabled_flag(existing.get("config")).is_none()
            })
    });
    let found = join_all(
        candidates.map(|detector| async move { detector.found.await.then_some(detector.driver) }),
    )
    .await;
    for driver in found.into_iter().flatten() {
        let mut instance = fields(existing_of(driver));
        instance.insert("driver".to_owned(), json!(driver));
        instance.insert("enabled".to_owned(), Value::Bool(true));
        server_settings
            .update_provider_instance(ProviderInstanceUpsert {
                instance_id: default_instance_id_for_driver(driver).to_owned(),
                instance: Value::Object(instance),
            })
            .await?;
    }
    Ok(())
}

const ACP_REGISTRY_DRIVER: &str = "acpRegistry";

/// `refreshMissingLocalAgentPaths`.
///
/// A local agent added from a scan keeps the path the scan found. When that file is gone (an
/// editor updated the extension it came from, or the CLI moved), scan again and save where the
/// same harness is now (SOLLBAI/Ortres#1042). Only instances named after a harness, as a scan
/// names them, change.
pub async fn refresh_missing_local_agent_paths(
    server_settings: &dyn ServerSettingsService,
    discovery: Option<&HarnessDiscoveryService>,
) -> Result<(), String> {
    let Some(discovery) = discovery else {
        return Ok(());
    };
    let settings = server_settings.get_settings().await?;
    let mut missing = Vec::new();
    for (instance_id, instance) in entries(&settings, "providerInstances") {
        let config = instance.get("config");
        let field = |key: &str| config?.get(key)?.as_str();
        if instance["driver"] != ACP_REGISTRY_DRIVER || field("source") != Some("local") {
            continue;
        }
        let command = js_trim(field("commandPath").unwrap_or_default());
        if !is_absolute(command) || tokio::fs::try_exists(command).await.unwrap_or(true) {
            continue;
        }
        missing.push((instance_id, instance));
    }
    if missing.is_empty() {
        return Ok(());
    }
    let scan = discovery.discover(HarnessDiscoveryInput { fresh: true });
    let harnesses = scan.await.harnesses;
    for (instance_id, instance) in missing {
        let harness = harnesses.iter().find(|harness| harness.id == *instance_id);
        let Some(launch) = harness.and_then(|harness| harness.acp.as_ref()) else {
            continue;
        };
        if instance["config"]["commandPath"] == launch.command {
            continue;
        }
        let mut instance = instance.clone();
        instance["config"]["commandPath"] = json!(launch.command);
        server_settings
            .update_provider_instance(ProviderInstanceUpsert {
                instance_id: instance_id.clone(),
                instance,
            })
            .await?;
        tracing::info!(%instance_id, path = %launch.command, "Local agent moved; saved its new path");
    }
    Ok(())
}

/// `vaultConfigs`. A label is display-only, so only kind and config can change what a vault
/// returns.
fn vault_configs(settings: &Value) -> Vec<Value> {
    entries(settings, "secretProviders")
        .map(|(id, provider)| json!([id, provider.get("kind"), provider.get("config")]))
        .collect()
}

/// `layerSettingsWatcher`. `initial_settings` are the ones the registry was built from: a change
/// queued during startup differs from these. The watcher ends with `scope`.
pub async fn layer_settings_watcher(
    mut settings_changes: BoxStream<'static, ()>,
    initial_settings: Option<&Value>,
    mutator: Arc<dyn ProviderInstanceRegistryMutator>,
    server_settings: Arc<dyn ServerSettingsService>,
    scope: &Scope,
) {
    let mut secret_providers = initial_settings.map(vault_configs);
    let watching = tokio::spawn(async move {
        while settings_changes.next().await.is_some() {
            let following = async {
                // The subscription predates the seed read, so a queued change can be older than
                // the seed. A failed current read must leave the registry intact.
                let current = server_settings.get_settings().await?;
                mutator
                    .reconcile(derive_provider_instance_config_map(&current))
                    .await;
                // Reconcile leaves instances parked on an unreadable secret alone, and a corrected
                // secret provider is what can make them readable.
                let next = Some(vault_configs(&current));
                if secret_providers != next {
                    secret_providers = next;
                    mutator.reload_secrets(None).await;
                }
                Ok::<_, String>(())
            };
            // A driver that panics must not end the watch: later settings would do nothing.
            let followed = AssertUnwindSafe(following).catch_unwind().await;
            if let Err(cause) = followed.unwrap_or_else(|_| Err("It panicked.".to_owned())) {
                tracing::error!(%cause, "ProviderInstanceRegistry reconcile failed");
            }
        }
    });
    scope
        .add_finalizer(move || async move {
            watching.abort();
            // Only its end matters here.
            let _ = watching.await;
        })
        .await;
}

/// `ProviderInstanceRegistryHydrationEnv`, without what only the drivers take.
pub struct ProviderInstanceRegistryHydrationEnv {
    pub server_settings: Arc<dyn ServerSettingsService>,
    pub dev_replay: DevReplayHost,
    pub local_agents: LocalAgentHost,
    pub harness_discovery: Option<Arc<HarnessDiscoveryService>>,
    /// `HostProcess.Environment`.
    pub host_environment: Arc<Mutex<HashMap<String, String>>>,
    /// `SecretResolver.layer`.
    pub secrets: Arc<dyn SecretReader>,
}

/// `layer`. `drivers_env` makes the drivers' environments from the one they launch from: it stands
/// for `ProviderOrchestrationAdapterInfrastructure.layer`, `AcpRegistrySupport.layerFromHost` and
/// [`provider_host_layer`]. Closing `scope` closes the watcher, then every instance.
pub async fn layer(
    env: ProviderInstanceRegistryHydrationEnv,
    drivers_env: impl FnOnce(ProviderHostEnvironment) -> BuiltInDriversEnv + Send,
    scope: &Scope,
) -> ProviderInstanceRegistryServices {
    let drivers = |environment| built_in_drivers(&drivers_env(environment));
    layer_with_drivers(env, drivers, scope).await
}

pub(crate) async fn layer_with_drivers(
    env: ProviderInstanceRegistryHydrationEnv,
    drivers: impl FnOnce(ProviderHostEnvironment) -> Vec<Arc<dyn AnyProviderDriver>> + Send,
    scope: &Scope,
) -> ProviderInstanceRegistryServices {
    let server_settings = env.server_settings;
    if let Err(cause) = seed_dev_replay_instance(&env.dev_replay, &*server_settings).await {
        tracing::warn!(%cause, "Dev replay agent unavailable");
    }
    let detectors = local_agent_detectors(&env.local_agents);
    if let Err(cause) = enable_configured_local_agents(&*server_settings, detectors).await {
        tracing::warn!(%cause, "Local agent discovery failed");
    }
    let discovery = env.harness_discovery.as_deref();
    if let Err(cause) = refresh_missing_local_agent_paths(&*server_settings, discovery).await {
        tracing::warn!(%cause, "Local agent path refresh failed");
    }
    // Subscribe before the seed read so saves during registry construction are queued.
    let settings_changes = server_settings.subscribe_changes().await;
    let initial_settings = server_settings.get_settings().await.ok();
    let config_map = initial_settings
        .as_ref()
        .map(derive_provider_instance_config_map)
        .unwrap_or_default();

    let policy = server_settings.managed_policy();
    // Drivers launch from the host environment, minus launch overrides a policy ignores.
    let host_environment = provider_host_environment(policy.as_ref(), &env.host_environment);
    let input = ProviderInstanceRegistryInput {
        drivers: drivers(host_environment),
        config_map,
        // Instances of drivers the policy leaves out stay listed, as unavailable, so their threads
        // explain why instead of losing their provider.
        blocked_reason: Some(Arc::new(move |driver| {
            disallowed_driver_reason(policy.as_ref(), driver)
        })),
    };
    // A scope of its own: in the watcher's, an instance rebuilt later would close before the
    // watcher stops, and a queued change could then create one in a closed scope.
    let services = make_provider_instance_registry(input, env.secrets, scope.fork()).await;
    layer_settings_watcher(
        settings_changes,
        initial_settings.as_ref(),
        Arc::clone(&services.mutator),
        server_settings,
        scope,
    )
    .await;
    services
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_instance_registry_hydration_tests.rs"]
pub(crate) mod tests;

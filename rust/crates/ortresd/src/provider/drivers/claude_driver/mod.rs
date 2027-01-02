#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/Drivers/ClaudeDriver.ts`. Its `usage` reader is
//! `claudeUsage.ts`: the format and the directories are `usage_transcript`'s.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::channel::mpsc;
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt as _, StreamExt as _};
use ortres_paths::expand_home_path;
use ortres_provider::claude_catalog_scope::with_ultracode_toggle;
use ortres_provider::claude_launch::ClaudeLaunch;
use ortres_provider::claude_model_catalog::{
    ClaudeCatalogModel, ClaudeModelCatalog, ClaudeVersionChannel,
    scope_claude_upgrade_message_to_channel,
};
use ortres_provider::claude_session::{ClaudeExitReport, ClaudeTransport, TransportFuture};
use ortres_provider::provider_core::server_driver::{
    ProviderContinuationIdentity, ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata,
    ProviderInstance, default_provider_continuation_identity,
};
use ortres_provider::provider_core::server_driver_snapshot::{
    DriverSnapshot, DriverSnapshotServices, capabilities, normalize_settings_error,
    read_settings_error, snapshot_json,
};
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_instance_identity::{
    WithInstanceIdentityInput, with_instance_identity,
};
use ortres_provider::provider_core::server_maintenance_resolver::claude_maintenance::ClaudeMaintenanceResolution;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::enrich_provider_snapshot_with_version_advisory;
use ortres_provider::provider_core::server_managed_provider::{
    EnrichSnapshotInput, MadeManagedServerProvider, ManagedProviderHost,
    ManagedServerProviderInput, RefreshOnInterval, make_managed_server_provider,
};
use ortres_provider::provider_core::server_model_catalog::{ProviderCatalog, catalog_server_model};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_snapshot::{
    ManagedServerProvider as _, ProviderUsageLimitsReport, ServerProvider,
};
use ortres_provider::provider_core::server_snapshot_settings::{
    ProviderSnapshotSettings, have_provider_snapshot_settings_changed,
    make_provider_snapshot_settings_source,
};
use ortres_provider::provider_options::ModelCapabilities;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::claude_home::{
    ClaudeSettings, HostEnvironment, ProviderInstanceEnvironmentVariable,
    make_claude_continuation_group_key, make_claude_environment, merge_claude_process_environment,
    resolve_claude_home_path,
};
use crate::claude_model_options::bundled_claude_model_catalog;
use crate::provider::claude_adapter_v2::settings::ClaudeSettingsReader;
use crate::provider::claude_code_model_routes::{
    ClaudeCodeModelRoutes, ClaudeModelSettingsReadError, ResolveSettingsOptions, ResolvedSettings,
    make_claude_code_model_routes, resolve_claude_model_settings_key,
};
use crate::provider::claude_provider::ClaudeProbeSpawnVia;
use crate::provider::claude_provider::claude_capabilities_probe_error::{
    ClaudeCapabilitiesProbeError, ClaudeStatusCheck, check_claude_provider_status,
    make_pending_claude_provider, probe_claude_workspace_snapshot,
};
use crate::provider::claude_provider::non_empty_probe_string::{
    ClaudeCapabilitiesProbe, ClaudeProbeHost, ClaudeProviderSettings, connect_claude_probe,
    probe_claude_capabilities,
};
use crate::provider::claude_reset_credits::{
    ClaudeHttpClient, ClaudeResetCreditError, claude_account_config_path,
    consume_claude_reset_credit_with, is_settled_claude_reset_credit_failure,
    read_claude_organization_id, read_claude_reset_credits_with,
};
use crate::provider::claude_usage_limits::{
    ClaudeScopedLimitNames, make_claude_scoped_limit_names,
};
use crate::provider::provider_workspace_id::provider_workspace_id_digest;
use crate::provider::session_members::{ClaudeSessions, ResetCredit};
use crate::reset_credit_coordinator::{
    ProviderConsumeResetCreditOutcome, ResetCreditCoordinator, ServerProviderUsageLimits,
    ServerProviderUsageUnavailable, ServerProviderUsageUnavailableReason, UsageSnapshot,
    refresh_after_redemption,
};
use crate::text_generation::claude_text_generation::{
    ClaudeModelCatalogSource, ClaudeTextGenerationSettings, CliTextGenerationServices,
    RouteClaudeModelCatalog, make_claude_text_generation,
};
use crate::usage_transcript::{CLAUDE_FORMAT, StatelessFormat, claude_usage_directories};

pub const DRIVER_KIND: &str = "claudeAgent";
const CAPABILITIES_PROBE_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// `ClaudeSettings` as the contract decodes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeDriverSettings {
    pub enabled: bool,
    pub binary_path: String,
    pub home_path: String,
    pub custom_models: Value,
    pub launch_args: String,
    pub auto_compact_window: String,
    pub idle_compaction: String,
}

impl Default for ClaudeDriverSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            binary_path: "claude".to_owned(),
            home_path: String::new(),
            custom_models: json!([]),
            launch_args: String::new(),
            auto_compact_window: String::new(),
            idle_compaction: "default".to_owned(),
        }
    }
}

impl ClaudeDriverSettings {
    pub(crate) fn home(&self) -> ClaudeSettings {
        ClaudeSettings {
            binary_path: self.binary_path.clone(),
            home_path: self.home_path.clone(),
        }
    }

    fn provider(&self) -> ClaudeProviderSettings {
        ClaudeProviderSettings {
            enabled: self.enabled,
            custom_models: self.custom_models.clone(),
            launch_args: Some(self.launch_args.clone()),
            home: self.home(),
        }
    }
}

/// The CLI a probe talks to, behind `connect`.
pub struct BoxedClaudeTransport(pub Box<dyn ClaudeTransport>);

impl ClaudeTransport for BoxedClaudeTransport {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        self.0.write_line(line)
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        self.0.next_line()
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        self.0.exit_report()
    }

    fn mark_answered(&mut self) {
        self.0.mark_answered();
    }

    fn work(&mut self) {
        self.0.work();
    }

    fn settle(&mut self) -> TransportFuture<'_, ()> {
        self.0.settle()
    }
}

/// The spawn of a probe's CLI.
pub type ConnectClaudeProbe = Arc<
    dyn Fn(
            ClaudeLaunch,
            Option<ClaudeProbeSpawnVia>,
        ) -> BoxFuture<'static, io::Result<BoxedClaudeTransport>>
        + Send
        + Sync,
>;

pub fn live_connect_claude_probe() -> ConnectClaudeProbe {
    Arc::new(|launch, spawn_via| {
        async move {
            let child = connect_claude_probe(launch, spawn_via).await?;
            Ok(BoxedClaudeTransport(Box::new(child)))
        }
        .boxed()
    })
}

/// The Agent SDK's `resolveSettings`.
pub type ResolveClaudeSettings = Arc<
    dyn Fn(
            ResolveSettingsOptions,
        ) -> BoxFuture<'static, Result<ResolvedSettings, ClaudeModelSettingsReadError>>
        + Send
        + Sync,
>;

/// `makeClaudeMaintenanceResolution` over a binary path and process environment.
pub type MakeClaudeMaintenance =
    Arc<dyn Fn(String, HashMap<String, String>) -> ClaudeMaintenanceResolution + Send + Sync>;

pub type OnClaudeUsageLimits =
    Arc<dyn Fn(ProviderUsageLimitsReport) -> BoxFuture<'static, ()> + Send + Sync>;

/// The options of `createClaudeAdapterV2`.
#[derive(Clone)]
pub struct ClaudeAdapterV2Options {
    /// Shared with the status check, so turn events reuse the scoped-bucket names it saw.
    pub scoped_limit_names: Arc<Mutex<ClaudeScopedLimitNames>>,
    pub on_usage_limits: OnClaudeUsageLimits,
    pub on_session_init: Arc<dyn Fn(String) + Send + Sync>,
    /// An error refuses the session or the turn that needs the catalog; it reaches the user.
    pub model_catalog: ReadClaudeModelCatalog,
    pub route_model_catalog: TryRouteClaudeModelCatalog,
}

pub type ReadClaudeModelCatalog =
    Arc<dyn Fn() -> BoxFuture<'static, Result<ClaudeModelCatalog, String>> + Send + Sync>;

/// [`RouteClaudeModelCatalog`] for a catalog whose routes may be out of reach.
pub type TryRouteClaudeModelCatalog = Arc<
    dyn Fn(
            ClaudeModelCatalog,
            Option<String>,
            Option<Value>,
        ) -> BoxFuture<'static, Result<ClaudeModelCatalog, String>>
        + Send
        + Sync,
>;

pub fn always_routed(route: RouteClaudeModelCatalog) -> TryRouteClaudeModelCatalog {
    Arc::new(move |catalog, cwd, settings| route(catalog, cwd, settings).map(Ok).boxed())
}

/// `createClaudeAdapterV2`; the error text is its cause.
pub type CreateClaudeAdapterV2 = Arc<
    dyn Fn(
            ProviderDriverCreateInput<ClaudeDriverSettings>,
            ClaudeAdapterV2Options,
        ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, String>>
        + Send
        + Sync,
>;

/// `ClaudeDriverEnv`.
#[derive(Clone)]
pub struct ClaudeDriverEnv {
    pub snapshot: DriverSnapshotServices,
    pub probe_host: Arc<ClaudeProbeHost>,
    /// `HostProcess.Environment`; the home is in `probe_host`.
    pub host_environment: HostEnvironment,
    /// `ServerConfig.stateDir`. The server cwd is $HOME in packaged desktop builds, and `claude`
    /// wrappers that scope themselves to their cwd refuse to run there.
    pub state_dir: String,
    /// `modelCatalog.current("claudeAgent")`.
    pub current_model_catalog: Arc<dyn Fn() -> Option<ProviderCatalog> + Send + Sync>,
    pub refresh_model_catalog: Arc<dyn Fn() + Send + Sync>,
    pub resolve_settings: ResolveClaudeSettings,
    pub connect_probe: ConnectClaudeProbe,
    pub maintenance: MakeClaudeMaintenance,
    pub reset_credits: Arc<ResetCreditCoordinator>,
    pub reset_credits_http: Arc<dyn ClaudeHttpClient>,
    pub text_generation: CliTextGenerationServices,
    pub create_claude_adapter_v2: CreateClaudeAdapterV2,
}

fn try_resolve_claude_model_catalog(catalog: &ProviderCatalog) -> Option<ClaudeModelCatalog> {
    let models = catalog
        .models
        .iter()
        .map(|entry| {
            let claude_code = |adapter: &Option<Value>| {
                adapter
                    .as_ref()
                    .and_then(|adapter| adapter.get("claudeCode"))
                    .cloned()
                    .unwrap_or_else(|| json!({}))
            };
            let model = catalog_server_model(catalog, entry);
            let mut entry: ClaudeCatalogModel = serde_json::from_value(json!({
                "model": model,
                "runtime": claude_code(&entry.profile_adapter),
                "compatibility": claude_code(&entry.adapter),
            }))
            .ok()?;
            if let Some(value) = entry.model.capabilities.take() {
                entry.model.capabilities =
                    serde_json::from_value::<ModelCapabilities>(value.clone())
                        .ok()
                        .and_then(|decoded| with_ultracode_toggle(Some(&decoded)))
                        .and_then(|toggled| serde_json::to_value(toggled).ok())
                        .or(Some(value));
            }
            Some(entry)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ClaudeModelCatalog { models })
}

/// `resolveClaudeModelCatalog`.
fn resolve_claude_model_catalog(catalog: Option<&ProviderCatalog>) -> ClaudeModelCatalog {
    catalog
        .and_then(try_resolve_claude_model_catalog)
        .or_else(|| serde_json::from_value(bundled_claude_model_catalog()).ok())
        .unwrap_or_else(|| ClaudeModelCatalog { models: Vec::new() })
}

fn environment_value<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

pub(crate) fn instance_variables(
    environment: &[Value],
) -> Vec<ProviderInstanceEnvironmentVariable> {
    environment
        .iter()
        .filter_map(|variable| {
            Some(ProviderInstanceEnvironmentVariable {
                name: variable.get("name")?.as_str()?.to_owned(),
                value: variable
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                sensitive: variable.get("sensitive") == Some(&Value::Bool(true)),
            })
        })
        .collect()
}

type ProbeResult = Result<ClaudeCapabilitiesProbe, ClaudeCapabilitiesProbeError>;

struct CachedProbe {
    lookup: Shared<BoxFuture<'static, ProbeResult>>,
    /// Set when the lookup ends; only fresh usage earns the TTL.
    expires: Arc<Mutex<Option<Instant>>>,
}

/// `Effect.ensuring(modelRoutes.settle)`: waiting turns are released however the work ends.
struct SettleOnDrop<'a>(&'a ClaudeCodeModelRoutes);

impl Drop for SettleOnDrop<'_> {
    fn drop(&mut self) {
        self.0.settle();
    }
}

/// The one-entry capabilities cache with the last good account behind it.
struct Capabilities {
    host: Arc<ClaudeProbeHost>,
    connect: ConnectClaudeProbe,
    settings: ClaudeProviderSettings,
    environment: HostEnvironment,
    state_dir: String,
    account_config_path: PathBuf,
    routes: Arc<ClaudeCodeModelRoutes>,
    /// A transient miss may reuse the last account once, but its usage windows keep their age.
    last_good: Mutex<Option<ClaudeCapabilitiesProbe>>,
    cached: Mutex<Option<CachedProbe>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Capabilities {
    async fn workspace_id(&self) -> Option<String> {
        let path = self.account_config_path.clone();
        let id = tokio::task::spawn_blocking(move || read_claude_organization_id(&path))
            .await
            .ok()
            .flatten();
        id.map(|id| provider_workspace_id_digest(&id))
    }

    /// The capabilities and whether they are fresh, not the fallback.
    async fn probe(&self) -> Result<(ClaudeCapabilitiesProbe, bool), ClaudeCapabilitiesProbeError> {
        let settle = SettleOnDrop(&self.routes);
        let connect = Arc::clone(&self.connect);
        let probed = probe_claude_capabilities(
            &self.host,
            &self.settings,
            &self.environment,
            Some(&self.state_dir),
            true,
            move |launch, spawn_via| connect(launch, spawn_via),
        )
        .await;
        let probed = match probed {
            Ok(mut capabilities) => {
                if let Some(workspace_id) = self.workspace_id().await {
                    capabilities.workspace_id = Some(workspace_id);
                }
                *lock(&self.last_good) = Some(capabilities.clone());
                self.routes
                    .record(capabilities.models.clone().unwrap_or_default())
                    .await;
                Ok(capabilities)
            }
            Err(error) => Err(error),
        };
        drop(settle);
        match probed {
            Ok(capabilities) => Ok((capabilities, true)),
            Err(error) => {
                let Some(mut capabilities) = lock(&self.last_good).take() else {
                    return Err(error);
                };
                if self.workspace_id().await != capabilities.workspace_id {
                    return Err(error);
                }
                capabilities.usage = None;
                Ok((capabilities, false))
            }
        }
    }

    async fn get(self: &Arc<Self>) -> ProbeResult {
        let lookup = {
            let mut cached = lock(&self.cached);
            let live = cached.as_ref().filter(|cached| {
                cached.lookup.peek().is_none()
                    || lock(&cached.expires).is_some_and(|expires| Instant::now() < expires)
            });
            match live {
                Some(cached) => cached.lookup.clone(),
                None => {
                    let expires = Arc::new(Mutex::new(None));
                    let (this, set_expires) = (Arc::clone(self), Arc::clone(&expires));
                    let lookup = async move {
                        let (capabilities, fresh) = this.probe().await?;
                        if fresh && capabilities.usage.is_some() {
                            *lock(&set_expires) = Some(Instant::now() + CAPABILITIES_PROBE_TTL);
                        }
                        Ok(capabilities)
                    }
                    .boxed()
                    .shared();
                    *cached = Some(CachedProbe {
                        lookup: lookup.clone(),
                        expires,
                    });
                    lookup
                }
            }
        };
        lookup.await
    }

    fn invalidate(&self) {
        *lock(&self.cached) = None;
    }
}

type WeakSnapshot = Weak<MadeManagedServerProvider<ProviderSnapshotSettings<ClaudeDriverSettings>>>;

/// The instance and the managed snapshot behind it.
pub struct ClaudeDriverInstance {
    pub instance: ProviderInstance,
    pub snapshot: DriverSnapshot<ClaudeDriverSettings>,
    pub claude_sessions: ClaudeSessions,
    pub reset_credit: ResetCredit,
}

/// The credit that a request spends, and the version of Claude that asks for it.
fn grant(current: &Value, credit_id: Option<String>) -> Option<(String, String)> {
    let credits = &current["usageLimits"]["resetCredits"];
    let grant_id = match credit_id {
        None => credits["nextCreditId"].as_str()?.to_owned(),
        Some(credit_id) => {
            let mut options = credits["options"].as_array()?.iter();
            options.find(|option| option["creditId"] == credit_id.as_str())?;
            credit_id
        }
    };
    let version = current["version"].as_str()?.to_owned();
    (!grant_id.is_empty() && !version.is_empty()).then_some((grant_id, version))
}

fn usage_snapshot(snapshot: &Value) -> UsageSnapshot {
    let limits = &snapshot["usageLimits"];
    let usage_limits = limits["checkedAt"].as_str().map(|checked_at| {
        let reason = match limits["unavailable"]["reason"].as_str() {
            Some("unsupported") => Some(ServerProviderUsageUnavailableReason::Unsupported),
            Some("probeFailed") => Some(ServerProviderUsageUnavailableReason::ProbeFailed),
            _ => None,
        };
        ServerProviderUsageLimits {
            checked_at: checked_at.to_owned(),
            unavailable: reason.map(|reason| ServerProviderUsageUnavailable {
                reason,
                message: limits["unavailable"]["message"].as_str().map(str::to_owned),
            }),
        }
    });
    UsageSnapshot { usage_limits }
}

/// `scopeClaudeUpgradeMessageToChannel` on a published snapshot.
fn scope_upgrade_message(catalog: &ClaudeModelCatalog, provider: ServerProvider) -> ServerProvider {
    let mut value = json!(provider);
    let channel = value
        .get("versionAdvisory")
        .map(|advisory| ClaudeVersionChannel {
            latest_version: advisory["latestVersion"].as_str().map(str::to_owned),
            update_command: advisory["updateCommand"].as_str().map(str::to_owned),
        });
    let Some(message) = scope_claude_upgrade_message_to_channel(
        catalog,
        value["message"].as_str(),
        value["version"].as_str(),
        channel.as_ref(),
    ) else {
        return provider;
    };
    value["message"] = Value::String(message);
    serde_json::from_value(value).unwrap_or(provider)
}

pub async fn create_claude_provider_instance(
    input: ProviderDriverCreateInput<ClaudeDriverSettings>,
    env: ClaudeDriverEnv,
) -> Result<ClaudeDriverInstance, ProviderDriverError> {
    let failure = {
        let instance_id = input.instance_id.clone();
        move |detail: String, cause: Option<String>| ProviderDriverError {
            driver: DRIVER_KIND.to_owned(),
            instance_id: instance_id.clone(),
            detail,
            cause,
        }
    };
    let home = env.probe_host.home.clone();
    let process_env = merge_claude_process_environment(
        &input.config.home(),
        Some(&instance_variables(&input.environment)),
        &env.host_environment,
    );
    let effective_config = ClaudeDriverSettings {
        enabled: input.enabled,
        binary_path: expand_home_path(&input.config.binary_path, &home),
        ..input.config.clone()
    };
    let settings_reader = Arc::new(ClaudeSettingsReader::from_driver(
        effective_config.clone(),
        make_claude_environment(&effective_config.home(), &process_env),
        &env.host_environment,
        home.clone(),
        Arc::clone(&env.resolve_settings),
    ));
    let environment_map: HashMap<String, String> = process_env.iter().cloned().collect();
    let maintenance = Arc::new((env.maintenance)(
        effective_config.binary_path.clone(),
        environment_map.clone(),
    ));
    let continuation_group_key =
        make_claude_continuation_group_key(&effective_config.home(), Some(&process_env));
    let config_dir = PathBuf::from(resolve_claude_home_path(
        &effective_config.home(),
        Some(&process_env),
    ));
    let custom_config_dir = !js_trim(&effective_config.home_path).is_empty()
        || environment_value(&process_env, "CLAUDE_CONFIG_DIR")
            .is_some_and(|directory| !js_trim(directory).is_empty());
    let account_config_path =
        claude_account_config_path(custom_config_dir.then_some(config_dir.as_path()));
    let stamp = WithInstanceIdentityInput {
        instance_id: input.instance_id.clone(),
        driver_kind: DRIVER_KIND.to_owned(),
        display_name: input.display_name.clone(),
        accent_color: input.accent_color.clone(),
        continuation_group_key: continuation_group_key.clone(),
    };
    let stamp_identity = move |draft: Map<String, Value>| {
        let stamped = with_instance_identity(&stamp, draft.into_iter().collect());
        serde_json::from_value::<ServerProvider>(json!(stamped))
    };
    let stamp_identity = Arc::new(stamp_identity);

    let scoped_limit_names = Arc::new(Mutex::new(make_claude_scoped_limit_names()));
    // The SDK's user source is the host's home, not a custom one; same rule as the adapter.
    let custom_home = !js_trim(&effective_config.home_path).is_empty()
        || environment_value(&process_env, "CLAUDE_CONFIG_DIR")
            != environment_value(&env.host_environment, "CLAUDE_CONFIG_DIR");
    let setting_sources: Vec<String> = if custom_home {
        vec!["project".to_owned(), "local".to_owned()]
    } else {
        vec!["user".to_owned(), "project".to_owned(), "local".to_owned()]
    };
    // Only a successful probe records routes, so a failed one never sends turns back to slugs
    // the backend rejects.
    let routes = Arc::new(make_claude_code_model_routes(
        {
            let resolve_settings = Arc::clone(&env.resolve_settings);
            Arc::new(move |cwd: Option<String>| {
                let resolve_settings = Arc::clone(&resolve_settings);
                let setting_sources = setting_sources.clone();
                async move {
                    resolve_claude_model_settings_key(
                        |options| resolve_settings(options),
                        &setting_sources,
                        cwd.as_deref(),
                    )
                    .await
                }
                .boxed()
            })
        },
        env.state_dir.clone(),
    ));
    let model_catalog: ClaudeModelCatalogSource = {
        let current = Arc::clone(&env.current_model_catalog);
        Arc::new(move || {
            let catalog = resolve_claude_model_catalog(current().as_ref());
            std::future::ready(catalog).boxed()
        })
    };
    let route_model_catalog: RouteClaudeModelCatalog = {
        let routes = Arc::clone(&routes);
        Arc::new(move |catalog, cwd, launch_settings| {
            let routes = Arc::clone(&routes);
            async move {
                let routed = routes
                    .route(Arc::new(catalog), cwd.as_deref(), launch_settings.as_ref())
                    .await;
                Arc::unwrap_or_clone(routed)
            }
            .boxed()
        })
    };
    // Retain reports until the registry subscribes.
    let (rescans, workspace_rescans) = mpsc::unbounded::<String>();

    // The adapter is made before the snapshot it reports usage to.
    let usage_target: Arc<Mutex<Option<WeakSnapshot>>> = Arc::new(Mutex::new(None));
    let on_usage_limits: OnClaudeUsageLimits = {
        let target = Arc::clone(&usage_target);
        Arc::new(move |update| {
            let snapshot: Option<DriverSnapshot<ClaudeDriverSettings>> =
                lock(&target).as_ref().and_then(Weak::upgrade);
            async move {
                if let Some(snapshot) = snapshot {
                    snapshot.apply_usage_limits(update).await;
                }
            }
            .boxed()
        })
    };
    let session_started: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |cwd| {
        // Closed only once the instance is torn down.
        let _ = rescans.unbounded_send(cwd);
    });
    let claude_sessions = ClaudeSessions {
        catalog: {
            let (model_catalog, names) =
                (Arc::clone(&model_catalog), Arc::clone(&scoped_limit_names));
            Arc::new(move || {
                let (catalog, names) = (model_catalog(), Arc::clone(&names));
                async move {
                    let catalog = catalog.await;
                    let overage_included = lock(&names).overage_included.clone();
                    (catalog, overage_included)
                }
                .boxed()
            })
        },
        reported_models: {
            let routes = Arc::clone(&routes);
            Arc::new(move |cwd| {
                let routes = Arc::clone(&routes);
                async move { routes.reported_for(cwd).await }.boxed()
            })
        },
        started: Arc::clone(&session_started),
    };
    let orchestration_adapter = (env.create_claude_adapter_v2)(
        input.clone(),
        ClaudeAdapterV2Options {
            scoped_limit_names: Arc::clone(&scoped_limit_names),
            on_usage_limits,
            on_session_init: session_started,
            model_catalog: {
                let model_catalog = Arc::clone(&model_catalog);
                Arc::new(move || model_catalog().map(Ok).boxed())
            },
            route_model_catalog: always_routed(Arc::clone(&route_model_catalog)),
        },
    )
    .await
    .map_err(|cause| {
        failure(
            "Failed to build Claude orchestration adapter.".to_owned(),
            Some(cause),
        )
    })?;
    let text_generation = make_claude_text_generation(
        ClaudeTextGenerationSettings {
            claude: effective_config.home(),
            launch_args: effective_config.launch_args.clone(),
            custom_models: effective_config.custom_models.clone(),
        },
        Some(process_env.clone()),
        Some(Arc::clone(&model_catalog)),
        Some(route_model_catalog),
        env.text_generation.clone(),
    );

    // Per-instance, so account-specific probes never share auth metadata across instances.
    let capabilities_cache = Arc::new(Capabilities {
        host: Arc::clone(&env.probe_host),
        connect: Arc::clone(&env.connect_probe),
        settings: effective_config.provider(),
        environment: process_env.clone(),
        state_dir: env.state_dir.clone(),
        account_config_path: account_config_path.clone(),
        routes: Arc::clone(&routes),
        last_good: Mutex::new(None),
        cached: Mutex::new(None),
    });

    let check_provider: Arc<dyn Fn() -> BoxFuture<'static, Map<String, Value>> + Send + Sync> = {
        let env = env.clone();
        let settings = effective_config.provider();
        let process_env = process_env.clone();
        let cache = Arc::clone(&capabilities_cache);
        let routes = Arc::clone(&routes);
        let names = Arc::clone(&scoped_limit_names);
        let config_dir = config_dir.clone();
        let settings_reader = Arc::clone(&settings_reader);
        Arc::new(move || {
            let (env, settings) = (env.clone(), settings.clone());
            let (process_env, cache) = (process_env.clone(), Arc::clone(&cache));
            let (routes, names) = (Arc::clone(&routes), Arc::clone(&names));
            let config_dir = config_dir.clone();
            let settings_reader = Arc::clone(&settings_reader);
            async move {
                // Disabled and failed version checks never reach the probe.
                let _settle = SettleOnDrop(&routes);
                (env.refresh_model_catalog)();
                let catalog = resolve_claude_model_catalog((env.current_model_catalog)().as_ref());
                let auto_disabled = settings_reader.auto_disabled(None).await;
                let resolve_capabilities = {
                    let cache = Arc::clone(&cache);
                    async move { cache.get().await.map(Some) }.boxed()
                };
                let (http, platform) = (
                    Arc::clone(&env.reset_credits_http),
                    env.probe_host.platform.clone(),
                );
                let provider = check_claude_provider_status(
                    &env.probe_host,
                    &env.snapshot.commands,
                    ClaudeStatusCheck {
                        settings: &settings,
                        resolve_capabilities: Some(resolve_capabilities),
                        environment: &process_env,
                        cwd: Some(&env.state_dir),
                        model_catalog: &catalog,
                        scoped_limit_names: Some(&names),
                        resolve_reset_credits: Some(Box::new(move |version: String| {
                            async move {
                                read_claude_reset_credits_with(
                                    &config_dir,
                                    &version,
                                    &platform,
                                    http.as_ref(),
                                )
                                .await
                                .map(|credits| json!(credits))
                            }
                            .boxed()
                        })),
                        auto_disabled,
                    },
                )
                .await;
                if provider
                    .get("auth")
                    .is_some_and(|auth| auth["status"] == "unauthenticated")
                {
                    cache.invalidate();
                }
                provider
            }
            .boxed()
        })
    };

    let pending = make_pending_claude_provider(
        &effective_config.provider(),
        &resolve_claude_model_catalog((env.current_model_catalog)().as_ref()),
        &(env.probe_host.now_iso)(),
    );
    let snapshot_failure = {
        let failure = failure.clone();
        move |cause: String| {
            failure(
                format!("Failed to build Claude snapshot: {cause}"),
                Some(cause),
            )
        }
    };
    let initial = stamp_identity(pending).map_err(|error| snapshot_failure(error.to_string()))?;
    let snapshot = make_snapshot(
        SnapshotParts {
            settings: effective_config.clone(),
            initial,
            check_provider,
            stamp_identity,
            maintenance,
            capabilities: Arc::clone(&capabilities_cache),
            model_catalog: Arc::clone(&model_catalog),
        },
        &env.snapshot,
    )
    .await
    .map_err(snapshot_failure)?;
    *lock(&usage_target) = Some(Arc::downgrade(&snapshot));

    // Same rules as Codex: serialised on the config directory that holds the login, one request
    // id kept until Claude answers (a cooldown or rate limit is an answer), then a re-probe.
    let reset_credit = ResetCredit {
        claim: {
            let snapshot = Arc::clone(&snapshot);
            let (config_dir, account_config_path) =
                (config_dir.clone(), account_config_path.clone());
            Arc::new(move |credit_id| {
                let snapshot = Arc::clone(&snapshot);
                let (config_dir, account_config_path) = (
                    config_dir.to_string_lossy().into_owned(),
                    account_config_path.to_string_lossy().into_owned(),
                );
                async move {
                    let granted = grant(&snapshot_json(&snapshot).await, credit_id);
                    granted.map_or(Value::Null, |(grant_id, version)| {
                        json!({
                            "driver": DRIVER_KIND,
                            "accountKey": config_dir,
                            "configDir": config_dir,
                            "accountConfigPath": account_config_path,
                            "version": version,
                            "grantId": grant_id,
                        })
                    })
                }
                .boxed()
            })
        },
        confirm: {
            let (snapshot, cache) = (Arc::clone(&snapshot), Arc::clone(&capabilities_cache));
            let failure = failure.clone();
            Arc::new(move |outcome| {
                let (snapshot, cache) = (Arc::clone(&snapshot), Arc::clone(&cache));
                let failure = failure.clone();
                async move {
                    let before = usage_snapshot(&snapshot_json(&snapshot).await);
                    let confirmed = refresh_after_redemption(outcome, before, || async {
                        cache.invalidate();
                        usage_snapshot(&json!(snapshot.refresh().await))
                    })
                    .await;
                    if confirmed {
                        return Ok(());
                    }
                    let detail = "The reset was applied, but Claude could not confirm the new limits. Refresh to check.";
                    Err(failure(detail.to_owned(), None))
                }
                .boxed()
            })
        },
    };
    let consume_reset_credit = {
        let snapshot = Arc::clone(&snapshot);
        let confirm = Arc::clone(&reset_credit.confirm);
        let coordinator = Arc::clone(&env.reset_credits);
        let http = Arc::clone(&env.reset_credits_http);
        let platform = env.probe_host.platform.clone();
        let failure = failure.clone();
        move |credit_id: Option<String>| {
            let (snapshot, confirm) = (Arc::clone(&snapshot), Arc::clone(&confirm));
            let (coordinator, http) = (Arc::clone(&coordinator), Arc::clone(&http));
            let (platform, failure) = (platform.clone(), failure.clone());
            let (config_dir, account_config_path) =
                (config_dir.clone(), account_config_path.clone());
            async move {
                let current = snapshot_json(&snapshot).await;
                let Some((grant_id, version)) = grant(&current, credit_id) else {
                    return Ok(ProviderConsumeResetCreditOutcome::NoCredit
                        .as_str()
                        .to_owned());
                };
                let outcome = coordinator
                    .redeem(
                        &config_dir.to_string_lossy(),
                        |request_id| {
                            let (config_dir, account_config_path) =
                                (&config_dir, &account_config_path);
                            let (platform, http, grant_id) = (&platform, &http, &grant_id);
                            let version = &version;
                            async move {
                                consume_claude_reset_credit_with(
                                    config_dir,
                                    account_config_path,
                                    version,
                                    grant_id,
                                    &request_id,
                                    platform,
                                    http.as_ref(),
                                )
                                .await
                            }
                        },
                        Some(&is_settled_claude_reset_credit_failure),
                    )
                    .await
                    .map_err(|cause: ClaudeResetCreditError| {
                        failure(cause.message(), cause.cause.clone())
                    })?;
                confirm(outcome).await?;
                Ok(outcome.as_str().to_owned())
            }
            .boxed()
        }
    };

    let snapshot_for_cwd = {
        let snapshot = Arc::clone(&snapshot);
        let env = env.clone();
        let settings = effective_config.provider();
        let process_env = process_env.clone();
        let settings_reader = Arc::clone(&settings_reader);
        move |cwd: &str| {
            let (snapshot, env) = (Arc::clone(&snapshot), env.clone());
            let (settings, process_env) = (settings.clone(), process_env.clone());
            let settings_reader = Arc::clone(&settings_reader);
            let cwd = cwd.to_owned();
            async move {
                let machine = snapshot_json(&snapshot).await;
                let machine = machine.as_object().cloned().unwrap_or_default();
                let auto_disabled = settings_reader.auto_disabled(Some(cwd.as_str())).await;
                let connect = Arc::clone(&env.connect_probe);
                let workspace = probe_claude_workspace_snapshot(
                    &env.probe_host,
                    &settings,
                    &machine,
                    &cwd,
                    &process_env,
                    auto_disabled,
                    move |launch, spawn_via| connect(launch, spawn_via),
                )
                .await;
                Ok(Value::Object(workspace))
            }
            .boxed()
        }
    };

    let invalidate_caches = {
        let cache = Arc::clone(&capabilities_cache);
        Arc::new(move || {
            *lock(&cache.last_good) = None;
            cache.invalidate();
            std::future::ready(()).boxed()
        })
    };

    let continuation_identity = ProviderContinuationIdentity {
        continuation_key: continuation_group_key,
        ..default_provider_continuation_identity(DRIVER_KIND, &input.instance_id)
    };
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(snapshot_for_cwd)),
        workspace_rescans: Some(workspace_rescans.boxed()),
        refresh_models: None,
        invalidate_caches: Some(invalidate_caches),
        after_update: None,
        consume_reset_credit: Some(Box::new(consume_reset_credit)),
        orchestration_adapter,
        text_generation: Arc::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok(ClaudeDriverInstance {
        instance,
        snapshot,
        claude_sessions,
        reset_credit,
    })
}

struct SnapshotParts {
    settings: ClaudeDriverSettings,
    initial: ServerProvider,
    check_provider: Arc<dyn Fn() -> BoxFuture<'static, Map<String, Value>> + Send + Sync>,
    stamp_identity:
        Arc<dyn Fn(Map<String, Value>) -> serde_json::Result<ServerProvider> + Send + Sync>,
    maintenance: Arc<ClaudeMaintenanceResolution>,
    capabilities: Arc<Capabilities>,
    model_catalog: ClaudeModelCatalogSource,
}

/// `makeManagedServerProvider` with the Claude hooks. The error is its text.
async fn make_snapshot(
    parts: SnapshotParts,
    services: &DriverSnapshotServices,
) -> Result<DriverSnapshot<ClaudeDriverSettings>, String> {
    let SnapshotParts {
        settings,
        initial,
        check_provider,
        stamp_identity,
        maintenance,
        capabilities: cache,
        model_catalog,
    } = parts;
    let (_, stream_settings) = make_provider_snapshot_settings_source(
        settings.clone(),
        services.get_settings.as_ref(),
        (services.subscribe_settings)()?,
    );
    let get_settings = Arc::clone(&services.get_settings);
    let resolve = Arc::clone(&maintenance);
    let enrich_services = services.clone();
    let managed = ManagedServerProviderInput {
        resolve_maintenance: Arc::new(move |fresh| {
            let resolve = Arc::clone(&resolve);
            async move { capabilities(&resolve.resolve(fresh).await) }.boxed()
        }),
        get_settings: Arc::new(move || {
            let (current, _) = make_provider_snapshot_settings_source(
                settings.clone(),
                get_settings.as_ref(),
                futures::stream::empty().boxed(),
            );
            std::future::ready(current.map_err(read_settings_error)).boxed()
        }),
        stream_settings,
        have_settings_changed: Arc::new(have_provider_snapshot_settings_changed),
        initial_snapshot: Box::new(move |_| std::future::ready(initial).boxed()),
        check_provider: Arc::new(move |_| {
            let (draft, stamp) = (check_provider(), Arc::clone(&stamp_identity));
            async move {
                stamp(draft.await).map_err(|error| normalize_settings_error(error.to_string()))
            }
            .boxed()
        }),
        check_usage_limits: None,
        invalidate_usage_cache: Some(Arc::new(move || {
            cache.invalidate();
            std::future::ready(()).boxed()
        })),
        enrich_snapshot: Some(Arc::new(
            move |input: EnrichSnapshotInput<ProviderSnapshotSettings<ClaudeDriverSettings>>| {
                let maintenance = Arc::clone(&maintenance);
                let services = enrich_services.clone();
                let model_catalog = Arc::clone(&model_catalog);
                async move {
                    let resolved = maintenance.resolve(false).await;
                    let now_iso = Arc::clone(&services.now_iso);
                    let enriched = enrich_provider_snapshot_with_version_advisory(
                        &services.latest_versions,
                        &services.http_client,
                        move || now_iso(),
                        input.snapshot,
                        Some(&resolved),
                        Some(input.settings.enable_provider_update_checks),
                    )
                    .await;
                    let enriched = scope_upgrade_message(&model_catalog().await, enriched);
                    (input.publish_snapshot)(enriched);
                }
                .boxed()
            },
        )),
        refresh_interval: None,
        refresh_on_interval: RefreshOnInterval::Always,
        check_provider_on_settings_change: None,
    };
    let host = ManagedProviderHost {
        get_settings: Arc::clone(&services.get_settings),
        subscribe_settings: Arc::clone(&services.subscribe_settings),
        should_run_background_work: Arc::clone(&services.should_run_background_work),
        await_server_ready: services.await_server_ready.as_ref().map(|ready| ready()),
        log_error: Arc::clone(&services.log_error),
    };
    make_managed_server_provider(managed, host)
        .await
        .map(Arc::new)
        .map_err(|error| match &error.cause {
            Some(Some(Value::String(cause))) => cause.clone(),
            _ => json!(error).to_string(),
        })
}

/// Takes the instance's `homePath`, `CLAUDE_CONFIG_DIR` and the home directory.
type UsageDirectories = fn(Option<&str>, Option<&str>, &str) -> Option<Vec<String>>;

/// `ProviderUsageReader<ClaudeSettings, Path.Path>`.
pub struct ClaudeUsageReader {
    pub kind: &'static str,
    pub provider: &'static str,
    pub format: &'static StatelessFormat,
    pub directories: UsageDirectories,
}

/// `claudeUsageReader`.
pub const CLAUDE_USAGE_READER: ClaudeUsageReader = ClaudeUsageReader {
    kind: "transcripts",
    provider: "claude",
    format: &CLAUDE_FORMAT,
    directories: claude_usage_directories,
};

/// `ClaudeDriver`.
pub fn claude_driver(env: ClaudeDriverEnv) -> ProviderDriver<ClaudeDriverSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "Claude".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(ClaudeDriverSettings::default()),
        Box::new(ClaudeDriverSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_claude_provider_instance(input, env).await?.instance) }.boxed()
        }),
        Some(Box::new(CLAUDE_USAGE_READER)),
    )
}

#[cfg(test)]
mod tests;

//! Port of `packages/provider-acp-registry/src/server/driver.ts` lines 672–1135: the readiness
//! check and `AcpRegistryDriver.create`.
//!
//! `create` answers [`AcpRegistryProviderInstance`]: `ProviderInstance` cannot hold the live
//! snapshot, the sign-in controller or the session management calls.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::pty_adapter::PtyAdapter;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{
    AcpRegistryAuthController, AcpRegistryEnrichmentCache, AcpRegistryEnrichmentEntry,
    AcpRegistrySessionManagementService, CHECKING_AGENT, CheckProviderStatus, CheckedSnapshot,
    DRIVER_KIND, PROBE_FAILURE_TTL_MS, Provider, ProviderModelDiscovery, SnapshotIdentity,
    SnapshotInspection, acp_registry_probe_expires_at, apply_acp_registry_available_commands,
    apply_acp_registry_live_configuration, apply_acp_registry_url_auth_action,
    build_checked_acp_registry_snapshot, build_initial_acp_registry_snapshot,
    check_acp_registry_provider_status, cline_thinking, inspection_failure,
    is_acp_registry_cache_valid, make_auth_controller, models_of,
    update_acp_registry_enrichment_cache, with_cline_thinking_on_models,
};
use crate::provider_acp::server_adapter::AcpCallback;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use crate::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::{
    AcpRegistryAdapterServices, KiloAcp, create_acp_registry_adapter_v2,
};
use crate::provider_acp_registry::server_auth::{AcpAuthRuntimeFactory, AcpRegistryAuthCatalog};
use crate::provider_acp_registry::server_authentication_state::{
    AcpRegistryAuthenticationState, AcpRegistryAuthenticationStateInput,
    ProviderInstanceEnvironmentEntry, make_acp_registry_authentication_state,
};
use crate::provider_acp_registry::server_kilo_serve::{
    KiloServeEnv, create_kilo_serve_instance, runs_kilo_serve,
};
use crate::provider_acp_registry::server_kilo_usage::KiloUsageReader;
use crate::provider_acp_registry::server_learned_model_options::{
    AcpRegistryLearnedModelOptionsStore, AcpRegistryLearnedModelOptionsStoreInput,
    LearnedOptionSource, acp_registry_current_model_options, acp_registry_models_to_discover,
    make_acp_registry_learned_model_options_store, with_acp_registry_learned_model_options,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpRegistryConfigurationProbe, AcpRegistryConfigurationProbeInput,
    AcpRegistryProbeServices, AcpSessionRuntimeFactory, probe_acp_registry_configuration,
};
use crate::provider_acp_registry::server_probe::{
    AcpRegistryLiveConfiguration, AcpRegistryProbeModel,
};
use crate::provider_acp_registry::server_text_generation::make_acp_registry_text_generation;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput,
    DriverSnapshotServices, EnrichSnapshot, make_driver_snapshot_with, manual_only_maintenance,
    snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_managed_provider::EnrichSnapshotInput;
use crate::provider_core::server_provider_auth_flow::ProviderAuthScope;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_core::server_snapshot::ServerProvider;
use crate::provider_core::server_snapshot_settings::{
    ProviderSnapshotSettings, have_provider_snapshot_settings_changed,
};
use crate::provider_core::server_text_generation_operations::GitBranchNames;
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::settings::{AcpRegistrySettings, is_local_acp_source};

pub async fn check_acp_registry_provider_readiness(
    identity: &SnapshotIdentity,
    settings: &AcpRegistrySettings,
    environment: &HashMap<String, String>,
    checked_at: &str,
    catalog: &dyn AcpRegistryAuthCatalog,
) -> Provider {
    if !settings.enabled {
        return build_initial_acp_registry_snapshot(identity, settings, checked_at);
    }
    let inspected = catalog.inspect(settings, environment).await;
    let ready = matches!(&inspected, Ok(AcpRegistryInspection::Ready { .. }));
    let inspection = match inspected {
        Ok(inspection) => SnapshotInspection::Inspected(inspection),
        Err(failure) => inspection_failure(failure.message()),
    };
    let mut snapshot = build_checked_acp_registry_snapshot(CheckedSnapshot {
        identity,
        settings,
        checked_at,
        inspection: &inspection,
        probe: None,
        probe_error: None,
    });
    if ready {
        snapshot.insert("message".to_owned(), json!(CHECKING_AGENT));
    }
    snapshot
}

/// `AcpRegistryDriverEnv`.
#[derive(Clone)]
pub struct AcpRegistryDriverEnv {
    pub adapter: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
    pub catalog: Arc<dyn AcpRegistryAuthCatalog>,
    pub runtimes: Arc<dyn AcpSessionRuntimeFactory>,
    pub auth_runtimes: Arc<dyn AcpAuthRuntimeFactory>,
    pub pty: Option<Arc<dyn PtyAdapter>>,
    pub runtime_coordinator: Option<AcpRegistryRuntimeCoordinator>,
    pub kilo: KiloAcp,
    pub continuation_requests: AcpCallback<ProviderContinuationRequest>,
    /// What an instance that runs on `kilo serve` needs instead.
    pub kilo_serve: KiloServeEnv,
    /// `ProviderHost.paths.cwd`.
    pub cwd: String,
}

/// The live snapshot behind an instance.
pub enum AcpRegistrySnapshot {
    Registry(DriverSnapshot<AcpRegistrySettings>),
    KiloServe(DriverSnapshot<OpenCodeSettings>),
}

pub struct AcpRegistryProviderInstance {
    pub instance: ProviderInstance,
    pub snapshot: AcpRegistrySnapshot,
    /// Neither is there for an instance that runs on `kilo serve`.
    pub auth: Option<AcpRegistryAuthController>,
    pub session_management: Option<AcpRegistrySessionManagementService>,
    /// Closing it ends a running sign-in and drops what live sessions published.
    pub scope: ProviderAuthScope,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

fn text_of<'a>(provider: &'a Provider, key: &str) -> Option<&'a str> {
    provider.get(key).and_then(Value::as_str)
}

/// The coordinator holds what a live session reports as `AcpRegistryLiveConfiguration`'s JSON.
pub(crate) fn live_configuration_from_value(value: &Value) -> Option<AcpRegistryLiveConfiguration> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let models = value["models"]
        .as_array()?
        .iter()
        .filter_map(|model| {
            Some(AcpRegistryProbeModel {
                id: text(&model["id"])?,
                name: text(&model["name"])?,
                description: text(&model["description"]),
                reasoning_effort: model
                    .get("reasoningEffort")
                    .map(|effort| serde_json::from_value(effort.clone()).ok()),
            })
        })
        .collect();
    Some(AcpRegistryLiveConfiguration {
        models,
        current_model_id: text(&value["currentModelId"]),
        config_options: serde_json::from_value(value["configOptions"].clone()).ok()?,
        model_option_ids: serde_json::from_value(value["modelOptionIds"].clone()).ok(),
        models_from_model_select: value["modelsFromModelSelect"].as_bool(),
    })
}

/// What one instance keeps between its checks.
pub(crate) struct InstanceState {
    pub instance_id: String,
    pub identity: SnapshotIdentity,
    pub settings: AcpRegistrySettings,
    pub environment: HashMap<String, String>,
    pub env: AcpRegistryDriverEnv,
    pub authentication: AcpRegistryAuthenticationState,
    pub learned: AcpRegistryLearnedModelOptionsStore,
    /// A local executable's version comes only from probing it, so readiness checks reuse the
    /// last report.
    reported_local_version: Mutex<Option<String>>,
    pub enrichment: Mutex<AcpRegistryEnrichmentCache>,
    pub live_snapshot: tokio::sync::Mutex<()>,
    /// How many probes run. One that ends has published before.
    pub probes: watch::Sender<usize>,
}

struct Probing(Arc<InstanceState>);

impl Probing {
    fn begin(state: &Arc<InstanceState>) -> Self {
        state.probes.send_modify(|probes| *probes += 1);
        Self(Arc::clone(state))
    }
}

impl Drop for Probing {
    fn drop(&mut self) {
        self.0.probes.send_modify(|probes| *probes -= 1);
    }
}

impl InstanceState {
    fn cline_thinking(&self) -> Option<&str> {
        cline_thinking(&self.settings, self.identity.display_name.as_deref())
    }

    pub fn probe_services(&self) -> AcpRegistryProbeServices {
        AcpRegistryProbeServices {
            catalog: Arc::clone(&self.env.catalog) as Arc<dyn AcpRegistryCatalog>,
            runtimes: Arc::clone(&self.env.runtimes),
            runtime_coordinator: self.env.runtime_coordinator.clone(),
            has_pty: self.env.pty.is_some(),
        }
    }

    pub async fn invalidate_enrichment_cache(&self) {
        let _permit = self.live_snapshot.lock().await;
        let mut cache = lock(&self.enrichment);
        *cache = AcpRegistryEnrichmentCache {
            generation: cache.generation + 1,
            entry: None,
        };
    }

    pub async fn clear_live_state(&self) {
        if let Some(coordinator) = &self.env.runtime_coordinator {
            coordinator
                .clear_live_configuration(&self.instance_id)
                .await;
            coordinator
                .clear_available_commands(&self.instance_id)
                .await;
        }
        self.learned.clear();
    }

    /// `applyLiveConfiguration`.
    pub fn apply_live_configuration(
        &self,
        provider: &Provider,
        configuration: &AcpRegistryLiveConfiguration,
    ) -> Provider {
        if let Some((model_id, options)) = acp_registry_current_model_options(configuration) {
            self.learned
                .learn(&model_id, options, LearnedOptionSource::Live);
        }
        with_acp_registry_learned_model_options(
            apply_acp_registry_live_configuration(
                provider,
                configuration,
                &self.settings.custom_models,
                models_of(provider),
                self.cline_thinking(),
            ),
            &self.learned.get(),
        )
    }

    /// `withLiveRuntimeState`.
    pub async fn with_live_runtime_state(&self, input: Provider) -> Provider {
        let auth_status = input
            .get("auth")
            .and_then(|auth| auth["status"].as_str())
            .map(str::to_owned);
        if auth_status.as_deref() == Some("unauthenticated") {
            self.authentication.set(false);
        }
        let flag = |key: &str| input.get(key) == Some(&Value::Bool(true));
        if flag("installed") {
            self.learned
                .set_version(text_of(&input, "version").map(str::to_owned));
        }
        let confirmed = flag("enabled")
            && flag("installed")
            && auth_status.as_deref() == Some("unknown")
            && self.authentication.get();
        let mut provider = input;
        if confirmed && let Some(auth) = provider.get_mut("auth") {
            auth["status"] = json!("authenticated");
        }
        let Some(coordinator) = &self.env.runtime_coordinator else {
            return with_cline_thinking_on_models(
                with_acp_registry_learned_model_options(provider, &self.learned.get()),
                self.cline_thinking(),
            );
        };
        let commands = coordinator.get_available_commands(&self.instance_id).await;
        let with_commands = apply_acp_registry_available_commands(&provider, commands.as_ref());
        let configuration = coordinator
            .get_live_configuration(&self.instance_id)
            .await
            .as_ref()
            .and_then(live_configuration_from_value);
        let with_configuration = match configuration {
            Some(configuration) => self.apply_live_configuration(&with_commands, &configuration),
            None => with_acp_registry_learned_model_options(with_commands, &self.learned.get()),
        };
        let action = coordinator.get_url_auth_action(&self.instance_id).await;
        with_cline_thinking_on_models(
            apply_acp_registry_url_auth_action(&with_configuration, action),
            self.cline_thinking(),
        )
    }

    /// `checkProvider`.
    pub async fn check_provider(&self) -> Provider {
        let checked_at = (self.env.snapshot.now_iso)();
        let mut provider = check_acp_registry_provider_readiness(
            &self.identity,
            &self.settings,
            &self.environment,
            &checked_at,
            self.env.catalog.as_ref(),
        )
        .await;
        let version = lock(&self.reported_local_version).clone();
        if provider.get("installed") == Some(&Value::Bool(true))
            && provider.get("version") == Some(&Value::Null)
            && let Some(version) = version
        {
            provider.insert("version".to_owned(), json!(version));
        }
        self.with_live_runtime_state(provider).await
    }

    /// `modelsToDiscover`.
    fn models_to_discover(&self, provider: &Provider) -> Vec<String> {
        self.learned
            .set_version(text_of(provider, "version").map(str::to_owned));
        // Without settings the hidden models are unknown, so nothing is opened.
        match (self.env.snapshot.get_settings)() {
            Ok(settings) => {
                acp_registry_models_to_discover(provider, &settings, &self.learned.get())
            }
            Err(_) => Vec::new(),
        }
    }

    /// `rememberEnrichment`: ready and failed results are both reused until their deadline.
    fn remember(&self, enriched: &Provider, generation: u64) {
        if text_of(enriched, "status") == Some("ready")
            && is_local_acp_source(&self.settings.source)
        {
            *lock(&self.reported_local_version) = text_of(enriched, "version").map(str::to_owned);
        }
        let completed_at = now_millis();
        let expires_at = if text_of(enriched, "status") == Some("ready") {
            acp_registry_probe_expires_at(enriched, completed_at)
        } else {
            Some(completed_at.saturating_add(PROBE_FAILURE_TTL_MS))
        };
        let mut cache = lock(&self.enrichment);
        if cache.generation == generation {
            cache.entry = Some(AcpRegistryEnrichmentEntry {
                provider: enriched.clone(),
                expires_at,
            });
        }
    }

    /// `enrichProviderCached`; the generation is the one `publish` checks.
    pub(crate) async fn enrich_provider_cached(
        self: &Arc<Self>,
        base: &Provider,
        publish: &Publish,
        probe_configuration: &AcpRegistryConfigurationProbe,
    ) -> (Provider, u64) {
        let now = now_millis();
        let (generation, cached) = {
            let cache = lock(&self.enrichment);
            (cache.generation, cache.entry.clone())
        };
        if let Some(cached) = cached
            && is_acp_registry_cache_valid(
                &cached,
                text_of(base, "version"),
                is_local_acp_source(&self.settings.source),
                now,
            )
        {
            let mut provider = cached.provider;
            if let Some(checked_at) = base.get("checkedAt") {
                provider.insert("checkedAt".to_owned(), checked_at.clone());
            }
            return (provider, generation);
        }
        let discovery = Arc::new(Discovering {
            state: Arc::clone(self),
            publish: Arc::clone(publish),
            generation,
        });
        let checked_at = (self.env.snapshot.now_iso)();
        let enriched = check_acp_registry_provider_status(
            CheckProviderStatus {
                identity: &self.identity,
                settings: &self.settings,
                cwd: &self.env.cwd,
                environment: &self.environment,
                model_discovery: Some(discovery),
                checked_at: &checked_at,
            },
            self.env.catalog.as_ref(),
            probe_configuration,
        )
        .await;
        self.remember(&enriched, generation);
        (enriched, generation)
    }

    /// `publishEnriched`.
    async fn publish_enriched(
        &self,
        provider: Provider,
        generation: u64,
        publish_snapshot: &PublishSnapshot,
    ) {
        let _permit = self.live_snapshot.lock().await;
        if lock(&self.enrichment).generation == generation {
            let next = self.with_live_runtime_state(provider).await;
            self.send(next, publish_snapshot);
        }
    }

    fn send(&self, provider: Provider, publish_snapshot: &PublishSnapshot) {
        match serde_json::from_value(Value::Object(provider)) {
            Ok(provider) => publish_snapshot(provider),
            Err(error) => (self.env.snapshot.log_error)(&error.to_string()),
        }
    }
}

type PublishSnapshot = Arc<dyn Fn(ServerProvider) + Send + Sync>;

/// `publish`: what the probe found first, before discovery adds options to it.
pub(crate) type Publish = Arc<dyn Fn(Provider, u64) -> BoxFuture<'static, ()> + Send + Sync>;

struct Discovering {
    state: Arc<InstanceState>,
    publish: Publish,
    generation: u64,
}

impl ProviderModelDiscovery for Discovering {
    fn on_probed<'a>(&'a self, provider: &'a Provider) -> BoxFuture<'a, Vec<String>> {
        async move {
            let model_ids = self.state.models_to_discover(provider);
            if !model_ids.is_empty() {
                self.state.remember(provider, self.generation);
                (self.publish)(provider.clone(), self.generation).await;
            }
            model_ids
        }
        .boxed()
    }

    fn on_discovered(&self, configuration: AcpRegistryLiveConfiguration) -> BoxFuture<'_, ()> {
        if let Some((model_id, options)) = acp_registry_current_model_options(&configuration) {
            self.state
                .learned
                .learn(&model_id, options, LearnedOptionSource::Discovered);
        }
        std::future::ready(()).boxed()
    }
}

fn provider_of(snapshot: &ServerProvider) -> Provider {
    match serde_json::to_value(snapshot) {
        Ok(Value::Object(provider)) => provider,
        _ => Map::new(),
    }
}

fn configuration_probe(services: AcpRegistryProbeServices) -> AcpRegistryConfigurationProbe {
    Arc::new(move |input: AcpRegistryConfigurationProbeInput| {
        let services = services.clone();
        async move { probe_acp_registry_configuration(&services, &input).await }.boxed()
    })
}

/// `publishEnrichment` of `enrichSnapshot`.
async fn publish_enrichment(
    state: Arc<InstanceState>,
    snapshot: Provider,
    publish_snapshot: PublishSnapshot,
) {
    let _probing = Probing::begin(&state);
    let publish: Publish = {
        let (state, publish_snapshot) = (Arc::clone(&state), Arc::clone(&publish_snapshot));
        Arc::new(move |provider, generation| {
            let (state, publish_snapshot) = (Arc::clone(&state), Arc::clone(&publish_snapshot));
            async move {
                state
                    .publish_enriched(provider, generation, &publish_snapshot)
                    .await;
            }
            .boxed()
        })
    };
    let probe = configuration_probe(state.probe_services());
    let enrichment = {
        let (state, publish) = (Arc::clone(&state), Arc::clone(&publish));
        move || {
            let (state, publish) = (Arc::clone(&state), Arc::clone(&publish));
            let (snapshot, probe) = (snapshot.clone(), Arc::clone(&probe));
            async move {
                Ok::<_, Infallible>(
                    state
                        .enrich_provider_cached(&snapshot, &publish, &probe)
                        .await,
                )
            }
        }
    };
    let Ok((provider, generation)) = match &state.env.runtime_coordinator {
        Some(coordinator) => {
            let agent_id = if is_local_acp_source(&state.settings.source) {
                format!("local:{}", state.instance_id)
            } else {
                state.settings.agent_id.clone()
            };
            coordinator
                .run_background_probe_between_startups(&agent_id, enrichment)
                .await
        }
        None => enrichment().await,
    };
    publish(provider, generation).await;
}

type LiveChange = Arc<dyn Fn(&InstanceState, Provider) -> Provider + Send + Sync>;

/// The three `watch…` streams of `enrichSnapshot`.
async fn publish_live_updates(
    state: Arc<InstanceState>,
    get_snapshot: Arc<dyn Fn() -> ServerProvider + Send + Sync>,
    publish_snapshot: PublishSnapshot,
) {
    let Some(coordinator) = state.env.runtime_coordinator.clone() else {
        return;
    };
    let update = {
        let state = Arc::clone(&state);
        move |change: LiveChange| {
            let state = Arc::clone(&state);
            let get_snapshot = Arc::clone(&get_snapshot);
            let publish_snapshot = Arc::clone(&publish_snapshot);
            async move {
                let _permit = state.live_snapshot.lock().await;
                let next = change(&state, provider_of(&get_snapshot()));
                state.send(next, &publish_snapshot);
            }
        }
    };
    let commands = {
        let update = update.clone();
        coordinator.watch_available_commands(&state.instance_id, move |commands: Value| {
            update(Arc::new(move |_, current| {
                apply_acp_registry_available_commands(&current, Some(&commands))
            }))
        })
    };
    let configuration = {
        let update = update.clone();
        coordinator.watch_live_configuration(&state.instance_id, move |value: Value| {
            let update = update.clone();
            async move {
                let Some(configuration) = live_configuration_from_value(&value) else {
                    return;
                };
                update(Arc::new(move |state: &InstanceState, current| {
                    let next = state.apply_live_configuration(&current, &configuration);
                    let now = now_millis();
                    let mut cache = lock(&state.enrichment);
                    *cache = update_acp_registry_enrichment_cache(
                        std::mem::take(&mut *cache),
                        &configuration,
                        &state.settings.custom_models,
                        now,
                        // Without it the cached snapshot drops Cline's thinking option again.
                        state.cline_thinking(),
                    );
                    next
                }))
                .await;
            }
        })
    };
    let url_auth_action =
        coordinator.watch_url_auth_action(&state.instance_id, move |action: Option<Value>| {
            update(Arc::new(move |_, current| {
                apply_acp_registry_url_auth_action(&current, action.clone())
            }))
        });
    tokio::join!(commands, configuration, url_auth_action);
}

fn enrich_snapshot(state: Arc<InstanceState>) -> EnrichSnapshot<AcpRegistrySettings> {
    Arc::new(
        move |input: EnrichSnapshotInput<ProviderSnapshotSettings<AcpRegistrySettings>>| {
            let state = Arc::clone(&state);
            async move {
                let snapshot = provider_of(&input.snapshot);
                if snapshot.get("installed") != Some(&Value::Bool(true)) {
                    return;
                }
                tokio::join!(
                    publish_enrichment(
                        Arc::clone(&state),
                        snapshot,
                        Arc::clone(&input.publish_snapshot),
                    ),
                    publish_live_updates(state, input.get_snapshot, input.publish_snapshot),
                );
            }
            .boxed()
        },
    )
}

fn environment_entries(environment: &[Value]) -> Vec<ProviderInstanceEnvironmentEntry> {
    environment
        .iter()
        .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
        .collect()
}

/// `AcpRegistryDriver.create`.
pub async fn create_acp_registry_provider_instance(
    input: ProviderDriverCreateInput<AcpRegistrySettings>,
    env: AcpRegistryDriverEnv,
) -> Result<AcpRegistryProviderInstance, ProviderDriverError> {
    if runs_kilo_serve(&input.config, &input.environment) {
        let (instance, snapshot) = create_kilo_serve_instance(input, env.kilo_serve).await?;
        return Ok(AcpRegistryProviderInstance {
            instance,
            snapshot: AcpRegistrySnapshot::KiloServe(snapshot),
            auth: None,
            session_management: None,
            scope: ProviderAuthScope::make(),
        });
    }
    let instance_id = input.instance_id.clone();
    let scope = ProviderAuthScope::make();
    if let Some(coordinator) = &env.runtime_coordinator {
        coordinator.clear_available_commands(&instance_id).await;
        coordinator.clear_live_configuration(&instance_id).await;
        let (coordinator, instance_id) = (coordinator.clone(), instance_id.clone());
        scope.add_finalizer(async move {
            coordinator.clear_available_commands(&instance_id).await;
            coordinator.clear_live_configuration(&instance_id).await;
        });
    }
    let driver_identity = DriverIdentity::new(DRIVER_KIND, &input);
    let identity = SnapshotIdentity {
        instance_id: instance_id.clone(),
        display_name: input.display_name.clone(),
        accent_color: input.accent_color.clone(),
        continuation_key: driver_identity.continuation.continuation_key.clone(),
    };
    let settings = AcpRegistrySettings {
        enabled: input.enabled,
        ..input.config.clone()
    };
    let environment = env.adapter.merge_environment(&input.environment);
    let adapter_services = AcpRegistryAdapterServices {
        catalog: Arc::clone(&env.catalog) as Arc<dyn AcpRegistryCatalog>,
        runtime_coordinator: env.runtime_coordinator.clone(),
        session_runtime: Arc::clone(&env.adapter.session_runtime),
        kilo: env.kilo.clone(),
    };
    let orchestration_adapter = create_acp_registry_adapter_v2(
        &input,
        &env.adapter,
        &adapter_services,
        Arc::clone(&env.continuation_requests),
    )
    .await;
    let cache_dir = env.adapter.adapter.paths.provider_status_cache_dir.clone();
    let authentication =
        make_acp_registry_authentication_state(AcpRegistryAuthenticationStateInput {
            cache_dir: cache_dir.clone(),
            instance_id: instance_id.clone(),
            settings: settings.clone(),
            environment: environment_entries(&input.environment),
            process_environment: environment.clone(),
        });
    // Refreshes rebuild the snapshot from the probe, so per-model options reported by sessions
    // and probe discovery are kept here and on disk.
    let learned =
        make_acp_registry_learned_model_options_store(AcpRegistryLearnedModelOptionsStoreInput {
            cache_dir,
            instance_id: instance_id.clone(),
            settings: settings.clone(),
        });
    let state = Arc::new(InstanceState {
        instance_id: instance_id.clone(),
        identity: identity.clone(),
        settings: settings.clone(),
        environment: environment.clone(),
        env: env.clone(),
        authentication,
        learned,
        reported_local_version: Mutex::new(None),
        enrichment: Mutex::default(),
        live_snapshot: tokio::sync::Mutex::new(()),
        probes: watch::Sender::new(0),
    });
    let snapshot = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: settings.clone(),
            identity: driver_identity.clone(),
            resolve_maintenance: manual_only_maintenance(DRIVER_KIND),
            // Inspection may fetch the registry when its disk cache is missing; creation must
            // not wait on that.
            initial: build_initial_acp_registry_snapshot(
                &identity,
                &settings,
                &(env.snapshot.now_iso)(),
            ),
            check: {
                let state = Arc::clone(&state);
                Arc::new(move || {
                    let state = Arc::clone(&state);
                    async move { state.check_provider().await }.boxed()
                })
            },
            enrich_version_advisory: false,
        },
        DriverSnapshotHooks {
            enrich: Some(enrich_snapshot(Arc::clone(&state))),
            have_settings_changed: Some(Arc::new({
                let state = Arc::clone(&state);
                move |previous: &ProviderSnapshotSettings<AcpRegistrySettings>,
                      next: &ProviderSnapshotSettings<AcpRegistrySettings>| {
                    let changed = have_provider_snapshot_settings_changed(previous, next);
                    if changed {
                        let mut cache = lock(&state.enrichment);
                        cache.generation += 1;
                        cache.entry = None;
                    }
                    changed
                }
            })),
            ..DriverSnapshotHooks::default()
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: DRIVER_KIND.to_owned(),
        instance_id: instance_id.clone(),
        detail: "Failed to build the ACP Registry provider snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    let auth = make_auth_controller(&state, &snapshot, &scope);
    let text_generation = make_acp_registry_text_generation(
        state.probe_services(),
        AcpRegistryConfigurationProbeInput {
            instance_id: instance_id.clone(),
            settings: settings.clone(),
            cwd: String::new(),
            environment,
            model_discovery: None,
        },
        Arc::new(GitBranchNames),
    );
    let invalidate_caches = {
        let state = Arc::clone(&state);
        Arc::new(move || {
            let state = Arc::clone(&state);
            async move {
                if let Some(coordinator) = &state.env.runtime_coordinator {
                    coordinator
                        .clear_live_configuration(&state.instance_id)
                        .await;
                }
                state.learned.clear();
                state.invalidate_enrichment_cache().await;
            }
            .boxed()
        }) as _
    };
    let instance = ProviderInstance {
        instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity: driver_identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: Some(invalidate_caches),
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Arc::new(orchestration_adapter),
        text_generation: Arc::new(text_generation),
        auth: Some(Box::new(auth.clone())),
        acp_session_management: None,
    };
    Ok(AcpRegistryProviderInstance {
        instance,
        snapshot: AcpRegistrySnapshot::Registry(snapshot),
        auth: Some(auth),
        session_management: Some(AcpRegistrySessionManagementService::new(state)),
        scope,
    })
}

/// `AcpRegistryDriver`.
pub fn acp_registry_driver(env: AcpRegistryDriverEnv) -> ProviderDriver<AcpRegistrySettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "ACP Registry".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: Some(false),
        },
        json!(AcpRegistrySettings::default()),
        Box::new(AcpRegistrySettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move {
                Ok(create_acp_registry_provider_instance(input, env)
                    .await?
                    .instance)
            }
            .boxed()
        }),
        Some(Box::new(KiloUsageReader)),
    )
}

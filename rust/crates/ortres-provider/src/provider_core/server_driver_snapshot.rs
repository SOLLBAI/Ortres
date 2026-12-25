#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! What the `create` of the provider drivers share: the services they read,
//! the managed snapshot over `makeProviderSnapshotSettingsSource`, and `unsupportedTextGeneration`.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_types::server::{
    ServerProvider, ServerProviderUsageLimits, ServerSettingsError, ServerSettingsErrorOperation,
    ServerSettingsErrorTag,
};
use serde_json::{Map, Value};

use super::server_driver::{
    ProviderContinuationIdentity, ProviderDriverCreateInput, default_provider_continuation_identity,
};
use super::server_instance_identity::{WithInstanceIdentityInput, with_instance_identity};
use super::server_maintenance::ProviderMaintenanceCapabilities;
use super::server_maintenance_resolver::is_win_get_claude_command_path::{
    ResolvedMaintenance, Services,
};
use super::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    CachedProviderMaintenanceResolution, RegistryClient,
    enrich_provider_snapshot_with_version_advisory, make_cached_provider_maintenance_resolution,
};
use super::server_maintenance_resolver::{
    ManualOnlyInput, make_manual_only_provider_maintenance_capabilities,
};
use super::server_managed_provider::{
    EnrichSnapshotInput, MadeManagedServerProvider, ManagedProviderHost,
    ManagedServerProviderInput, RefreshOnInterval, make_managed_server_provider,
};
use super::server_provider_host::SettingsStream;
use super::server_provider_latest_versions::ProviderLatestVersions;
use super::server_snapshot::ManagedServerProvider;
use super::server_snapshot_probe::ProbeCommands;
use super::server_snapshot_settings::{
    ProviderSnapshotSettings, have_provider_snapshot_settings_changed,
    make_provider_snapshot_settings_source,
};
use super::server_text_generation_operations::{
    GitBranchNames, ProviderTextGeneration, Request, from_runner,
};
use super::server_text_generation_utils::TextGenerationError;

/// The services of a driver's environment that its snapshot uses.
#[derive(Clone)]
pub struct DriverSnapshotServices {
    /// `ProviderHost.settings.get`.
    pub get_settings: Arc<dyn Fn() -> Result<Value, String> + Send + Sync>,
    /// `ProviderHost.settings.subscribe`.
    pub subscribe_settings: Arc<dyn Fn() -> Result<SettingsStream, String> + Send + Sync>,
    /// `ProviderHost.shouldRunBackgroundWork`.
    pub should_run_background_work: Arc<dyn Fn(&Value) -> bool + Send + Sync>,
    /// `ProviderHost.awaitServerReady`.
    pub await_server_ready: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
    pub log_error: Arc<dyn Fn(&str) + Send + Sync>,
    pub commands: ProbeCommands,
    /// `HttpClient.HttpClient`.
    pub http_client: Arc<dyn RegistryClient>,
    pub latest_versions: Arc<ProviderLatestVersions>,
    pub maintenance: Services,
    /// `HostProcess.KernelRelease`.
    pub kernel_release: String,
    /// `DateTime.now`.
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

/// `DriverSnapshot.snapshot` for settings of type `S`.
pub type DriverSnapshot<S> = Arc<MadeManagedServerProvider<ProviderSnapshotSettings<S>>>;

/// `snapshot.getSnapshot` as the JSON the server sends.
pub async fn snapshot_json<S>(snapshot: &DriverSnapshot<S>) -> Value
where
    S: Clone + Send + Sync + 'static,
{
    serde_json::json!(snapshot.get_snapshot().await)
}

/// `stampIdentity` with the continuation identity it holds.
#[derive(Clone)]
pub struct DriverIdentity {
    pub continuation: ProviderContinuationIdentity,
    stamp: WithInstanceIdentityInput,
}

impl DriverIdentity {
    pub fn new<Config>(driver_kind: &str, input: &ProviderDriverCreateInput<Config>) -> Self {
        let continuation = default_provider_continuation_identity(driver_kind, &input.instance_id);
        Self::with_continuation(continuation, input)
    }

    /// For a driver whose instances can share one continuation group.
    pub fn with_continuation<Config>(
        continuation: ProviderContinuationIdentity,
        input: &ProviderDriverCreateInput<Config>,
    ) -> Self {
        let stamp = WithInstanceIdentityInput {
            instance_id: input.instance_id.clone(),
            driver_kind: continuation.driver_kind.clone(),
            display_name: input.display_name.clone(),
            accent_color: input.accent_color.clone(),
            continuation_group_key: continuation.continuation_key.clone(),
        };
        Self {
            continuation,
            stamp,
        }
    }

    fn apply(&self, draft: Map<String, Value>) -> Result<ServerProvider, String> {
        let stamped =
            with_instance_identity(&self.stamp, draft.into_iter().collect::<BTreeMap<_, _>>());
        serde_json::from_value(serde_json::json!(stamped)).map_err(|error| error.to_string())
    }
}

fn settings_error(operation: ServerSettingsErrorOperation, cause: String) -> ServerSettingsError {
    ServerSettingsError {
        cause: Some(Some(Value::String(cause))),
        environment_variable: None,
        managed_by: None,
        managed_setting: None,
        operation,
        provider_instance_id: None,
        provider_label: None,
        settings_path: String::new(),
        tag: ServerSettingsErrorTag::ServerSettingsError,
        extra: Map::new(),
    }
}

/// A driver whose own settings read failed.
pub fn read_settings_error(cause: String) -> ServerSettingsError {
    settings_error(ServerSettingsErrorOperation::ReadFile, cause)
}

/// A driver whose snapshot draft is not a `ServerProvider`.
pub fn normalize_settings_error(cause: String) -> ServerSettingsError {
    settings_error(ServerSettingsErrorOperation::Normalize, cause)
}

fn error_text(error: &ServerSettingsError) -> String {
    match &error.cause {
        Some(Some(Value::String(cause))) => cause.clone(),
        _ => serde_json::json!(error).to_string(),
    }
}

/// `ResolvedMaintenance` as the capabilities TypeScript has in one object.
pub fn capabilities(resolved: &Arc<ResolvedMaintenance>) -> ProviderMaintenanceCapabilities {
    let full = &resolved.capabilities;
    ProviderMaintenanceCapabilities {
        provider: full.provider.clone(),
        package_name: full.package_name.clone(),
        update: full.update.clone(),
        latest_version: full.latest_version.clone(),
        lookup_latest_version: resolved.lookup_latest_version.clone(),
        latest_version_cache_key: full.latest_version_cache_key.clone(),
        compare_versions: full.compare_versions.as_ref().map(|_| {
            let resolved = Arc::clone(resolved);
            Box::new(move |current: &str, latest: &str| {
                resolved
                    .capabilities
                    .compare_versions
                    .as_ref()
                    .map_or(0, |compare| compare(current, latest))
            }) as _
        }),
        install_path: full.install_path.clone(),
        manual_command: full.manual_command.clone(),
    }
}

/// `resolveMaintenance` of a driver whose tool Ortres cannot update:
/// `makeManualOnlyProviderMaintenanceCapabilities({ provider, packageName: null })`.
pub fn manual_only_maintenance(provider: &str) -> CachedProviderMaintenanceResolution {
    let provider = provider.to_owned();
    make_cached_provider_maintenance_resolution(move || {
        let manual = make_manual_only_provider_maintenance_capabilities(ManualOnlyInput {
            provider: provider.clone(),
            package_name: None,
            install_path: None,
            has_lookup: false,
            manual_command: None,
        });
        Box::pin(std::future::ready(ResolvedMaintenance::from_basic(manual)))
    })
}

/// What a driver passes to `makeManagedServerProvider`.
pub struct DriverSnapshotInput<S> {
    /// `effectiveConfig`.
    pub settings: S,
    pub identity: DriverIdentity,
    pub resolve_maintenance: CachedProviderMaintenanceResolution,
    /// `initialSnapshot` before `stampIdentity`.
    pub initial: Map<String, Value>,
    /// `checkProvider` before `stampIdentity`.
    pub check: Arc<dyn Fn() -> BoxFuture<'static, Map<String, Value>> + Send + Sync>,
    /// Whether `enrichSnapshot` adds the version advisory.
    pub enrich_version_advisory: bool,
}

/// What only some drivers pass to `makeManagedServerProvider`.
pub struct DriverSnapshotHooks<S> {
    pub refresh_on_interval: RefreshOnInterval,
    /// Replaces `DriverSnapshotInput::resolve_maintenance` as the snapshot's own resolver.
    pub resolve_maintenance: Option<ResolveMaintenance>,
    /// Replaces the version advisory.
    pub enrich: Option<EnrichSnapshot<S>>,
    /// Replaces `haveProviderSnapshotSettingsChanged`.
    pub have_settings_changed: Option<HaveSettingsChanged<S>>,
    /// `checkUsageLimits`.
    pub check_usage_limits: Option<CheckUsageLimits>,
    /// `checkProviderOnSettingsChange`.
    pub check_provider_on_settings_change: Option<HaveSettingsChanged<S>>,
}

pub type CheckUsageLimits =
    Arc<dyn Fn() -> BoxFuture<'static, Option<ServerProviderUsageLimits>> + Send + Sync>;

pub type HaveSettingsChanged<S> =
    Arc<dyn Fn(&ProviderSnapshotSettings<S>, &ProviderSnapshotSettings<S>) -> bool + Send + Sync>;

/// The argument is `fresh`.
pub type ResolveMaintenance =
    Arc<dyn Fn(bool) -> BoxFuture<'static, ProviderMaintenanceCapabilities> + Send + Sync>;

pub type EnrichSnapshot<S> = Arc<
    dyn Fn(EnrichSnapshotInput<ProviderSnapshotSettings<S>>) -> BoxFuture<'static, ()>
        + Send
        + Sync,
>;

impl<S> Default for DriverSnapshotHooks<S> {
    fn default() -> Self {
        Self {
            refresh_on_interval: RefreshOnInterval::Always,
            resolve_maintenance: None,
            enrich: None,
            have_settings_changed: None,
            check_usage_limits: None,
            check_provider_on_settings_change: None,
        }
    }
}

/// The error text is the cause of the driver's "Failed to build … snapshot." error.
pub async fn make_driver_snapshot<S>(
    input: DriverSnapshotInput<S>,
    services: &DriverSnapshotServices,
) -> Result<DriverSnapshot<S>, String>
where
    S: Clone + PartialEq + Send + Sync + 'static,
{
    make_driver_snapshot_with(input, DriverSnapshotHooks::default(), services).await
}

pub async fn make_driver_snapshot_with<S>(
    input: DriverSnapshotInput<S>,
    hooks: DriverSnapshotHooks<S>,
    services: &DriverSnapshotServices,
) -> Result<DriverSnapshot<S>, String>
where
    S: Clone + PartialEq + Send + Sync + 'static,
{
    let DriverSnapshotInput {
        settings,
        identity,
        resolve_maintenance,
        initial,
        check,
        enrich_version_advisory,
    } = input;
    let resolve_maintenance = Arc::new(resolve_maintenance);
    let initial = identity.apply(initial)?;
    let (_, stream_settings) = make_provider_snapshot_settings_source(
        settings.clone(),
        services.get_settings.as_ref(),
        (services.subscribe_settings)()?,
    );
    let get_settings = Arc::clone(&services.get_settings);
    let enrich = Arc::clone(&resolve_maintenance);
    let enrich_services = services.clone();
    let managed = ManagedServerProviderInput {
        resolve_maintenance: hooks.resolve_maintenance.unwrap_or_else(|| {
            Arc::new(move |fresh| {
                let resolution = Arc::clone(&resolve_maintenance);
                async move { capabilities(&resolution.get(fresh).await) }.boxed()
            })
        }),
        get_settings: Arc::new(move || {
            let (current, _) = make_provider_snapshot_settings_source(
                settings.clone(),
                get_settings.as_ref(),
                futures::StreamExt::boxed(futures::stream::empty()),
            );
            let current = current
                .map_err(|cause| settings_error(ServerSettingsErrorOperation::ReadFile, cause));
            std::future::ready(current).boxed()
        }),
        stream_settings,
        have_settings_changed: hooks
            .have_settings_changed
            .unwrap_or_else(|| Arc::new(have_provider_snapshot_settings_changed)),
        initial_snapshot: Box::new(move |_| std::future::ready(initial).boxed()),
        check_provider: Arc::new(move |_| {
            let (draft, identity) = (check(), identity.clone());
            async move {
                identity
                    .apply(draft.await)
                    .map_err(|cause| settings_error(ServerSettingsErrorOperation::Normalize, cause))
            }
            .boxed()
        }),
        check_usage_limits: hooks.check_usage_limits,
        invalidate_usage_cache: None,
        enrich_snapshot: hooks.enrich.or_else(|| {
            enrich_version_advisory.then(|| {
                Arc::new(
                    move |input: EnrichSnapshotInput<ProviderSnapshotSettings<S>>| {
                        let (resolution, services) = (Arc::clone(&enrich), enrich_services.clone());
                        async move {
                            let maintenance = resolution.get(false).await;
                            let now_iso = Arc::clone(&services.now_iso);
                            let enriched = enrich_provider_snapshot_with_version_advisory(
                                &services.latest_versions,
                                &services.http_client,
                                move || now_iso(),
                                input.snapshot,
                                Some(&maintenance),
                                Some(input.settings.enable_provider_update_checks),
                            )
                            .await;
                            (input.publish_snapshot)(enriched);
                        }
                        .boxed()
                    },
                ) as _
            })
        }),
        refresh_interval: None,
        refresh_on_interval: hooks.refresh_on_interval,
        check_provider_on_settings_change: hooks.check_provider_on_settings_change,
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
        .map_err(|error| error_text(&error))
}

/// `unsupportedTextGeneration`: every operation fails with `detail`.
pub fn unsupported_text_generation(detail: &'static str) -> ProviderTextGeneration {
    from_runner(
        Arc::new(move |request: Request| {
            let error = TextGenerationError {
                operation: request.operation.as_str().to_owned(),
                detail: detail.to_owned(),
                cause: None,
            };
            Box::pin(std::future::ready(Err(error)))
        }),
        Arc::new(GitBranchNames),
    )
}

#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/driver.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::stream::BoxStream;
use ortres_shared::date_parse::date_parse;
use ortres_types::server::{ServerProvider, ServerSettingsError};
use serde_json::{Map, Value, json};

use super::server_adapter::tools_with_native_rows::{MuseAdapterServices, make_muse_adapter_v2};
use super::server_adapter::{
    CreateMuseHostFn, MuseAdapterV2Options, MuseModelCatalogFn, MuseNativeEventLogFn,
    MuseSettings as MuseAdapterSettings, OfferContinuationFn,
};
use super::server_maintenance::{MUSE_MAINTENANCE, enrich_muse_snapshot, latest_muse_version};
use super::server_status::{
    MuseStatusServices, check_muse_provider_status, make_pending_muse_provider,
};
use super::server_text_generation::{MuseTextGenerationOptions, make_muse_text_generation};
use super::server_usage::muse_usage_reader;
use super::server_usage_limits::ProviderUsageLimitsReport as MuseUsageLimitsReport;
use super::settings::MuseSettings;
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput,
    DriverSnapshotServices, capabilities, make_driver_snapshot_with, snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    CachedProviderMaintenanceResolution, make_cached_provider_maintenance_resolution,
};
use crate::provider_core::server_maintenance_resolver::npm_prefix::resolve_provider_maintenance_capabilities_effect;
use crate::provider_core::server_snapshot::{ManagedServerProvider, ProviderUsageLimitsReport};
use crate::provider_core::server_text_generation_operations::GitBranchNames;
use crate::provider_core::server_usage_limits::{MakeUsageLimitsInput, make_usage_limits};
use crate::server_sdk::make_muse_environment;

const DRIVER_KIND: &str = "muse";

/// `MuseDriverEnv`.
#[derive(Clone)]
pub struct MuseDriverEnv {
    pub adapter: MuseAdapterServices,
    pub snapshot: DriverSnapshotServices,
    /// `createMuseSdkHostEffect`; the Muse SDK has no Rust port.
    pub create_host: CreateMuseHostFn,
    /// `ProviderEventLoggers.native`.
    pub native_event_logger: Option<MuseNativeEventLogFn>,
    /// `ProviderContinuationRequests.offer`.
    pub continuation_requests: OfferContinuationFn,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    /// `HostProcess.HomeDirectory`.
    pub home: String,
}

/// `resolveInstallation` and `resolveMaintenance`.
#[derive(Clone)]
struct MuseInstallation {
    resolution: Arc<CachedProviderMaintenanceResolution>,
    services: DriverSnapshotServices,
    environment: Arc<HashMap<String, String>>,
}

impl MuseInstallation {
    /// `resolveMaintenance`. The maintenance runner requests fresh capabilities around an explicit
    /// update and needs the native target version to verify that the command actually upgraded.
    async fn resolve_maintenance(&self, fresh: bool) -> ProviderMaintenanceCapabilities {
        let resolved = self.resolution.get(fresh).await;
        let mut resolved = capabilities(&resolved);
        if fresh && resolved.lookup_latest_version.is_none() {
            let latest_version = latest_muse_version(
                &self.services.latest_versions,
                &self.services.http_client,
                &self.environment,
                true,
            )
            .await;
            if latest_version.is_some() {
                resolved.latest_version = Some(latest_version);
            }
        }
        resolved
    }

    /// The snapshot's own resolver: status refresh respects update checks.
    async fn resolve_for_status(&self, fresh: bool) -> ProviderMaintenanceCapabilities {
        if update_checks_enabled(&self.services) {
            self.resolve_maintenance(fresh).await
        } else {
            capabilities(&self.resolution.get(fresh).await)
        }
    }
}

fn update_checks_enabled(services: &DriverSnapshotServices) -> bool {
    match (services.get_settings)() {
        Ok(settings) => settings["enableProviderUpdateChecks"]
            .as_bool()
            .unwrap_or(true),
        Err(error) => {
            // TypeScript dies here; without its settings the server makes no update request.
            (services.log_error)(&error);
            false
        }
    }
}

fn resolved_maintenance(mut capabilities: ProviderMaintenanceCapabilities) -> ResolvedMaintenance {
    let lookup_latest_version = capabilities.lookup_latest_version.take();
    ResolvedMaintenance {
        capabilities,
        lookup_latest_version,
    }
}

type LatestUsage = Arc<Mutex<Option<MuseUsageLimitsReport>>>;

fn read_latest(latest: &LatestUsage) -> Option<MuseUsageLimitsReport> {
    latest
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `withLatestUsage`: only a running CLI reports usage; status probes cannot fetch it.
fn with_latest_usage(mut provider: Map<String, Value>, latest: &LatestUsage) -> Map<String, Value> {
    let Some(report) = read_latest(latest) else {
        return provider;
    };
    if let Some(label) = report.auth_label.filter(|label| !label.is_empty())
        && let Some(Value::Object(auth)) = provider.get_mut("auth")
    {
        auth.insert("label".to_owned(), json!(label));
    }
    let limits = make_usage_limits(MakeUsageLimitsInput {
        checked_at: report.checked_at,
        windows: report.windows,
    });
    provider.insert("usageLimits".to_owned(), json!(limits));
    provider
}

/// `Date.parse(report.checkedAt) < Date.parse(previous.checkedAt)`.
fn is_older(report: &MuseUsageLimitsReport, previous: &MuseUsageLimitsReport) -> bool {
    matches!(
        (date_parse(&report.checked_at), date_parse(&previous.checked_at)),
        (Some(report), Some(previous)) if report < previous
    )
}

/// The driver's `applyUsageLimits`: Muse reports its whole account each time.
struct AccountUsage {
    managed: DriverSnapshot<MuseSettings>,
    latest: LatestUsage,
    permit: tokio::sync::Mutex<()>,
}

impl AccountUsage {
    async fn apply(&self, report: MuseUsageLimitsReport) {
        let _permit = self.permit.lock().await;
        if read_latest(&self.latest).is_some_and(|previous| is_older(&report, &previous)) {
            return;
        }
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(report.clone());
        self.managed
            .apply_usage_limits(ProviderUsageLimitsReport {
                windows: report.windows,
                checked_at: report.checked_at,
                auth_label: report.auth_label,
                complete: Some(true),
            })
            .await;
    }
}

/// `{ ...snapshot, applyUsageLimits, resolveMaintenance, refreshUsage }`.
pub struct MuseSnapshot {
    pub managed: DriverSnapshot<MuseSettings>,
    usage: Arc<AccountUsage>,
    installation: MuseInstallation,
}

impl ManagedServerProvider for MuseSnapshot {
    async fn resolve_maintenance(&self, fresh: bool) -> ProviderMaintenanceCapabilities {
        self.installation.resolve_maintenance(fresh).await
    }

    async fn get_snapshot(&self) -> ServerProvider {
        self.managed.get_snapshot().await
    }

    async fn is_awaiting_first_check(&self) -> Option<bool> {
        self.managed.is_awaiting_first_check().await
    }

    async fn refresh(&self) -> ServerProvider {
        self.managed.refresh().await
    }

    async fn refresh_usage(&self) -> Option<Result<(), ServerSettingsError>> {
        Some(Ok(()))
    }

    fn stream_changes(&self) -> BoxStream<'_, ServerProvider> {
        self.managed.stream_changes()
    }

    async fn apply_usage_limits(&self, update: ProviderUsageLimitsReport) {
        let report = MuseUsageLimitsReport {
            checked_at: update.checked_at,
            windows: update.windows,
            auth_label: update.auth_label,
        };
        self.usage.apply(report).await;
    }
}

fn adapter_settings(settings: &MuseSettings) -> MuseAdapterSettings {
    MuseAdapterSettings {
        enabled: settings.enabled,
        binary_path: settings.binary_path.clone(),
        custom_models: settings.custom_models.clone(),
    }
}

/// `MuseDriver.create`, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_muse_provider_instance(
    input: ProviderDriverCreateInput<MuseSettings>,
    env: MuseDriverEnv,
) -> Result<(ProviderInstance, MuseSnapshot), ProviderDriverError> {
    // Drop an inherited META_API_KEY so Muse uses its login; an instance value still wins.
    let process_environment = Arc::new(merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &make_muse_environment(&env.host_environment),
        &env.home,
        &env.adapter.platform,
    ));
    let effective_config = MuseSettings {
        enabled: input.enabled,
        binary_path: ortres_paths::expand_home_path(&input.config.binary_path, &env.home),
        ..input.config.clone()
    };
    let identity = DriverIdentity::new(DRIVER_KIND, &input);
    let latest_usage = LatestUsage::default();

    let make_resolution = || {
        let services = Arc::clone(&env.snapshot.maintenance);
        let binary_path = effective_config.binary_path.clone();
        let process_environment = Arc::clone(&process_environment);
        make_cached_provider_maintenance_resolution(move || {
            let services = Arc::clone(&services);
            let (binary_path, env) = (binary_path.clone(), (*process_environment).clone());
            Box::pin(async move {
                resolve_provider_maintenance_capabilities_effect(
                    &services,
                    &MUSE_MAINTENANCE,
                    Some(&binary_path),
                    Some(env),
                )
                .await
            })
        })
    };
    let installation = MuseInstallation {
        resolution: Arc::new(make_resolution()),
        services: env.snapshot.clone(),
        environment: Arc::clone(&process_environment),
    };

    let hooks = DriverSnapshotHooks {
        resolve_maintenance: Some({
            let installation = installation.clone();
            Arc::new(move |fresh| {
                let installation = installation.clone();
                async move { installation.resolve_for_status(fresh).await }.boxed()
            })
        }),
        enrich: Some({
            let installation = installation.clone();
            Arc::new(move |input| {
                let installation = installation.clone();
                async move {
                    let maintenance = installation.resolve_maintenance(false).await;
                    let services = &installation.services;
                    let now_iso = Arc::clone(&services.now_iso);
                    let enriched = enrich_muse_snapshot(
                        &services.latest_versions,
                        &services.http_client,
                        move || now_iso(),
                        input.snapshot,
                        resolved_maintenance(maintenance),
                        input.settings.enable_provider_update_checks,
                        &installation.environment,
                    )
                    .await;
                    (input.publish_snapshot)(enriched);
                }
                .boxed()
            })
        }),
        ..DriverSnapshotHooks::default()
    };
    let managed = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            // Both users of the resolution are the hooks above.
            resolve_maintenance: make_resolution(),
            initial: make_pending_muse_provider(&effective_config, &(env.snapshot.now_iso)()),
            check: {
                let services = Arc::new(MuseStatusServices {
                    commands: env.snapshot.commands.clone(),
                    create_host: Arc::clone(&env.create_host),
                });
                let settings = Arc::new(effective_config.clone());
                let environment = Arc::clone(&process_environment);
                let cwd: Arc<str> = env.adapter.provider_host.cwd.as_str().into();
                let latest_usage = Arc::clone(&latest_usage);
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                Arc::new(move || {
                    let (services, settings) = (Arc::clone(&services), Arc::clone(&settings));
                    let (environment, cwd) = (Arc::clone(&environment), Arc::clone(&cwd));
                    let latest_usage = Arc::clone(&latest_usage);
                    let checked_at = now_iso();
                    async move {
                        let provider = check_muse_provider_status(
                            &services,
                            &settings,
                            &environment,
                            Some(&cwd),
                            &checked_at,
                        )
                        .await;
                        with_latest_usage(provider, &latest_usage)
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: false,
        },
        hooks,
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: DRIVER_KIND.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build Muse Code snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    let model_catalog: MuseModelCatalogFn = {
        let managed = Arc::clone(&managed);
        Arc::new(move || {
            let managed = Arc::clone(&managed);
            async move { json!(managed.get_snapshot().await.models) }
                .map(|models| match models {
                    Value::Array(models) => models,
                    _ => Vec::new(),
                })
                .boxed()
        })
    };
    let usage = Arc::new(AccountUsage {
        managed: Arc::clone(&managed),
        latest: latest_usage,
        permit: tokio::sync::Mutex::default(),
    });
    let orchestration_adapter = make_muse_adapter_v2(
        MuseAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: adapter_settings(&effective_config),
            environment: (*process_environment).clone(),
            model_catalog: Some(Arc::clone(&model_catalog)),
            create_host: Arc::clone(&env.create_host),
            request_timeout_ms: None,
            native_event_logger: env.native_event_logger.clone(),
            on_usage_limits: {
                let usage = Arc::clone(&usage);
                Some(Arc::new(move |report: MuseUsageLimitsReport| {
                    let usage = Arc::clone(&usage);
                    async move { usage.apply(report).await }.boxed()
                }))
            },
            continuation_requests: Some(Arc::clone(&env.continuation_requests)),
        },
        env.adapter.clone(),
    );
    let text_generation = make_muse_text_generation(
        adapter_settings(&effective_config),
        MuseTextGenerationOptions {
            environment: Some((*process_environment).clone()),
            model_catalog: Some(model_catalog),
            create_host: Arc::clone(&env.create_host),
            branch_names: Arc::new(GitBranchNames),
        },
    );

    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&managed).await,
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Arc::new(orchestration_adapter),
        text_generation: Arc::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok((
        instance,
        MuseSnapshot {
            managed,
            usage,
            installation,
        },
    ))
}

/// `MuseDriver`.
pub fn muse_driver(env: MuseDriverEnv) -> ProviderDriver<MuseSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "Muse Code".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(MuseSettings::default()),
        Box::new(MuseSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_muse_provider_instance(input, env).await?.0) }.boxed()
        }),
        Some(Box::new(muse_usage_reader())),
    )
}

#[cfg(test)]
#[path = "driver_tests.rs"]
pub(crate) mod driver_tests;

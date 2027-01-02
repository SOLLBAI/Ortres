#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/driver.ts`: the Pi driver puts together the adapter,
//! the gateway, text generation, the status check and the managed snapshot of one instance.

use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt;
use serde_json::{Map, Value, json};

use crate::provider_core::server_compatibility::ProviderCompatibilityLookup;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::Services;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    CachedProviderMaintenanceResolution, make_cached_provider_maintenance_resolution,
};
use crate::provider_core::server_maintenance_resolver::npm_prefix::{
    NativeUpdateHooks, make_package_managed_provider_maintenance_resolver,
    resolve_provider_maintenance_capabilities_effect,
};
use crate::provider_core::server_maintenance_resolver::{
    MiseProviderTool, NativeUpdate, PackageManagedProviderMaintenanceDefinition,
};
use crate::provider_core::server_text_generation_operations::GitBranchNames;
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_pi::server_adapter::rpiv_decoded::{
    PiAdapterV2DriverEnv, create_pi_adapter_v2,
};
use crate::provider_pi::server_flavor::{PI_FLAVOR, PiFlavor};
use crate::provider_pi::settings::PiSettings;
use crate::server_gateway::make_pi_gateway_source;
use crate::server_status::{
    CheckPiProviderStatusInput, LogWarningFn, MakeDiscoveryConnectionFn,
    PI_TEXT_GENERATION_DISCOVERY_TIMEOUT, build_initial_pi_provider_snapshot,
    check_pi_provider_status, discover_pi_commands_for_cwd, make_discovery_connection,
};
use crate::server_text_generation::{
    PiTextGenerationDeps, PiTextGenerationInput, make_pi_text_generation,
};
use crate::server_usage::{PiUsageReader, make_pi_usage_reader, pi_usage_reader};
use crate::usage_record::UsageProviderKind;

/// `PiDriverEnv`.
#[derive(Clone)]
pub struct PiDriverEnv {
    pub adapter: PiAdapterV2DriverEnv,
    pub snapshot: DriverSnapshotServices,
    /// `ProviderHost.compatibility`.
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    /// `Effect.logWarning` of the status check and text generation.
    pub log_warning: LogWarningFn,
}

/// The snapshot drafts of the status port are JSON objects.
fn into_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn process_environment<Config>(
    input: &ProviderDriverCreateInput<Config>,
    env: &PiAdapterV2DriverEnv,
) -> HashMap<String, String> {
    let mut merged = merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &env.host_environment,
        &env.home,
        ortres_shared::host_process::platform(),
    );
    // A value of the user or the instance wins.
    merged
        .entry("DO_NOT_TRACK".to_owned())
        .or_insert_with(|| "1".to_owned());
    merged
}

fn maintenance_resolution(
    flavor: &PiFlavor,
    services: Services,
    binary_path: String,
    environment: Arc<HashMap<String, String>>,
) -> CachedProviderMaintenanceResolution {
    let resolver = Arc::new(make_package_managed_provider_maintenance_resolver(
        PackageManagedProviderMaintenanceDefinition {
            provider: flavor.driver_kind.to_owned(),
            npm_package_name: flavor.npm_package_name.to_owned(),
            mise: flavor.mise_tool.map(|tool| MiseProviderTool {
                tool: tool.to_owned(),
                upgrade: None,
            }),
            native_update: Some(NativeUpdate {
                args: vec!["update".to_owned(), "--self".to_owned()],
                is_command_path: None,
                requires_command_path: None,
            }),
        },
        NativeUpdateHooks {
            is_command_path: None,
            env: None,
        },
    ));
    make_cached_provider_maintenance_resolution(move || {
        let (services, resolver) = (Arc::clone(&services), Arc::clone(&resolver));
        let (binary_path, environment) = (binary_path.clone(), (*environment).clone());
        Box::pin(async move {
            resolve_provider_maintenance_capabilities_effect(
                &services,
                resolver.as_ref(),
                Some(&binary_path),
                Some(environment),
            )
            .await
        })
    })
}

/// What `snapshotForCwd` reads.
struct Workspace {
    snapshot: DriverSnapshot<PiSettings>,
    make_connection: MakeDiscoveryConnectionFn,
    settings: PiSettings,
    environment: Arc<HashMap<String, String>>,
    flavor: PiFlavor,
    instance_id: String,
}

impl Workspace {
    async fn read(&self, cwd: String) -> Result<Value, ProviderDriverError> {
        let mut machine = snapshot_json(&self.snapshot).await;
        if !self.settings.enabled {
            return Ok(machine);
        }
        let commands = discover_pi_commands_for_cwd(
            &self.make_connection,
            &self.settings,
            &self.environment,
            &cwd,
            &self.flavor,
        )
        .await
        .map_err(|error| ProviderDriverError {
            driver: self.flavor.driver_kind.to_owned(),
            instance_id: self.instance_id.clone(),
            detail: format!(
                "Failed to discover {} workspace commands.",
                self.flavor.display_name
            ),
            cause: Some(format!("{error:?}")),
        })?;
        for (key, value) in into_map(commands) {
            machine[key] = value;
        }
        machine["slashCommandsPending"] = Value::Bool(false);
        Ok(machine)
    }
}

/// `create` of a Pi driver, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_pi_provider_instance(
    flavor: PiFlavor,
    input: ProviderDriverCreateInput<PiSettings>,
    env: PiDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<PiSettings>), ProviderDriverError> {
    let PiDriverEnv {
        adapter,
        snapshot: services,
        compatibility,
        log_warning,
    } = env;
    // Pi/OMP runs extensions' session_start in its cwd; the server's cwd is $HOME on packaged desktop.
    let probe_cwd = Path::new(&adapter.adapter.host.provider_status_cache_dir)
        .join(flavor.probe_dir_name)
        .to_string_lossy()
        .into_owned();
    let environment = Arc::new(process_environment(&input, &adapter));
    let identity = DriverIdentity::new(flavor.driver_kind, &input);
    let effective_config = PiSettings {
        enabled: input.enabled,
        binary_path: ortres_paths::expand_home_path(&input.config.binary_path, &adapter.home),
        ..input.config.clone()
    };
    let resolve_maintenance = maintenance_resolution(
        &flavor,
        Arc::clone(&services.maintenance),
        effective_config.binary_path.clone(),
        Arc::clone(&environment),
    );
    let orchestration_adapter = create_pi_adapter_v2(&flavor, &input, &adapter);
    let gateway_source = make_pi_gateway_source(
        &input.instance_id,
        &adapter.adapter.host.provider_status_cache_dir,
        adapter.gateway_access.clone(),
    );
    let resolve_spawn = Arc::clone(&adapter.adapter.resolve_spawn);
    let make_connection = make_discovery_connection(Arc::clone(&resolve_spawn));
    let spawn_and_collect = Arc::clone(&services.commands.spawn_and_collect);
    let text_generation = make_pi_text_generation(
        PiTextGenerationInput {
            deps: PiTextGenerationDeps {
                resolve_spawn,
                spawn_and_collect: Arc::clone(&spawn_and_collect),
                compatibility: Arc::clone(&compatibility),
                log_warning: Arc::clone(&log_warning),
            },
            settings: effective_config.clone(),
            environment: (*environment).clone(),
            gateway_source: Arc::clone(&gateway_source),
            flavor: flavor.clone(),
        },
        Arc::new(GitBranchNames),
    );
    let status = Arc::new(CheckPiProviderStatusInput {
        spawn_and_collect,
        make_connection: Arc::clone(&make_connection),
        gateway_source,
        compatibility,
        now_iso: Arc::clone(&services.now_iso),
        text_generation_timeout: PI_TEXT_GENERATION_DISCOVERY_TIMEOUT,
        log_warning,
    });
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            resolve_maintenance,
            initial: into_map(build_initial_pi_provider_snapshot(
                &effective_config,
                &flavor,
                &(services.now_iso)(),
            )),
            check: {
                let settings = Arc::new(effective_config.clone());
                let environment = Arc::clone(&environment);
                let flavor = Arc::new(flavor.clone());
                Arc::new(move || {
                    let (status, settings) = (Arc::clone(&status), Arc::clone(&settings));
                    let (environment, flavor) = (Arc::clone(&environment), Arc::clone(&flavor));
                    let probe_cwd = probe_cwd.clone();
                    async move {
                        // A probe folder that cannot be made shows as the failed probe.
                        let _ = tokio::fs::create_dir_all(&probe_cwd).await;
                        into_map(
                            check_pi_provider_status(
                                &status,
                                &settings,
                                &environment,
                                Some(&probe_cwd),
                                &flavor,
                            )
                            .await,
                        )
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: true,
        },
        &services,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: flavor.driver_kind.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: format!("Failed to build {} snapshot.", flavor.display_name),
        cause: Some(cause),
    })?;

    let workspace = Arc::new(Workspace {
        snapshot: Arc::clone(&snapshot),
        make_connection,
        settings: effective_config,
        environment,
        flavor: flavor.clone(),
        instance_id: input.instance_id.clone(),
    });
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: flavor.driver_kind.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            let (workspace, cwd) = (Arc::clone(&workspace), cwd.to_owned());
            async move { workspace.read(cwd).await }.boxed()
        })),
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter,
        text_generation: Arc::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

fn usage_reader(flavor: &PiFlavor) -> PiUsageReader {
    if flavor.usage_provider == UsageProviderKind::Pi {
        pi_usage_reader()
    } else {
        make_pi_usage_reader(flavor.usage_provider, flavor.default_agent_dir_segments)
    }
}

/// `createPiDriver`.
pub fn create_pi_driver(flavor: PiFlavor, env: PiDriverEnv) -> ProviderDriver<PiSettings> {
    let usage: Box<dyn Any + Send + Sync> = Box::new(usage_reader(&flavor));
    ProviderDriver::new(
        flavor.driver_kind.to_owned(),
        ProviderDriverMetadata {
            display_name: flavor.display_name.to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(PiSettings::default()),
        Box::new(PiSettings::default),
        Box::new(move |input| {
            let (flavor, env) = (flavor.clone(), env.clone());
            async move { Ok(create_pi_provider_instance(flavor, input, env).await?.0) }.boxed()
        }),
        Some(usage),
    )
}

/// `PiDriver`.
pub fn pi_driver(env: PiDriverEnv) -> ProviderDriver<PiSettings> {
    create_pi_driver(PI_FLAVOR, env)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_driver_tests.rs"]
mod driver_ts_tests;

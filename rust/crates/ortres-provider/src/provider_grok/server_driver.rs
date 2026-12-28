#![allow(dead_code)]

//! Port of `packages/provider-grok/src/server/driver.ts`.

use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::server_acp_support::{GrokAcpLaunch, make_grok_acp_runtime};
use super::server_adapter::make_grok_acp_adapter_flavor::create_grok_adapter_v2;
use super::server_skills::discover_grok_skills;
use super::server_status::build_initial_grok_provider_snapshot;
use super::server_status::probe_grok_models::{
    GrokProbeTimeouts, GrokStatusServices, GrokStatusSettings, GrokWarningFn, InitializeGrok,
    check_grok_provider_status,
};
use super::server_text_generation::{
    GrokTextRuntime, GrokTextRuntimeInput, MakeGrokTextRuntime, PermissionHandler,
    SessionUpdateHandler, make_grok_text_generation,
};
use super::server_usage_limits::read_grok_account;
use super::settings::GrokSettings;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpPromptOptions, AcpRequestHandler, AcpRuntimeRef,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::{AcpCallback, AcpClientInfo};
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
    boxed_adapter,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput,
    DriverSnapshotServices, make_driver_snapshot_with, snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
    HomebrewKind, ResolvedMaintenance, Services, homebrew_ownership_from_command_path,
};
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::make_cached_provider_maintenance_resolution;
use crate::provider_core::server_maintenance_resolver::npm_prefix::{
    ProviderMaintenanceCapabilitiesResolver, resolve_homebrew_provider_maintenance,
    resolve_provider_maintenance_capabilities_effect,
};
use crate::provider_core::server_maintenance_resolver::parse_npm_pack_version::{
    MaintenanceOwner, resolve_mise_provider_maintenance,
};
use crate::provider_core::server_maintenance_resolver::{
    MakeCapabilitiesInput, ManualOnlyInput, MiseProviderTool, ProviderMaintenanceResolutionContext,
    is_nix_store_command_path, make_manual_only_provider_maintenance_capabilities,
    make_provider_maintenance_capabilities,
};
use crate::provider_core::server_managed_provider::RefreshOnInterval;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_core::server_text_generation_operations::{
    GitBranchNames, ProviderTextGeneration, from_runner,
};
use crate::server_acp_session_router::AcpError;

const DRIVER_KIND: &str = "grok";
/// npm latest matches the stable channel installed by grok update.
const GROK_NPM_PACKAGE: &str = "@xai-official/grok";

/// npm 12 blocks the postinstall that moves the new binary in, yet exits 0, so allow it by env.
/// Mise and Homebrew casks upgrade through their manager; `grok update` would install a second
/// copy, so a cask its brew cannot vouch for stays manual, as does a Nix store install.
struct Update;

impl ProviderMaintenanceCapabilitiesResolver for Update {
    fn resolve<'a>(
        &'a self,
        services: &'a Services,
        context: Option<ProviderMaintenanceResolutionContext>,
    ) -> Pin<Box<dyn Future<Output = ResolvedMaintenance> + Send + 'a>> {
        Box::pin(resolve_grok_maintenance(services, context))
    }
}

fn manual_only(install_path: Option<&str>) -> ResolvedMaintenance {
    ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
        ManualOnlyInput {
            provider: DRIVER_KIND.to_owned(),
            package_name: Some(GROK_NPM_PACKAGE.to_owned()),
            install_path: install_path.map(str::to_owned),
            has_lookup: false,
            manual_command: None,
        },
    ))
}

fn lower_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// `grok update` installs under `$GROK_HOME`, so a script install keeps its own home even if the
/// instance sets another: `<home>/bin/grok` links into `<home>/downloads`, or on Windows is a copy
/// beside it. Only an install script creates `downloads`, so a bare `bin/grok` elsewhere is not
/// one.
fn script_home(services: &Services, real_command_path: &str) -> Option<String> {
    let command = Path::new(real_command_path);
    let name = lower_file_name(command);
    let install_dir = command.parent()?;
    let home = install_dir.parent()?;
    let is_versioned = name
        .strip_prefix("grok-")
        .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()));
    let is_script_install = match lower_file_name(install_dir).as_str() {
        "downloads" => name.starts_with("grok-"),
        "bin" => {
            is_versioned
                || matches!(name.as_str(), "grok" | "grok.exe")
                    && services.exists(&home.join("downloads").to_string_lossy())
        }
        _ => false,
    };
    is_script_install.then(|| home.to_string_lossy().into_owned())
}

/// `resolveGrokMaintenance`.
async fn resolve_grok_maintenance(
    services: &Services,
    context: Option<ProviderMaintenanceResolutionContext>,
) -> ResolvedMaintenance {
    let Some(context) = context else {
        return manual_only(None);
    };
    let owner = MaintenanceOwner {
        provider: DRIVER_KIND,
        package_name: Some(GROK_NPM_PACKAGE),
    };
    let tool = MiseProviderTool {
        tool: "grok".to_owned(),
        upgrade: None,
    };
    if let Some(mise) =
        resolve_mise_provider_maintenance(services, &owner, Some(&tool), &context).await
    {
        return mise;
    }
    if [&context.resolved_command_path, &context.real_command_path]
        .into_iter()
        .any(|path| is_nix_store_command_path(path))
    {
        return manual_only(Some(&context.real_command_path));
    }
    // Only a cask is Grok's: a formula keg such as `node` holding an npm global is not.
    let homebrew = homebrew_ownership_from_command_path(&context.real_command_path)
        .filter(|homebrew| homebrew.kind == HomebrewKind::Cask);
    if let Some(homebrew) = homebrew {
        return resolve_homebrew_provider_maintenance(services, &owner, &homebrew, &context)
            .await
            .unwrap_or_else(|| manual_only(Some(&context.real_command_path)));
    }
    // An npx-launched server's npm_config_user_agent outranks Grok's `[cli] installer`, steering a
    // script install to npm. The runner extends the server's environment, so it must remove it.
    let user_agent = "npm_config_user_agent";
    let mut env = context.env;
    if let Some(home) = script_home(services, &context.real_command_path) {
        env.insert("GROK_HOME".to_owned(), home);
    }
    env.insert(
        "npm_config_allow_scripts".to_owned(),
        GROK_NPM_PACKAGE.to_owned(),
    );
    env.remove(user_agent);
    let mut resolved = ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
        MakeCapabilitiesInput {
            provider: DRIVER_KIND.to_owned(),
            package_name: Some(GROK_NPM_PACKAGE.to_owned()),
            update_executable: Some(context.resolved_command_path),
            update_args: vec!["update".to_owned()],
            update_lock_key: Some("grok".to_owned()),
            update_command: None,
            platform: Some(context.platform),
            env: Some(env),
            latest_version: None,
            has_lookup: false,
        },
    ));
    if let Some(update) = &mut resolved.capabilities.update {
        update.unset_env.push(user_agent.to_owned());
    }
    resolved
}

/// `GrokDriverEnv`.
#[derive(Clone)]
pub struct GrokDriverEnv {
    pub adapter: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
    /// `ProviderContinuationRequests.offer`.
    pub continuation_requests: AcpCallback<ProviderContinuationRequest>,
    /// `Effect.logWarning` of the status check.
    pub log_warning: GrokWarningFn,
}

/// A runtime of `makeGrokAcpRuntime` in its own `Effect.scoped`: dropping it ends the process.
struct ScopedGrokRuntime(AcpRuntimeRef);

impl Drop for ScopedGrokRuntime {
    fn drop(&mut self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(self.0.dispose());
        }
    }
}

/// `makeGrokAcpRuntime`, bound to the instance's settings.
#[derive(Clone)]
struct GrokLauncher {
    services: AcpDriverServices,
    binary_path: String,
}

impl GrokLauncher {
    fn launch(
        &self,
        environment: HashMap<String, String>,
        cwd: &str,
        client: (&str, &str),
        runtime_mode: Option<&str>,
    ) -> BoxFuture<'static, Result<ScopedGrokRuntime, AcpError>> {
        let launch = GrokAcpLaunch {
            binary_path: &self.binary_path,
            environment,
            cwd,
            runtime_mode,
            platform: &self.services.platform,
        };
        let client_info = AcpClientInfo {
            name: client.0.to_owned(),
            title: None,
            version: client.1.to_owned(),
        };
        let runtime = make_grok_acp_runtime(&self.services.session_runtime, launch, |spawn| {
            AcpSessionRuntimeOptions::new(spawn, client_info)
        });
        async move { Ok(ScopedGrokRuntime(runtime.await?)) }.boxed()
    }
}

struct GrokTextAcpRuntime {
    scope: ScopedGrokRuntime,
    /// Handlers to register before the session starts.
    registrations: Vec<BoxFuture<'static, ()>>,
}

impl GrokTextRuntime for GrokTextAcpRuntime {
    fn handle_request_permission(&mut self, handler: PermissionHandler) {
        let handler: AcpRequestHandler =
            Arc::new(move |request, _| std::future::ready(Ok(handler(&request))).boxed());
        self.registrations
            .push(self.scope.0.handle_request_permission(handler));
    }

    fn handle_session_update(&mut self, handler: SessionUpdateHandler) {
        let handler: AcpNotificationHandler = Arc::new(move |notification| {
            handler(&notification);
            std::future::ready(Ok(())).boxed()
        });
        self.registrations
            .push(self.scope.0.handle_session_update(handler));
    }

    fn start(&mut self) -> BoxFuture<'_, Result<Value, String>> {
        async move {
            for registration in self.registrations.drain(..) {
                registration.await;
            }
            let started = self.scope.0.start().await;
            started
                .map(|started| started.session_setup_result)
                .map_err(|error| error.error_message)
        }
        .boxed()
    }

    fn set_session_model<'a>(
        &'a mut self,
        model_id: &'a str,
        meta: Option<Value>,
    ) -> BoxFuture<'a, Result<(), String>> {
        let written = self.scope.0.set_session_model(model_id, meta);
        async move {
            written
                .await
                .map(|_| ())
                .map_err(|error| error.error_message)
        }
        .boxed()
    }

    fn prompt(&mut self, payload: Value) -> BoxFuture<'_, Result<Value, String>> {
        let answer = self.scope.0.prompt(payload, AcpPromptOptions::default());
        async move { answer.await.map_err(|error| error.error_message) }.boxed()
    }
}

/// `makeGrokTextGeneration(effectiveConfig, processEnv)`.
fn text_generation(
    launcher: GrokLauncher,
    environment: Arc<HashMap<String, String>>,
) -> ProviderTextGeneration {
    let make_runtime: MakeGrokTextRuntime = Arc::new(move |input: GrokTextRuntimeInput| {
        let launched = launcher.launch(
            (*environment).clone(),
            &input.cwd,
            (input.client_name, input.client_version),
            Some(input.runtime_mode),
        );
        async move {
            let scope = launched.await.map_err(|error| error.error_message)?;
            Ok(Box::new(GrokTextAcpRuntime {
                scope,
                registrations: Vec::new(),
            }) as Box<dyn GrokTextRuntime>)
        }
        .boxed()
    });
    from_runner(
        make_grok_text_generation(make_runtime),
        Arc::new(GitBranchNames),
    )
}

/// The `acp.initialize()` of the status check, in the server's own folder.
fn initialize_probe(launcher: GrokLauncher) -> InitializeGrok {
    Arc::new(move |environment| {
        let cwd = std::env::current_dir()
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .unwrap_or_default();
        let client = ("t3-code-provider-probe", "0.0.0");
        let launched = launcher.launch(environment, &cwd, client, None);
        Box::pin(async move {
            let scope = launched.await.map_err(|error| error.error_message)?;
            let initialized = scope.0.initialize().await;
            initialized.map_err(|error| error.error_message)
        })
    })
}

fn into_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `checkProvider` before `stampIdentity`.
async fn check_grok_provider(
    services: &GrokStatusServices,
    settings: &GrokStatusSettings,
    environment: &HashMap<String, String>,
    cwd: &str,
    checked_at: &str,
) -> Map<String, Value> {
    let mut snapshot =
        check_grok_provider_status(services, settings, environment, Some(cwd), checked_at).await;
    if settings.enabled
        && snapshot["installed"] == true
        && snapshot["auth"]["status"] == "authenticated"
    {
        let (email, usage_limits) = read_grok_account(environment).await;
        if let Some(email) = email.filter(|email| !email.is_empty()) {
            snapshot["auth"]["email"] = json!(email);
        }
        snapshot["usageLimits"] = json!(usage_limits);
    }
    into_map(snapshot)
}

/// `GrokDriver.create`, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_grok_provider_instance(
    input: ProviderDriverCreateInput<GrokSettings>,
    env: GrokDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<GrokSettings>), ProviderDriverError> {
    let process_env = Arc::new(env.adapter.merge_environment(&input.environment));
    let identity = DriverIdentity::new(DRIVER_KIND, &input);
    let effective_config = GrokSettings {
        enabled: input.enabled,
        ..input.config.clone()
    };
    let binary_path = effective_config.binary_path.clone();
    let spawn_and_collect = Arc::clone(&env.snapshot.commands.spawn_and_collect);
    let launcher = GrokLauncher {
        services: env.adapter.clone(),
        binary_path: binary_path.clone(),
    };

    let resolve_maintenance = {
        let services = Arc::clone(&env.snapshot.maintenance);
        let (binary_path, process_env) = (binary_path.clone(), Arc::clone(&process_env));
        make_cached_provider_maintenance_resolution(move || {
            let services = Arc::clone(&services);
            let (binary_path, env) = (binary_path.clone(), (*process_env).clone());
            Box::pin(async move {
                resolve_provider_maintenance_capabilities_effect(
                    &services,
                    &Update,
                    Some(&binary_path),
                    Some(env),
                )
                .await
            })
        })
    };
    let orchestration_adapter = create_grok_adapter_v2(
        &input,
        &env.adapter,
        Arc::clone(&env.continuation_requests),
        Arc::clone(&spawn_and_collect),
    )
    .await;
    let text_generation = text_generation(launcher.clone(), Arc::clone(&process_env));

    let custom_models = Value::from(effective_config.custom_models.clone());
    let status_services = Arc::new(GrokStatusServices {
        log_warning: Some(Arc::clone(&env.log_warning)),
        spawn_and_collect: Arc::clone(&spawn_and_collect),
        initialize: initialize_probe(launcher),
        timeouts: GrokProbeTimeouts::default(),
    });
    let status_settings = Arc::new(GrokStatusSettings {
        enabled: effective_config.enabled,
        binary_path: binary_path.clone(),
        custom_models: custom_models.clone(),
    });
    let snapshot = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            resolve_maintenance,
            initial: into_map(build_initial_grok_provider_snapshot(
                effective_config.enabled,
                &custom_models,
                &(env.snapshot.now_iso)(),
            )),
            check: {
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                let process_env = Arc::clone(&process_env);
                let cwd = env.adapter.adapter.paths.cwd.clone();
                Arc::new(move || {
                    let (services, settings) =
                        (Arc::clone(&status_services), Arc::clone(&status_settings));
                    let (process_env, cwd) = (Arc::clone(&process_env), cwd.clone());
                    let checked_at = now_iso();
                    async move {
                        check_grok_provider(&services, &settings, &process_env, &cwd, &checked_at)
                            .await
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: true,
        },
        DriverSnapshotHooks {
            // Each check starts the Grok CLI four times. A ready instance is rechecked on refresh
            // or a settings change; only an unhealthy one keeps polling until it recovers.
            refresh_on_interval: RefreshOnInterval::When(Arc::new(|snapshot| {
                json!(snapshot.status) != "ready"
            })),
            ..DriverSnapshotHooks::default()
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: DRIVER_KIND.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build Grok snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    let enabled = effective_config.enabled;
    let machine_snapshot = Arc::clone(&snapshot);
    let instance_id = input.instance_id.clone();
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            let (snapshot, process_env) = (Arc::clone(&machine_snapshot), Arc::clone(&process_env));
            let (spawn, binary_path) = (Arc::clone(&spawn_and_collect), binary_path.clone());
            let (cwd, instance_id) = (cwd.to_owned(), instance_id.clone());
            async move {
                let mut machine_snapshot = snapshot_json(&snapshot).await;
                if enabled {
                    let skills =
                        discover_grok_skills(&spawn, &binary_path, &process_env, Some(&cwd))
                            .await
                            .map_err(|error| ProviderDriverError {
                                driver: DRIVER_KIND.to_owned(),
                                instance_id,
                                detail: format!("Failed to discover Grok skills for '{cwd}'"),
                                cause: Some(error.to_string()),
                            })?;
                    machine_snapshot["skills"] = json!(skills);
                }
                Ok(machine_snapshot)
            }
            .boxed()
        })),
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: boxed_adapter(orchestration_adapter),
        text_generation: Box::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

/// `GrokDriver`; `grok_usage_reader` is `grokUsageReader` of `usage.ts`.
pub fn grok_driver(
    env: GrokDriverEnv,
    grok_usage_reader: Box<dyn Any + Send + Sync>,
) -> ProviderDriver<GrokSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "Grok".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(GrokSettings::default()),
        Box::new(GrokSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_grok_provider_instance(input, env).await?.0) }.boxed()
        }),
        Some(grok_usage_reader),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "driver_tests.rs"]
mod driver_tests;

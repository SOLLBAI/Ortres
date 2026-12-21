#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/driver.ts` (278 lines).
//! Slice 4 of #1432 (C8). Composition only: the Pi driver wires the flavor,
//! settings, gateway source, text generation, usage reader, orchestration
//! adapter, status checks, and managed snapshot. The adapter (4666-line
//! `adapter.ts`), status (`status.ts`), text generation, and usage ports
//! are later slices, so they are injected slices here — never stubs.
//! Merged helpers reused: `default_provider_continuation_identity`,
//! `merge_provider_instance_environment`, `ProviderDriverError`, and the
//! slice-2 `make_pi_gateway_source`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
    ProviderWorkspaceSnapshot, default_provider_continuation_identity,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_inference_gateway::InferenceGatewayAccess;
use crate::provider_core::server_instance_environment::{
    ProviderInstanceEnvironmentVariable, merge_provider_instance_environment,
};
use crate::provider_pi::server_flavor::{PI_FLAVOR, PiFlavor};
use crate::provider_pi::settings::PiSettings;
use crate::server_gateway::PiGatewaySourceTrait;
use crate::usage_record::UsageProviderKind;

#[allow(clippy::type_complexity)]
type CreateBox = Box<
    dyn Fn(
            ProviderDriverCreateInput<PiSettings>,
        ) -> BoxFuture<'static, Result<ProviderInstance, ProviderDriverError>>
        + Send
        + Sync,
>;

/// `PiDriverEnv` (lines 46–53): the Effect service union, as named slices.
pub type PiDriverEnv = ();

/// Snapshot draft stamped by `withInstanceIdentity` (lines 55–70): the
/// generated `ServerProvider` contract is not available to this crate, so the
/// draft stays a JSON value and stamping mirrors the TS spread exactly.
pub fn with_instance_identity(
    driver_kind: &str,
    instance_id: &str,
    display_name: Option<&str>,
    accent_color: Option<&str>,
    continuation_group_key: &str,
    snapshot: &Value,
) -> Value {
    let mut stamped = snapshot.clone();
    if let Value::Object(map) = &mut stamped {
        map.insert("instanceId".to_string(), json!(instance_id));
        map.insert("driver".to_string(), json!(driver_kind));
        if let Some(display_name) = display_name
            && !display_name.is_empty()
        {
            map.insert("displayName".to_string(), json!(display_name));
        }
        if let Some(accent_color) = accent_color
            && !accent_color.is_empty()
        {
            map.insert("accentColor".to_string(), json!(accent_color));
        }
        map.insert(
            "continuation".to_string(),
            json!({ "groupKey": continuation_group_key }),
        );
    }
    stamped
}

/// Adapter-driver slice (`createPiAdapterV2Driver(...).create(...)`).
pub type CreateAdapterFn = Arc<
    dyn Fn(
            ProviderDriverCreateInput<PiSettings>,
        ) -> Pin<
            Box<dyn Future<Output = Result<Box<dyn std::any::Any + Send + Sync>, String>> + Send>,
        > + Send
        + Sync,
>;

/// Text-generation slice (`makePiTextGeneration`).
pub type MakeTextGenerationFn = Arc<
    dyn Fn(
            PiSettings,
            HashMap<String, String>,
            Arc<dyn PiGatewaySourceTrait>,
            PiFlavor,
        ) -> Pin<
            Box<dyn Future<Output = Result<Box<dyn std::any::Any + Send + Sync>, String>> + Send>,
        > + Send
        + Sync,
>;

/// Status-check slice (`checkPiProviderStatus`).
pub type CheckStatusFn = Arc<
    dyn Fn(
            PiSettings,
            HashMap<String, String>,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

/// Initial-snapshot slice (`buildInitialPiProviderSnapshot`).
pub type BuildInitialSnapshotFn = Arc<dyn Fn(PiSettings, PiFlavor) -> Value + Send + Sync>;

/// Enrich-snapshot slice (`enrichPiSnapshot`).
pub type EnrichSnapshotFn = Arc<
    dyn Fn(Value, bool) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

/// Workspace-discovery slice (`discoverPiCommandsForCwd`).
pub type DiscoverCommandsFn = Arc<
    dyn Fn(
            PiSettings,
            HashMap<String, String>,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

/// Managed-provider snapshot slice (`makeManagedServerProvider` output):
/// initial value plus refresh/get behaviour, as opaque JSON + futures.
#[derive(Clone)]
pub struct PiManagedSnapshot {
    pub initial: Value,
    pub get_snapshot: Arc<dyn Fn() -> BoxFuture<'static, Value> + Send + Sync>,
    pub refresh: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

/// Managed-provider builder slice (`makeManagedServerProvider`).
pub type MakeManagedSnapshotFn = Arc<
    dyn Fn(
            PiSettings,
            Value,
            CheckStatusFn,
            EnrichSnapshotFn,
            bool,
        ) -> Pin<Box<dyn Future<Output = Result<PiManagedSnapshot, String>> + Send>>
        + Send
        + Sync,
>;

/// Usage-reader slice (`piUsageReader` / `makePiUsageReader`).
pub type MakeUsageReaderFn =
    Arc<dyn Fn(PiFlavor) -> Box<dyn std::any::Any + Send + Sync> + Send + Sync>;

/// Maintenance resolver (`makePackageManagedProviderMaintenanceResolver` +
/// `makeCachedProviderMaintenanceResolution`): returns capabilities JSON.
pub type ResolveMaintenanceFn = Arc<
    dyn Fn(String, HashMap<String, String>) -> Pin<Box<dyn Future<Output = Value> + Send>>
        + Send
        + Sync,
>;

/// Snapshot-settings slice (`makeProviderSnapshotSettingsSource`).
#[derive(Clone, Default)]
pub struct PiSnapshotSettings {
    pub have_settings_changed: bool,
    pub enable_provider_update_checks: bool,
}

/// `createPiDriver` options (lines 72–76) plus the injected later-slice ports.
pub struct CreatePiDriverInput {
    pub flavor: PiFlavor,
    pub create_adapter: CreateAdapterFn,
    pub make_text_generation: MakeTextGenerationFn,
    pub check_status: CheckStatusFn,
    pub build_initial_snapshot: BuildInitialSnapshotFn,
    pub enrich_snapshot: EnrichSnapshotFn,
    pub discover_commands: DiscoverCommandsFn,
    pub make_managed_snapshot: MakeManagedSnapshotFn,
    pub make_usage_reader: MakeUsageReaderFn,
    pub resolve_maintenance: ResolveMaintenanceFn,
    pub make_snapshot_settings: Arc<dyn Fn(PiSettings) -> PiSnapshotSettings + Send + Sync>,
    pub gateway_access: Option<InferenceGatewayAccess>,
    pub provider_status_cache_dir: String,
    pub host_cwd: String,
    pub base_env: HashMap<String, String>,
    pub platform: String,
    pub home: String,
}

fn driver_error(
    driver_kind: &str,
    instance_id: &str,
    detail: String,
    cause: String,
) -> ProviderDriverError {
    ProviderDriverError {
        driver: driver_kind.to_string(),
        instance_id: instance_id.to_string(),
        detail,
        cause: Some(cause),
    }
}

/// `createPiDriver` (lines 72–272).
pub fn create_pi_driver(input: CreatePiDriverInput) -> ProviderDriver<PiSettings> {
    let flavor = input.flavor.clone();
    let driver_kind = flavor.driver_kind.to_string();
    let display_name = flavor.display_name.to_string();
    let usage = (input.make_usage_reader)(flavor.clone());
    let driver_kind_for_create = driver_kind.clone();
    let display_name_for_create = display_name.clone();

    let create_adapter = Arc::clone(&input.create_adapter);
    let make_text_generation = Arc::clone(&input.make_text_generation);
    let check_status = Arc::clone(&input.check_status);
    let build_initial_snapshot = Arc::clone(&input.build_initial_snapshot);
    let enrich_snapshot = Arc::clone(&input.enrich_snapshot);
    let discover_commands = Arc::clone(&input.discover_commands);
    let make_managed_snapshot = Arc::clone(&input.make_managed_snapshot);
    let resolve_maintenance = Arc::clone(&input.resolve_maintenance);
    let make_snapshot_settings = Arc::clone(&input.make_snapshot_settings);
    let gateway_access = input.gateway_access.clone();
    let provider_status_cache_dir = input.provider_status_cache_dir.clone();
    let host_cwd = input.host_cwd.clone();
    let base_env = input.base_env.clone();
    let platform = input.platform.clone();
    let home = input.home.clone();

    let create: CreateBox = Box::new(move |create_input| {
        let create_adapter = Arc::clone(&create_adapter);
        let make_text_generation = Arc::clone(&make_text_generation);
        let check_status = Arc::clone(&check_status);
        let build_initial_snapshot = Arc::clone(&build_initial_snapshot);
        let enrich_snapshot = Arc::clone(&enrich_snapshot);
        let discover_commands = Arc::clone(&discover_commands);
        let make_managed_snapshot = Arc::clone(&make_managed_snapshot);
        let resolve_maintenance = Arc::clone(&resolve_maintenance);
        let make_snapshot_settings = Arc::clone(&make_snapshot_settings);
        let gateway_access = gateway_access.clone();
        let provider_status_cache_dir = provider_status_cache_dir.clone();
        let host_cwd = host_cwd.clone();
        let base_env = base_env.clone();
        let platform = platform.clone();
        let home = home.clone();
        let flavor = flavor.clone();
        let driver_kind = driver_kind_for_create.clone();
        let display_name = display_name_for_create.clone();
        Box::pin(async move {
            let instance_id = create_input.instance_id.clone();
            let display_name_opt = create_input.display_name.clone();
            let accent_color_opt = create_input.accent_color.clone();
            // Pi/OMP runs extensions' session_start in its cwd; the server's cwd is $HOME on packaged desktop.
            let probe_cwd = format!(
                "{}/{}",
                provider_status_cache_dir.trim_end_matches('/'),
                flavor.probe_dir_name
            );
            let _ = &host_cwd;
            let process_env = {
                // `ProviderDriverCreateInput.environment` is JSON at this layer;
                // decode name/value/sensitive entries into the typed merge input.
                let typed_environment: Vec<ProviderInstanceEnvironmentVariable> = create_input
                    .environment
                    .iter()
                    .filter_map(|entry| {
                        let name = entry.get("name")?.as_str()?;
                        Some(ProviderInstanceEnvironmentVariable {
                            name: name.to_string(),
                            value: entry
                                .get("value")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            sensitive: entry
                                .get("sensitive")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        })
                    })
                    .collect();
                let mut env = merge_provider_instance_environment(
                    Some(&typed_environment),
                    &base_env,
                    &home,
                    &platform,
                );
                env.insert("DO_NOT_TRACK".to_string(), "1".to_string());
                env
            };
            let continuation_identity =
                default_provider_continuation_identity(&driver_kind, &instance_id);
            let continuation_group_key = continuation_identity.continuation_key.clone();
            let enabled = create_input.enabled;
            let mut effective_config = create_input.config.clone();
            effective_config.enabled = enabled;

            let _maintenance =
                (resolve_maintenance)(effective_config.binary_path.clone(), process_env.clone())
                    .await;

            let orchestration_adapter =
                create_adapter(create_input.clone())
                    .await
                    .map_err(|cause| {
                        driver_error(
                            &driver_kind,
                            &instance_id,
                            format!("Failed to build {display_name} orchestration adapter."),
                            cause,
                        )
                    })?;

            let gateway_source = crate::server_gateway::make_pi_gateway_source(
                &instance_id,
                &provider_status_cache_dir,
                gateway_access.clone(),
            );
            let text_generation = make_text_generation(
                effective_config.clone(),
                process_env.clone(),
                Arc::clone(&gateway_source),
                flavor.clone(),
            )
            .await
            .map_err(|cause| {
                driver_error(
                    &driver_kind,
                    &instance_id,
                    format!("Failed to build {display_name} text generation."),
                    cause,
                )
            })?;

            let stamp = {
                let driver_kind = driver_kind.clone();
                let instance_id = instance_id.clone();
                let display_name_opt = display_name_opt.clone();
                let accent_color_opt = accent_color_opt.clone();
                let continuation_group_key = continuation_group_key.clone();
                move |snapshot: &Value| {
                    with_instance_identity(
                        &driver_kind,
                        &instance_id,
                        display_name_opt.as_deref(),
                        accent_color_opt.as_deref(),
                        &continuation_group_key,
                        snapshot,
                    )
                }
            };

            let initial_draft = build_initial_snapshot(effective_config.clone(), flavor.clone());
            let initial = stamp(&initial_draft);

            let check_status_for_snapshot = Arc::clone(&check_status);
            let probe_cwd_for_check = probe_cwd.clone();
            let process_env_check = process_env.clone();
            let effective_check = effective_config.clone();
            let check_provider: CheckStatusFn = Arc::new(move |_settings, _env, _cwd| {
                let check_status_for_snapshot = Arc::clone(&check_status_for_snapshot);
                let probe_cwd_for_check = probe_cwd_for_check.clone();
                let process_env_check = process_env_check.clone();
                let effective_check = effective_check.clone();
                Box::pin(async move {
                    let _ = std::fs::create_dir_all(&probe_cwd_for_check);
                    check_status_for_snapshot(
                        effective_check,
                        process_env_check,
                        probe_cwd_for_check,
                    )
                    .await
                })
            });

            let snapshot_settings = make_snapshot_settings(effective_config.clone());
            let enrich_for_snapshot = Arc::clone(&enrich_snapshot);
            let enable_updates = snapshot_settings.enable_provider_update_checks;
            let enrich: EnrichSnapshotFn = Arc::new(move |snapshot, _enabled| {
                let enrich_for_snapshot = Arc::clone(&enrich_for_snapshot);
                Box::pin(async move { enrich_for_snapshot(snapshot, enable_updates).await })
            });

            let managed = make_managed_snapshot(
                effective_config.clone(),
                initial.clone(),
                check_provider,
                enrich,
                snapshot_settings.have_settings_changed,
            )
            .await
            .map_err(|cause| {
                driver_error(
                    &driver_kind,
                    &instance_id,
                    format!("Failed to build {display_name} snapshot."),
                    cause,
                )
            })?;

            let snapshot_value = (managed.get_snapshot)().await;
            let _ = &effective_config;

            let snapshot_for_cwd = {
                let discover_commands = Arc::clone(&discover_commands);
                let effective_config = effective_config.clone();
                let process_env = process_env.clone();
                let enabled = effective_config.enabled;
                let get_snapshot = Arc::clone(&managed.get_snapshot);
                let driver_kind = driver_kind.clone();
                let instance_id = instance_id.clone();
                let display_name = display_name.clone();
                move |workspace_cwd: &str| -> BoxFuture<
                    'static,
                    Result<ProviderWorkspaceSnapshot, ProviderDriverError>,
                > {
                    let discover_commands = Arc::clone(&discover_commands);
                    let effective_config = effective_config.clone();
                    let process_env = process_env.clone();
                    let get_snapshot = Arc::clone(&get_snapshot);
                    let driver_kind = driver_kind.clone();
                    let instance_id = instance_id.clone();
                    let display_name = display_name.clone();
                    let workspace_cwd = workspace_cwd.to_string();
                    Box::pin(async move {
                        if !enabled {
                            return Ok(get_snapshot().await);
                        }
                        let machine_snapshot = get_snapshot().await;
                        let commands =
                            discover_commands(effective_config, process_env, workspace_cwd)
                                .await
                                .map_err(|cause| {
                                    driver_error(
                                        &driver_kind,
                                        &instance_id,
                                        format!(
                                            "Failed to discover {display_name} workspace commands."
                                        ),
                                        cause,
                                    )
                                })?;
                        let mut merged = machine_snapshot.clone();
                        if let (Value::Object(base), Value::Object(extra)) =
                            (&mut merged, &commands)
                        {
                            for (key, value) in extra {
                                base.insert(key.clone(), value.clone());
                            }
                            base.insert("slashCommandsPending".to_string(), Value::Bool(false));
                        }
                        Ok(merged)
                    })
                }
            };

            Ok(ProviderInstance {
                instance_id: instance_id.clone(),
                driver_kind: driver_kind.clone(),
                continuation_identity,
                display_name: display_name_opt,
                accent_color: accent_color_opt,
                enabled,
                snapshot: snapshot_value,
                snapshot_for_cwd: Some(Box::new(snapshot_for_cwd)),
                workspace_rescans: None,
                refresh_models: None,
                invalidate_caches: None,
                after_update: None,
                consume_reset_credit: None,
                orchestration_adapter,
                text_generation,
                auth: None,
                acp_session_management: None,
            })
        })
    });

    ProviderDriver::new(
        driver_kind,
        ProviderDriverMetadata {
            display_name,
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!({
            "enabled": false,
            "binaryPath": "pi",
            "launchArgs": "",
            "toolProfile": "auto",
            "customModels": []
        }),
        Box::new(PiSettings::default),
        create,
        Some(usage),
    )
}

/// `PiDriver` (lines 274–278): the stock Pi-flavor driver.
pub fn pi_driver(input: CreatePiDriverInput) -> ProviderDriver<PiSettings> {
    create_pi_driver(input)
}

/// `PI_FLAVOR` re-export convenience for callers building the stock driver.
pub fn stock_pi_flavor() -> PiFlavor {
    PI_FLAVOR.clone()
}

/// `UsageProviderKind` passthrough for flavor routing (driver.ts lines 89–95).
pub fn usage_provider_for_flavor(flavor: &PiFlavor) -> UsageProviderKind {
    flavor.usage_provider
}

/// Environment-variable slice for instance env entries (driver test shape).
pub fn instance_env_var(name: &str, value: &str) -> ProviderInstanceEnvironmentVariable {
    ProviderInstanceEnvironmentVariable {
        name: name.to_string(),
        value: Some(value.to_string()),
        sensitive: false,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_core::server_driver::ProviderDriverCreateInput;
    use serde_json::json;

    fn flavor() -> PiFlavor {
        PI_FLAVOR.clone()
    }

    fn input_with_fakes() -> CreatePiDriverInput {
        let create_adapter: CreateAdapterFn = Arc::new(|input| {
            Box::pin(async move {
                Ok(Box::new(format!("adapter:{}", input.instance_id))
                    as Box<dyn std::any::Any + Send + Sync>)
            })
        });
        let make_text_generation: MakeTextGenerationFn =
            Arc::new(|_settings, _env, _gateway, _flavor| {
                Box::pin(async {
                    Ok(Box::new("text-generation") as Box<dyn std::any::Any + Send + Sync>)
                })
            });
        let check_status: CheckStatusFn = Arc::new(|_settings, _env, _cwd| {
            Box::pin(async {
                Ok(json!({
                    "instanceId": "unrecorded",
                    "skills": [{"name": "personal"}],
                    "slashCommands": [{"name": "compact"}],
                    "enabled": true,
                }))
            })
        });
        let build_initial_snapshot: BuildInitialSnapshotFn =
            Arc::new(|_settings, flavor| json!({"slug": "initial", "flavor": flavor.driver_kind}));
        let enrich_snapshot: EnrichSnapshotFn =
            Arc::new(|snapshot, _enabled| Box::pin(async move { Ok(snapshot) }));
        let discover_commands: DiscoverCommandsFn = Arc::new(|_settings, _env, cwd| {
            Box::pin(async move {
                if cwd == "/failed" {
                    return Err("commands unavailable".to_string());
                }
                let name = cwd.trim_start_matches('/');
                Ok(json!({
                    "skills": [
                        {"name": "personal"},
                        {"name": name},
                    ],
                    "slashCommands": [
                        {"name": "compact"},
                        {"name": format!("prompt-{name}")},
                    ],
                }))
            })
        });
        let make_managed_snapshot: MakeManagedSnapshotFn =
            Arc::new(|_settings, initial, check_status, _enrich, _changed| {
                Box::pin(async move {
                    let checked =
                        check_status(PiSettings::default(), HashMap::new(), "/probe".to_string())
                            .await
                            .unwrap_or(initial.clone());
                    let value = Arc::new(TokioMutex::new(checked));
                    let get_value = Arc::clone(&value);
                    Ok(PiManagedSnapshot {
                        initial,
                        get_snapshot: Arc::new(move || {
                            let get_value = Arc::clone(&get_value);
                            Box::pin(async move { get_value.lock().await.clone() })
                        }),
                        refresh: Arc::new(|| Box::pin(async {})),
                    })
                })
            });
        CreatePiDriverInput {
            flavor: flavor(),
            create_adapter,
            make_text_generation,
            check_status,
            build_initial_snapshot,
            enrich_snapshot,
            discover_commands,
            make_managed_snapshot,
            make_usage_reader: Arc::new(|flavor| {
                Box::new(format!("usage:{}", flavor.usage_provider.as_str()))
                    as Box<dyn std::any::Any + Send + Sync>
            }),
            resolve_maintenance: Arc::new(|_binary, _env| Box::pin(async { json!({}) })),
            make_snapshot_settings: Arc::new(|settings| PiSnapshotSettings {
                have_settings_changed: settings.enabled,
                enable_provider_update_checks: false,
            }),
            gateway_access: None,
            provider_status_cache_dir: "/machine".to_string(),
            host_cwd: "/machine".to_string(),
            base_env: HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]),
            platform: "linux".to_string(),
            home: "/home/test".to_string(),
        }
    }

    use tokio::sync::Mutex as TokioMutex;

    // TS: withInstanceIdentity stamping (driver.ts lines 55–70).
    #[test]
    fn stamps_instance_identity() {
        let snapshot = json!({"skills": [], "enabled": true});
        let stamped = with_instance_identity(
            "pi",
            "pi-workspace-test",
            Some("My Pi"),
            Some("#abcdef"),
            "pi:instance:pi-workspace-test",
            &snapshot,
        );
        assert_eq!(stamped["instanceId"], json!("pi-workspace-test"));
        assert_eq!(stamped["driver"], json!("pi"));
        assert_eq!(stamped["displayName"], json!("My Pi"));
        assert_eq!(stamped["accentColor"], json!("#abcdef"));
        assert_eq!(
            stamped["continuation"]["groupKey"],
            json!("pi:instance:pi-workspace-test")
        );
        // Blank display/accent are omitted, matching the TS spreads.
        let blank = with_instance_identity("pi", "id-1", Some(""), Some(""), "k", &snapshot);
        assert!(blank.get("displayName").is_none());
        assert!(blank.get("accentColor").is_none());
    }

    fn create_input(enabled: bool) -> ProviderDriverCreateInput<PiSettings> {
        ProviderDriverCreateInput {
            instance_id: "pi-workspace-test".to_string(),
            display_name: Some("My Pi".to_string()),
            accent_color: Some("#abcdef".to_string()),
            environment: vec![json!({
                "name": "PI_CODING_AGENT_DIR",
                "value": "/isolated-pi",
                "sensitive": false,
            })],
            enabled,
            config: PiSettings {
                binary_path: "custom-pi".to_string(),
                launch_args: "--approve --skill \"extra skill\"".to_string(),
                ..PiSettings::default()
            },
            inference_server_id: None,
        }
    }

    // TS: "keeps each workspace's skills and commands separate from the machine catalog"
    // (composition-level: snapshotForCwd merges machine snapshot + discovered commands).
    #[tokio::test]
    async fn workspace_discovery_merges_per_cwd() {
        let driver = create_pi_driver(input_with_fakes());
        assert_eq!(driver.driver_kind, "pi");
        assert_eq!(driver.metadata.display_name, "Pi");
        assert_eq!(driver.metadata.supports_multiple_instances, Some(true));
        let instance = (driver.create)(create_input(true)).await.expect("instance");
        assert_eq!(instance.instance_id, "pi-workspace-test");
        assert_eq!(instance.display_name.as_deref(), Some("My Pi"));
        assert_eq!(instance.accent_color.as_deref(), Some("#abcdef"));
        assert_eq!(
            instance.continuation_identity.continuation_key,
            "pi:instance:pi-workspace-test"
        );

        let snapshot_for_cwd = instance.snapshot_for_cwd.as_ref().expect("snapshotForCwd");
        let first = snapshot_for_cwd("/first").await.expect("first");
        assert_eq!(first["skills"][1]["name"], json!("first"));
        assert_eq!(first["slashCommands"][1]["name"], json!("prompt-first"));
        assert_eq!(first["slashCommandsPending"], json!(false));
        let second = snapshot_for_cwd("/second").await.expect("second");
        assert_eq!(second["skills"][1]["name"], json!("second"));
    }

    // TS: "does not run a disabled provider's workspace probe"
    #[tokio::test]
    async fn disabled_provider_skips_workspace_probe() {
        let driver = create_pi_driver(input_with_fakes());
        let instance = (driver.create)(create_input(false))
            .await
            .expect("instance");
        assert!(!instance.enabled);
        let snapshot_for_cwd = instance.snapshot_for_cwd.as_ref().expect("snapshotForCwd");
        let workspace = snapshot_for_cwd("/first").await.expect("workspace");
        // Disabled short-circuits to the machine snapshot without discovery.
        assert_eq!(workspace["skills"][0]["name"], json!("personal"));
    }

    // TS: "fails command discovery instead of returning an empty successful workspace catalog"
    #[tokio::test]
    async fn discovery_failure_is_a_driver_error() {
        let driver = create_pi_driver(input_with_fakes());
        let instance = (driver.create)(create_input(true)).await.expect("instance");
        let snapshot_for_cwd = instance.snapshot_for_cwd.as_ref().expect("snapshotForCwd");
        let error = snapshot_for_cwd("/failed")
            .await
            .expect_err("discovery error");
        assert_eq!(error.driver, "pi");
        assert_eq!(error.instance_id, "pi-workspace-test");
        assert!(
            error
                .detail
                .contains("Failed to discover Pi workspace commands.")
        );
    }

    #[test]
    fn stock_flavor_and_usage_routing() {
        assert_eq!(stock_pi_flavor().driver_kind, "pi");
        assert_eq!(usage_provider_for_flavor(&flavor()), UsageProviderKind::Pi);
    }
}

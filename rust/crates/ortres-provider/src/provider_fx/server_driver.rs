#![allow(dead_code)]

//! Port of `packages/provider-fx/src/server/driver.ts`.

use std::sync::Arc;

use futures::FutureExt;
use serde_json::{Value, json};

use super::server_acp_support::FX_DRIVER_KIND;
use super::server_adapter::{FxDefaultChoice, create_fx_adapter_v2};
use super::server_maintenance::{fetch_latest_fx_version, make_fx_maintenance};
use super::server_skills::discover_fx_skills;
use super::server_status::{
    build_initial_fx_provider_snapshot, check_fx_provider_status, read_fx_default_choice,
};
use super::settings::FxSettings;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, snapshot_json, unsupported_text_generation,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::make_cached_provider_maintenance_resolution;
use crate::provider_core::server_maintenance_resolver::npm_prefix::resolve_provider_maintenance_capabilities_effect;

/// `FxDriverEnv`.
#[derive(Clone)]
pub struct FxDriverEnv {
    pub adapter: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
}

/// `FxDriver.create`, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_fx_provider_instance(
    input: ProviderDriverCreateInput<FxSettings>,
    env: FxDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<FxSettings>), ProviderDriverError> {
    let process_env = Arc::new(env.adapter.merge_environment(&input.environment));
    let identity = DriverIdentity::new(FX_DRIVER_KIND, &input);
    let effective_config = FxSettings {
        enabled: input.enabled,
        binary_path: ortres_paths::expand_home_path(&input.config.binary_path, &env.adapter.home),
        ..input.config.clone()
    };

    let resolve_maintenance = {
        let client = Arc::clone(&env.snapshot.http_client);
        let resolver = Arc::new(make_fx_maintenance(
            Arc::new(move || Box::pin(fetch_latest_fx_version(Arc::clone(&client)))),
            env.snapshot.kernel_release.clone(),
        ));
        let services = Arc::clone(&env.snapshot.maintenance);
        let binary_path = effective_config.binary_path.clone();
        let process_env = Arc::clone(&process_env);
        make_cached_provider_maintenance_resolution(move || {
            let (resolver, services) = (Arc::clone(&resolver), Arc::clone(&services));
            let (binary_path, env) = (binary_path.clone(), (*process_env).clone());
            Box::pin(async move {
                resolve_provider_maintenance_capabilities_effect(
                    &services,
                    resolver.as_ref(),
                    Some(&binary_path),
                    Some(env),
                )
                .await
            })
        })
    };
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            resolve_maintenance,
            initial: build_initial_fx_provider_snapshot(
                &effective_config,
                &(env.snapshot.now_iso)(),
            ),
            check: {
                let commands = env.snapshot.commands.clone();
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                let settings = effective_config.clone();
                let process_env = Arc::clone(&process_env);
                Arc::new(move || {
                    let (commands, settings) = (commands.clone(), settings.clone());
                    let (process_env, checked_at) = (Arc::clone(&process_env), now_iso());
                    async move {
                        check_fx_provider_status(&commands, &settings, &process_env, &checked_at)
                            .await
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: true,
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: FX_DRIVER_KIND.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build the fx provider snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    let default_choice: FxDefaultChoice = {
        let commands = env.snapshot.commands.clone();
        let (settings, process_env) = (effective_config.clone(), Arc::clone(&process_env));
        Arc::new(move |cwd: String| {
            let (commands, settings) = (commands.clone(), settings.clone());
            let process_env = Arc::clone(&process_env);
            async move { read_fx_default_choice(&commands, &settings, &process_env, &cwd).await }
                .boxed()
        })
    };
    let enabled = effective_config.enabled;
    let input = ProviderDriverCreateInput {
        config: effective_config,
        ..input
    };
    let orchestration_adapter = create_fx_adapter_v2(&input, default_choice, &env.adapter).await;

    let machine_snapshot = Arc::clone(&snapshot);
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: FX_DRIVER_KIND.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            let (snapshot, process_env) = (Arc::clone(&machine_snapshot), Arc::clone(&process_env));
            let cwd = cwd.to_owned();
            async move {
                let mut machine_snapshot = snapshot_json(&snapshot).await;
                if enabled {
                    machine_snapshot["skills"] =
                        Value::from(discover_fx_skills(&cwd, &process_env));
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
        orchestration_adapter: Box::new(orchestration_adapter),
        // See `supportsTextGeneration` in `server_status`.
        text_generation: Box::new(unsupported_text_generation(
            "fx does not provide application text generation.",
        )),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

/// `FxDriver`.
pub fn fx_driver(env: FxDriverEnv) -> ProviderDriver<FxSettings> {
    ProviderDriver::new(
        FX_DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "fx".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(FxSettings::default()),
        Box::new(FxSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_fx_provider_instance(input, env).await?.0) }.boxed()
        }),
        None,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_acp::server_adapter::make_acp_adapter_v2::AcpAdapterV2;
    use crate::provider_core::server_driver_snapshot_test_support::{
        acp_services, create_input, joined, recorded, recording_spawner, snapshot_services,
    };
    use crate::provider_core::server_snapshot::ManagedServerProvider;

    // driver.test.ts:70 "probes a ~/ binary path from the home directory"
    #[tokio::test]
    async fn probes_a_home_relative_binary_path_from_the_home_directory() {
        let (spawn, launches) = recording_spawner(|launch| {
            if launch.args == ["--version"] {
                ("fx 0.0.13\n".to_owned(), 0)
            } else {
                (String::new(), 2)
            }
        });
        let config: FxSettings =
            serde_json::from_value(json!({ "binaryPath": "~/.local/bin/fx" })).unwrap();
        let env = FxDriverEnv {
            adapter: acp_services("/test-home"),
            snapshot: snapshot_services(spawn),
        };
        let (instance, snapshot) =
            create_fx_provider_instance(create_input("fx-home", config), env)
                .await
                .unwrap();
        let refreshed = json!(snapshot.refresh().await);
        let commands: BTreeSet<String> = recorded(&launches)
            .into_iter()
            .map(|launch| launch.command)
            .collect();
        assert_eq!(
            commands,
            BTreeSet::from([joined("/test-home", &[".local", "bin", "fx"])])
        );
        assert_eq!(refreshed["installed"], true);
        assert_eq!(refreshed["instanceId"], "fx-home");
        assert_eq!(
            refreshed["continuation"],
            json!({ "groupKey": "fx:instance:fx-home" })
        );
        assert!(instance.orchestration_adapter.is::<AcpAdapterV2>());

        let workspace = (instance.snapshot_for_cwd.unwrap())("/work").await.unwrap();
        assert_eq!(workspace["version"], "0.0.13");
        assert_eq!(workspace["skills"], json!([]));
    }

    #[tokio::test]
    async fn keeps_the_machine_snapshot_for_every_folder_while_disabled() {
        let (spawn, launches) = recording_spawner(|_| (String::new(), 0));
        let input = ProviderDriverCreateInput {
            enabled: false,
            ..create_input("fx", FxSettings::default())
        };
        let env = FxDriverEnv {
            adapter: acp_services("/test-home"),
            snapshot: snapshot_services(spawn),
        };
        let driver = fx_driver(env);
        let instance = (driver.create)(input).await.unwrap();
        assert_eq!(instance.snapshot["status"], "disabled");
        let workspace = (instance.snapshot_for_cwd.unwrap())("/work").await.unwrap();
        assert_eq!(workspace, instance.snapshot);
        assert_eq!(recorded(&launches), []);
    }
}

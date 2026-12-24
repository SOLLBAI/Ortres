#![allow(dead_code)]

//! Port of `packages/provider-kiro/src/server/driver.ts`.

use std::sync::Arc;

use futures::FutureExt;
use serde_json::json;

use super::server_adapter::apply_kiro_agent::create_kiro_adapter_v2;
use super::server_adapter::kiro_adapter::{KIRO_PROVIDER, KiroDefaultModel};
use super::server_status::{
    KiroProbeServices, build_initial_kiro_provider_snapshot, check_kiro_provider_status,
};
use super::settings::KiroSettings;
use crate::kiro_cli::kiro_default_model_id;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, manual_only_maintenance, snapshot_json, unsupported_text_generation,
};
use crate::provider_core::server_errors::ProviderDriverError;

/// `KiroDriverEnv`.
#[derive(Clone)]
pub struct KiroDriverEnv {
    pub adapter: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
    /// `HostProcess.WorkingDirectory`.
    pub working_directory: String,
}

/// `KiroDriver.create`, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_kiro_provider_instance(
    input: ProviderDriverCreateInput<KiroSettings>,
    env: KiroDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<KiroSettings>), ProviderDriverError> {
    let process_env = Arc::new(env.adapter.merge_environment(&input.environment));
    let identity = DriverIdentity::new(KIRO_PROVIDER, &input);
    let effective_config = KiroSettings {
        enabled: input.enabled,
        binary_path: ortres_paths::expand_home_path(&input.config.binary_path, &env.adapter.home),
        ..input.config.clone()
    };
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            // Kiro updates itself in the background (`kiro-cli update` reports only), so T3 offers
            // no one-click update.
            resolve_maintenance: manual_only_maintenance(KIRO_PROVIDER),
            initial: build_initial_kiro_provider_snapshot(
                &effective_config,
                &(env.snapshot.now_iso)(),
            ),
            check: {
                let services = KiroProbeServices {
                    commands: env.snapshot.commands.clone(),
                    session_runtime: Arc::clone(&env.adapter.session_runtime),
                    working_directory: env.working_directory.clone(),
                };
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                let settings = effective_config.clone();
                Arc::new(move || {
                    let (services, settings) = (services.clone(), settings.clone());
                    let (process_env, checked_at) = (Arc::clone(&process_env), now_iso());
                    async move {
                        check_kiro_provider_status(&services, &settings, &process_env, &checked_at)
                            .await
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: false,
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: KIRO_PROVIDER.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build Kiro snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    // "Kiro default" selects the default the snapshot read from Kiro's model list.
    let default_model: KiroDefaultModel = {
        let snapshot = Arc::clone(&snapshot);
        Arc::new(move || {
            let snapshot = Arc::clone(&snapshot);
            async move {
                let current = snapshot_json(&snapshot).await;
                kiro_default_model_id(current["models"].as_array().map_or(&[], Vec::as_slice))
            }
            .boxed()
        })
    };
    let input = ProviderDriverCreateInput {
        config: effective_config,
        ..input
    };
    let orchestration_adapter = create_kiro_adapter_v2(&input, default_model, &env.adapter).await;

    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: KIRO_PROVIDER.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Box::new(orchestration_adapter),
        text_generation: Box::new(unsupported_text_generation(
            "Kiro does not provide application text generation.",
        )),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

/// `KiroDriver`.
pub fn kiro_driver(env: KiroDriverEnv) -> ProviderDriver<KiroSettings> {
    ProviderDriver::new(
        KIRO_PROVIDER.to_owned(),
        ProviderDriverMetadata {
            display_name: "Kiro".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(KiroSettings::default()),
        Box::new(KiroSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_kiro_provider_instance(input, env).await?.0) }.boxed()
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

    // driver.test.ts:121 "probes a ~/ binary path from the home directory"
    #[tokio::test]
    async fn probes_a_home_relative_binary_path_from_the_home_directory() {
        let (spawn, launches) = recording_spawner(|launch| {
            if launch.args == ["--version"] {
                ("2.32.0\n".to_owned(), 0)
            } else {
                (String::new(), 2)
            }
        });
        let config: KiroSettings =
            serde_json::from_value(json!({ "binaryPath": "~/.local/bin/kiro-cli" })).unwrap();
        let env = KiroDriverEnv {
            adapter: acp_services("/test-home"),
            snapshot: snapshot_services(spawn),
            working_directory: "/server".to_owned(),
        };
        let (instance, snapshot) =
            create_kiro_provider_instance(create_input("kiro-home", config), env)
                .await
                .unwrap();
        let refreshed = json!(snapshot.refresh().await);
        let commands: BTreeSet<String> = recorded(&launches)
            .into_iter()
            .map(|launch| launch.command)
            .collect();
        assert_eq!(
            commands,
            BTreeSet::from([joined("/test-home", &[".local", "bin", "kiro-cli"])])
        );
        assert_eq!(refreshed["installed"], true);
        assert_eq!(refreshed["version"], "2.32.0");
        assert_eq!(refreshed["instanceId"], "kiro-home");
        assert!(instance.orchestration_adapter.is::<AcpAdapterV2>());
        assert!(instance.snapshot_for_cwd.is_none());
    }

    #[tokio::test]
    async fn creates_a_disabled_instance_without_launching_kiro() {
        let (spawn, launches) = recording_spawner(|_| (String::new(), 0));
        let driver = kiro_driver(KiroDriverEnv {
            adapter: acp_services("/test-home"),
            snapshot: snapshot_services(spawn),
            working_directory: "/server".to_owned(),
        });
        let instance = (driver.create)(ProviderDriverCreateInput {
            enabled: false,
            ..create_input("kiro", KiroSettings::default())
        })
        .await
        .unwrap();
        assert_eq!(instance.snapshot["status"], "disabled");
        assert_eq!(recorded(&launches), []);
    }
}

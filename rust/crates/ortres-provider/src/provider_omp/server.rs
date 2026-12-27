#![allow(dead_code)]

//! Port of `packages/provider-omp/src/server.ts`: the OMP flavor of the Pi provider.

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::settings::OmpSettings;
use crate::provider_core::server_adapter_driver::{ProviderAdapterDriver, decode_config};
use crate::provider_core::server_driver::ProviderDriver;
use crate::provider_pi::adapter_v2_driver::create_pi_adapter_v2_driver;
use crate::provider_pi::server_adapter::rpiv_decoded::PiAdapterV2DriverEnv;
use crate::provider_pi::server_flavor::PiFlavor;
use crate::provider_pi::settings::PiSettings;
use crate::server_driver::{PiDriverEnv, create_pi_driver};
use crate::usage_record::UsageProviderKind;

pub const OMP_PROVIDER: &str = "omp";

pub const OMP_FLAVOR: PiFlavor = PiFlavor {
    driver_kind: OMP_PROVIDER,
    display_name: "OMP",
    binary_name: "omp",
    npm_package_name: "@oh-my-pi/pi-coding-agent",
    mise_tool: None,
    probe_dir_name: "omp-status-probe",
    default_agent_dir_segments: &[".omp", "agent"],
    usage_provider: UsageProviderKind::Omp,
};

/// The `defaultConfig` of both OMP drivers.
pub static DEFAULT_OMP_SETTINGS: LazyLock<OmpSettings> = LazyLock::new(OmpSettings::default);

pub type OmpDriverEnv = PiDriverEnv;
pub type OmpAdapterV2DriverEnv = PiAdapterV2DriverEnv;

/// `OmpSettings`, decoded, as the type the Pi code takes: TypeScript types it so too.
pub fn decode_omp_settings(value: &Value) -> Result<PiSettings, String> {
    decode_config(&json!(decode_config::<OmpSettings>(value)?))
}

pub fn default_omp_config() -> PiSettings {
    PiSettings {
        binary_path: DEFAULT_OMP_SETTINGS.binary_path.clone(),
        ..PiSettings::default()
    }
}

/// `OmpAdapterV2Driver`.
pub fn omp_adapter_v2_driver(env: OmpAdapterV2DriverEnv) -> ProviderAdapterDriver<PiSettings> {
    create_pi_adapter_v2_driver(
        OMP_FLAVOR,
        Box::new(decode_omp_settings),
        Box::new(default_omp_config),
        env,
    )
}

/// `OmpDriver`.
pub fn omp_driver(env: OmpDriverEnv) -> ProviderDriver<PiSettings> {
    let mut driver = create_pi_driver(OMP_FLAVOR, env);
    driver.config_schema = json!(*DEFAULT_OMP_SETTINGS);
    driver.default_config = Box::new(default_omp_config);
    driver
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use pretty_assertions::assert_eq;
    use serde_json::from_value;

    use super::*;
    use crate::provider_core::server_driver::ProviderDriverCreateInput;
    use crate::provider_core::server_driver_snapshot_test_support::{
        recording_spawner, snapshot_services,
    };
    use crate::provider_pi::adapter_v2_driver::tests::{launch_of, recording_env};
    use crate::server_usage::PiUsageReader;

    #[tokio::test]
    async fn the_adapter_driver_starts_omp() {
        let folder = tempfile::tempdir().unwrap();
        let (env, launches) = recording_env(&folder.path().to_string_lossy());
        let driver = omp_adapter_v2_driver(env);
        assert_eq!(driver.driver_kind, "omp");
        assert_eq!(
            (driver.default_config)(),
            (driver.config_schema)(&json!({})).unwrap()
        );
        let (command, ..) = launch_of(&driver, &launches, &json!({ "binaryPath": " " })).await;
        assert_eq!(command, "omp");
        let config = json!({ "binaryPath": "/opt/omp", "launchArgs": "--approve" });
        let (command, args, _) = launch_of(&driver, &launches, &config).await;
        assert_eq!(command, "/opt/omp");
        assert!(args.iter().any(|arg| arg == "--approve"), "{args:?}");
    }

    #[tokio::test]
    async fn the_driver_creates_an_omp_instance() {
        let folder = tempfile::tempdir().unwrap();
        let (adapter, launches) = recording_env(&folder.path().to_string_lossy());
        let (spawn_and_collect, probes) = recording_spawner(|_| panic!("OMP was started"));
        let driver = omp_driver(PiDriverEnv {
            adapter,
            snapshot: snapshot_services(spawn_and_collect),
            compatibility: Arc::new(|_, _| None),
            log_warning: Arc::new(|_, _| {}),
        });
        assert_eq!(driver.driver_kind, "omp");
        assert_eq!(driver.metadata.display_name, "OMP");
        assert_eq!(driver.metadata.supports_multiple_instances, Some(true));
        assert_eq!(driver.config_schema["binaryPath"], "omp");
        let usage = driver.usage.as_ref().expect("usage");
        let usage = usage.downcast_ref::<PiUsageReader>().expect("reader");
        assert_eq!(usage.provider.as_str(), "omp");
        assert_eq!(usage.default_agent_dir_segments, [".omp", "agent"]);

        let config = (driver.default_config)();
        assert_eq!(config.binary_path, "omp");
        let instance = (driver.create)(ProviderDriverCreateInput {
            instance_id: "work".to_owned(),
            display_name: Some("My OMP".to_owned()),
            accent_color: None,
            environment: Vec::new(),
            enabled: false,
            config,
            inference_server_id: None,
        })
        .await
        .expect("instance");
        assert_eq!(instance.driver_kind, "omp");
        assert_eq!(instance.display_name.as_deref(), Some("My OMP"));
        assert_eq!(instance.snapshot["driver"], "omp");
        assert_eq!(instance.snapshot["enabled"], false);
        assert!(launches.lock().unwrap().is_empty());
        assert!(probes.lock().unwrap().is_empty());
    }

    #[test]
    fn hands_every_setting_to_the_pi_code() {
        let settings = json!({
            "enabled": true,
            "binaryPath": "/opt/omp",
            "launchArgs": "--approve",
            "toolProfile": "lean",
            "customModels": ["one", { "slug": "two", "name": "Two" }],
        });
        assert_eq!(json!(decode_omp_settings(&settings).unwrap()), settings);
        let without_slug = json!({ "customModels": [{ "name": "Two" }] });
        assert!(decode_omp_settings(&without_slug).is_err());
    }

    // server.test.ts:10
    #[test]
    fn runs_the_omp_binary_under_its_own_driver_kind() {
        assert_eq!(OMP_PROVIDER, "omp");
        assert_eq!(OMP_FLAVOR.driver_kind, "omp");
        assert_eq!(OMP_FLAVOR.binary_name, "omp");
        assert_eq!(OMP_FLAVOR.npm_package_name, "@oh-my-pi/pi-coding-agent");
        assert_eq!(OMP_FLAVOR.usage_provider.as_str(), "omp");
    }

    // server.test.ts:22
    #[test]
    fn defaults_to_disabled_with_the_automatic_tool_profile() {
        let settings: OmpSettings = from_value(json!({})).unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.tool_profile, "auto");
        assert_eq!(settings.custom_models, Vec::<Value>::new());
        assert_eq!(*DEFAULT_OMP_SETTINGS, settings);
    }
}

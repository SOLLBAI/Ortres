#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/adapter.ts` lines 4618–4666 (#2610): the driver
//! objects over [`create_pi_adapter_v2`].

use futures::FutureExt;

use super::server_adapter::rpiv_decoded::{PiAdapterV2DriverEnv, create_pi_adapter_v2};
use crate::provider_core::server_adapter_driver::{
    DecodeConfigFn, ProviderAdapterDriver, decode_config,
};
use crate::provider_pi::server_flavor::{PI_FLAVOR, PiFlavor};
use crate::provider_pi::settings::PiSettings;

/// `createPiAdapterV2Driver`. Its `create` has nothing that can fail, so it never gives
/// `Failed to create <name> adapter.`.
pub fn create_pi_adapter_v2_driver(
    flavor: PiFlavor,
    config_schema: DecodeConfigFn<PiSettings>,
    default_config: Box<dyn Fn() -> PiSettings + Send + Sync>,
    env: PiAdapterV2DriverEnv,
) -> ProviderAdapterDriver<PiSettings> {
    ProviderAdapterDriver {
        driver_kind: flavor.driver_kind.to_owned(),
        config_schema,
        default_config,
        create: Box::new(move |input| {
            let (flavor, env) = (flavor.clone(), env.clone());
            async move { Ok(create_pi_adapter_v2(&flavor, &input, &env)) }.boxed()
        }),
    }
}

/// `PiAdapterV2Driver`.
pub fn pi_adapter_v2_driver(env: PiAdapterV2DriverEnv) -> ProviderAdapterDriver<PiSettings> {
    create_pi_adapter_v2_driver(
        PI_FLAVOR,
        Box::new(decode_config::<PiSettings>),
        Box::new(PiSettings::default),
        env,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use ortres_shared::agent_scope::AgentScope;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;
    use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
    use crate::provider_core::server_driver::ProviderDriverCreateInput;
    use crate::provider_pi::server_adapter::fake_pi::{model_selection, runtime_policy};
    use crate::provider_pi::server_adapter::{PiAdapterServices, PiProviderHost, PiTimeouts};

    /// A command Pi was to be started with, its arguments and its environment.
    pub(crate) type Launch = (String, Vec<String>, HashMap<String, String>);

    /// Services that record each launch and refuse it.
    pub(crate) fn recording_env(root: &str) -> (PiAdapterV2DriverEnv, Arc<Mutex<Vec<Launch>>>) {
        let launches: Arc<Mutex<Vec<Launch>>> = Arc::default();
        let record = Arc::clone(&launches);
        let env = PiAdapterV2DriverEnv {
            adapter: PiAdapterServices {
                resolve_spawn: Arc::new(move |command, args, env| {
                    record.lock().unwrap().push((command, args, env));
                    Err("not started".to_owned())
                }),
                agent_scope: Arc::new(AgentScope),
                host: PiProviderHost {
                    cwd: root.to_owned(),
                    provider_status_cache_dir: root.to_owned(),
                    resolve_attachment_path: Arc::new(|_| None),
                    resolve_extracted_text_path: None,
                    track_agent: None,
                },
                mcp_sessions: crate::server_mcp_provider_sessions::layer(),
                log_warning: Arc::new(|_, _| {}),
                timeouts: PiTimeouts::default(),
            },
            continuation_requests:
                crate::provider_core::server_provider_continuation_requests::layer(),
            gateway_access: None,
            host_environment: HashMap::from([("FROM_HOST".to_owned(), "host".to_owned())]),
            home: root.to_owned(),
        };
        (env, launches)
    }

    /// Creates the adapter of `config`, asks it for a session and gives the launch that asked for.
    pub(crate) async fn launch_of(
        driver: &ProviderAdapterDriver<PiSettings>,
        launches: &Mutex<Vec<Launch>>,
        config: &Value,
    ) -> Launch {
        let adapter = (driver.create)(ProviderDriverCreateInput {
            instance_id: "work".to_owned(),
            display_name: None,
            accent_color: None,
            environment: vec![
                json!({ "name": "FROM_INSTANCE", "value": "one", "sensitive": false }),
            ],
            enabled: true,
            config: (driver.config_schema)(config).expect("settings"),
            inference_server_id: None,
        })
        .await
        .expect("adapter");
        assert_eq!(adapter.instance_id(), "work");
        assert_eq!(adapter.driver(), driver.driver_kind);
        let opened = adapter
            .open_session(ProviderAdapterV2OpenSessionInput {
                thread_id: "thread".to_owned(),
                provider_session_id: "session".to_owned(),
                model_selection: model_selection("default"),
                runtime_policy: runtime_policy(),
                prompt_suggestions: None,
                resume_from_session: None,
                initial_native_thread_id: None,
                initial_provider_item_identity_version: None,
            })
            .await;
        assert!(opened.is_err());
        let launched = std::mem::take(&mut *launches.lock().unwrap());
        assert_eq!(launched.len(), 1);
        launched.into_iter().next().expect("launch")
    }

    #[tokio::test]
    async fn starts_pi_with_the_decoded_settings_and_the_merged_environment() {
        let folder = tempfile::tempdir().unwrap();
        let (env, launches) = recording_env(&folder.path().to_string_lossy());
        let driver = pi_adapter_v2_driver(env);
        assert_eq!(driver.driver_kind, "pi");
        assert_eq!((driver.default_config)(), PiSettings::default());

        let config = json!({ "binaryPath": " /opt/pi ", "launchArgs": " --approve " });
        let (command, args, env) = launch_of(&driver, &launches, &config).await;
        assert_eq!(command, "/opt/pi");
        assert!(args.iter().any(|arg| arg == "--approve"), "{args:?}");
        assert_eq!(env["FROM_HOST"], "host");
        assert_eq!(env["FROM_INSTANCE"], "one");

        let (command, ..) = launch_of(&driver, &launches, &json!({})).await;
        assert_eq!(command, "pi");
    }

    #[test]
    fn refuses_settings_the_schema_refuses() {
        let (env, _) = recording_env("");
        let driver = pi_adapter_v2_driver(env);
        assert!((driver.config_schema)(&json!({ "toolProfile": "fast" })).is_err());
        assert!((driver.config_schema)(&json!({ "customModels": [{ "name": "Two" }] })).is_err());
        assert!((driver.config_schema)(&json!([])).is_err());
    }
}

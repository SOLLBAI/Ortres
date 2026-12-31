//! How the Antigravity agent of an instance is started.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::FutureExt as _;
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_shared::host_process;
use ortres_shared::node_runtime::HostProcess;
use serde::Deserialize;
use serde_json::json;

use crate::antigravity_auth_support::rule_copies_json::AntigravityProfileServices;
use crate::antigravity_auth_support::{
    AntigravityAuthConfig, AntigravityAuthMethod, antigravity_auth_config_issue,
    resolve_antigravity_instance_directories,
};
use crate::antigravity_skills::resolve_antigravity_user_home;
use crate::provider::drivers::antigravity_driver::{
    AntigravityDriverSettings, AntigravityLaunch, AntigravityLaunchServices, InstallationSource,
};

/// What a thread has an agent of an instance started with
/// (`orchestrator_runtime/node_antigravity.rs`). No `Debug`: it can hold secrets.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LaunchPayload {
    instance_id: String,
    state_dir: String,
    auth_method: AntigravityAuthMethod,
    api_key: String,
    gcp_project: String,
    gcp_location: String,
    binary_path: String,
    /// The server's own, merged with the instance's.
    environment: HashMap<String, String>,
    /// What Node runs, which the browser helper of the profile needs.
    executable_path: String,
    is_executable: bool,
}

/// What a launch takes from this process.
pub(crate) struct Services {
    installation: InstallationSource,
    pub(crate) profile: AntigravityProfileServices,
    session_runtime: AcpSessionRuntimeLayer,
}

impl Services {
    /// `None` where Node keeps the installations.
    pub(crate) fn host(session_runtime: AcpSessionRuntimeLayer) -> Option<Self> {
        let installs = crate::provider_install::host()?;
        Some(Self {
            installation: Arc::new(move || {
                let installs = Arc::clone(&installs);
                async move { installs.antigravity_runtime().await }.boxed()
            }),
            profile: AntigravityProfileServices::current(),
            session_runtime,
        })
    }
}

pub(crate) fn launch_of(payload: LaunchPayload, services: Services) -> AntigravityLaunch {
    let platform = host_process::platform().to_owned();
    let auth = AntigravityAuthConfig {
        auth_method: payload.auth_method,
        api_key: payload.api_key.clone(),
        gcp_project: payload.gcp_project.clone(),
        gcp_location: payload.gcp_location.clone(),
    };
    let environment = payload.environment;
    AntigravityLaunch {
        auth_config_issue: antigravity_auth_config_issue(&auth),
        user_home: resolve_antigravity_user_home(
            &platform,
            &environment,
            &host_process::home_directory(),
        ),
        directories: resolve_antigravity_instance_directories(
            &payload.state_dir,
            &payload.instance_id,
        ),
        auth,
        settings: AntigravityDriverSettings {
            enabled: true,
            auth_method: payload.auth_method,
            api_key: json!(payload.api_key),
            gcp_project: payload.gcp_project,
            gcp_location: payload.gcp_location,
            binary_path: payload.binary_path,
            custom_models: json!([]),
        },
        process_environment: environment,
        instance_id: payload.instance_id,
        services: AntigravityLaunchServices {
            installation: services.installation,
            profile: AntigravityProfileServices {
                host: HostProcess {
                    executable_path: payload.executable_path,
                    is_executable: payload.is_executable,
                    ..services.profile.host.clone()
                },
                ..services.profile
            },
            session_runtime: services.session_runtime,
        },
    }
}

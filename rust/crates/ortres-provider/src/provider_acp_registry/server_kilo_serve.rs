//! Port of `packages/provider-acp-registry/src/server/kiloServe.ts`.

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::KiloContextLimits;
use crate::provider_acp_registry::server_kilo_context_limits::{
    KiloLimits, context_window_from_error,
};
use crate::provider_core::server_driver::{ProviderDriverCreateInput, ProviderInstance};
use crate::provider_core::server_driver_snapshot::DriverSnapshot;
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_opencode::server_adapter::active_open_code_turn::OpenCodeFlavor;
use crate::provider_opencode::server_driver::{
    OpenCodeDriverEnv, create_open_code_provider_instance,
};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::open_code_request_headers;
use crate::provider_opencode::server_open_code_server_owner::{
    EnvironmentKeyFn, PrepareEnvironment,
};
use crate::provider_opencode::server_text_generation::OpenCodeTextFlavor;
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::settings::{AcpRegistrySettings, is_local_acp_source};

/// `KILO_CONFIG_CONTENT_ENV`.
const KILO_CONFIG_CONTENT_ENV: &str = "KILO_CONFIG_CONTENT";

/// Set on a Kilo instance to keep one `kilo acp` process per folder instead of a shared server.
pub const KILO_ACP_ENV: &str = "ORTRES_KILO_ACP";

const NAME: &str = "Kilo Code";

/// `HttpClient.execute` of a JSON `POST`, answering with the status.
pub type PostJsonFn = Arc<
    dyn Fn(String, Vec<(String, String)>, String) -> BoxFuture<'static, Result<u16, String>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct KiloServeEnv {
    pub open_code: OpenCodeDriverEnv,
    pub post_json: PostJsonFn,
    /// `host.paths.providerStatusCacheDir`.
    pub provider_status_cache_dir: String,
}

/// Whether a saved `kilo acp` instance runs on `kilo serve`. Each `kilo acp` holds about 850 MB
/// and keeps MCP servers per folder, so agents sharing a folder each needed their own. One server
/// takes them all. A command with other arguments is the user's own and stays on ACP.
pub fn runs_kilo_serve(config: &AcpRegistrySettings, environment: &[Value]) -> bool {
    let command = config.command_path.trim();
    let name = command
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .unwrap_or(&name);
    is_local_acp_source(&config.source)
        && matches!(stem, "kilo" | "kilocode")
        && config.command_args == ["acp"]
        && !environment
            .iter()
            .any(|variable| variable["name"] == KILO_ACP_ENV && variable["value"] == "1")
}

/// Kilo copies the project into a Git repository of its own before each step, and over `serve`
/// asks the user when a large project makes that slow, which would hold an unattended agent.
/// Ortres keeps its own checkpoints and never reads Kilo's, so they are off unless the user's
/// value of the variable names the setting.
pub fn without_kilo_snapshots(mut environment: HashMap<String, String>) -> HashMap<String, String> {
    let content = environment
        .get(KILO_CONFIG_CONTENT_ENV)
        .map_or("{}", String::as_str);
    let Ok(overlay) = serde_json::from_str::<Map<String, Value>>(content) else {
        return environment;
    };
    let mut config = Map::from_iter([("snapshot".to_owned(), Value::Bool(false))]);
    config.extend(overlay);
    environment.insert(
        KILO_CONFIG_CONTENT_ENV.to_owned(),
        Value::Object(config).to_string(),
    );
    environment
}

fn prepare_environment(
    limits: Arc<KiloLimits>,
    command: String,
    cwd: String,
) -> PrepareEnvironment {
    Arc::new(move |environment| {
        let (limits, command, cwd) = (Arc::clone(&limits), command.clone(), cwd.clone());
        Box::pin(async move {
            let mut variables: HashMap<String, String> = environment
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?)))
                .collect();
            let extra = limits
                .environment_for(AcpSpawnInput {
                    command,
                    args: vec!["acp".to_owned()],
                    cwd,
                    env: Some(variables.clone()),
                    extend_env: None,
                    shell: None,
                })
                .await;
            variables.extend(extra);
            let environment = without_kilo_snapshots(variables)
                .into_iter()
                .map(|(name, value)| (name, Some(value)))
                .collect();
            (environment, Box::new(|| {}) as Box<dyn Fn() + Send + Sync>)
        })
    })
}

/// The `present` of the Kilo flavor.
fn present(display_name: Option<&str>, provider: &mut Map<String, Value>) {
    let installed = provider.get("installed") == Some(&Value::Bool(true));
    let ready = provider.get("status").and_then(Value::as_str) == Some("ready");
    provider.insert(
        "displayName".to_owned(),
        json!(display_name.unwrap_or(NAME)),
    );
    let status = provider
        .get("auth")
        .and_then(|auth| auth.get("status"))
        .cloned()
        .unwrap_or_default();
    provider.insert(
        "auth".to_owned(),
        json!({ "status": status, "canLogout": false }),
    );
    if let Some(message) = provider.get("message").and_then(Value::as_str) {
        let renamed = message.replace("OpenCode", NAME);
        provider.insert("message".to_owned(), json!(renamed));
    }
    provider.insert(
        "setup".to_owned(),
        json!({ "canInstall": false, "canAuthenticate": installed }),
    );
    // Listing and importing sessions still goes through `kilo acp`, only while Settings asks.
    if installed && ready {
        provider.insert(
            "nativeSessions".to_owned(),
            json!({ "canList": true, "canLoad": true, "canResume": true, "canDelete": false }),
        );
        provider.insert("configurableProviders".to_owned(), Value::Bool(false));
    }
}

/// The flavor of `OpenCodeAdapterV2Driver` and `OpenCodeDriver` for one Kilo instance.
pub fn kilo_serve_flavor(
    input: &ProviderDriverCreateInput<AcpRegistrySettings>,
    provider_status_cache_dir: &str,
    cwd: &str,
    post_json: PostJsonFn,
) -> OpenCodeFlavor {
    let limits = Arc::new(KiloLimits::new(
        provider_status_cache_dir,
        &input.instance_id,
    ));
    let environment_key: EnvironmentKeyFn = {
        let limits = Arc::clone(&limits);
        Arc::new(move || {
            let key = limits.key();
            Box::pin(std::future::ready(key))
        })
    };
    let display_name = input.display_name.clone();
    OpenCodeFlavor {
        text: OpenCodeTextFlavor {
            driver: "acpRegistry",
            name: NAME,
            variant_option_id: "effort",
            agent_option_id: "mode",
        },
        move_session: Some(Arc::new(move |session| {
            let headers =
                open_code_request_headers(&session.directory, session.server_password.as_deref());
            let body = json!({
                "sessionID": session.session_id,
                "destination": { "directory": session.directory },
            });
            let url = format!("{}/experimental/control-plane/move-session", session.url);
            let posted = post_json(url, headers, body.to_string());
            async move {
                let failed = |cause: String| {
                    let mut error = OpenCodeRuntimeError::new(
                        "session.move",
                        format!(
                            "Kilo Code could not move this conversation to {}.",
                            session.directory
                        ),
                    );
                    error.cause = Some(cause);
                    error
                };
                match posted.await {
                    Ok(200..=299) => Ok(()),
                    Ok(status) => Err(failed(format!("HTTP {status}"))),
                    Err(error) => Err(failed(error)),
                }
            }
            .boxed()
        })),
        // A refusal naming the model's real window is kept for the next server process.
        on_session_error: Some({
            let limits = Arc::clone(&limits);
            Arc::new(move |message, model| {
                if let Some(context) = context_window_from_error(message) {
                    limits.learn(model, context);
                }
            })
        }),
        prepare_environment: Some(prepare_environment(
            Arc::clone(&limits),
            input.config.command_path.clone(),
            cwd.to_owned(),
        )),
        environment_key: Some(environment_key),
        present: Some(Arc::new(move |provider| {
            present(display_name.as_deref(), provider);
        })),
    }
}

/// The instance as the OpenCode driver reads it.
pub fn kilo_serve_input(
    input: ProviderDriverCreateInput<AcpRegistrySettings>,
) -> Result<ProviderDriverCreateInput<OpenCodeSettings>, ProviderDriverError> {
    let config = serde_json::from_value::<OpenCodeSettings>(json!({
        "enabled": input.enabled,
        "binaryPath": input.config.command_path,
        "customModels": input.config.custom_models,
    }))
    .map_err(|error| ProviderDriverError {
        driver: "acpRegistry".to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Invalid Kilo Code settings.".to_owned(),
        cause: Some(error.to_string()),
    })?;
    Ok(ProviderDriverCreateInput {
        instance_id: input.instance_id,
        display_name: input.display_name,
        accent_color: input.accent_color,
        environment: input.environment,
        enabled: input.enabled,
        config,
        inference_server_id: input.inference_server_id,
    })
}

/// Kilo behind its ACP instance: `serve` reads the same session store under the same ids, so with
/// the driver kind and option ids kept, threads started over ACP resume and saved choices apply.
pub async fn create_kilo_serve_instance(
    input: ProviderDriverCreateInput<AcpRegistrySettings>,
    env: KiloServeEnv,
) -> Result<(ProviderInstance, DriverSnapshot<OpenCodeSettings>), ProviderDriverError> {
    let flavor = kilo_serve_flavor(
        &input,
        &env.provider_status_cache_dir,
        &env.open_code.adapter.host.cwd,
        Arc::clone(&env.post_json),
    );
    create_open_code_provider_instance(flavor, kilo_serve_input(input)?, env.open_code).await
}

#[cfg(test)]
#[path = "server_kilo_serve_tests.rs"]
mod tests;

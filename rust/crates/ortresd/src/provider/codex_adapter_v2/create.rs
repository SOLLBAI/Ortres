//! The adapter as the Codex driver makes it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_paths::expand_home_path;
use ortres_provider::codex_launch_args::{ORTRES_CODEX_LAUNCH_ARGS_ENV, resolve_codex_launch_args};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_core::server_snapshot_probe::timeout_option;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use serde_json::json;

use super::session::is_thread_not_found;
use super::{
    CODEX_PROVIDER, CodexAdapterV2, CodexAdapterV2Options, CodexFailure, WatchCommandStops,
};
use crate::provider::codex_app_server_client_factory::{
    CodexAppServerClientFactory, CodexAppServerSettings,
};
use crate::provider::codex_gateway::{
    CodexModelCatalogTarget, InferenceGatewayAccess, make_codex_gateway_source,
};
use crate::provider::codex_provider::{
    CodexAppServerLaunch, CodexProviderServices, CodexSettings, current_dir,
    with_codex_app_server_client,
};
use crate::provider::drivers::codex_driver::{self, CreateCodexAdapterV2};
use crate::provider::drivers::codex_home_layout::ensure_shadow_auth_is_private::materialize_codex_shadow_home;
use crate::provider::drivers::codex_home_layout::{
    CodexSettings as CodexHomeSettings, codex_home_launch_args, resolve_codex_home_layout,
};

const DELETE_THREAD_TIMEOUT: Duration = Duration::from_secs(30);

/// `CodexAdapterV2DriverEnv`, with what the adapter reads of the host.
#[derive(Clone)]
pub struct CodexAdapterV2DriverEnv {
    pub codex: CodexProviderServices,
    pub host_environment: HashMap<String, String>,
    pub platform: String,
    pub gateway: Option<Arc<dyn InferenceGatewayAccess>>,
    pub client_factory: Arc<dyn CodexAppServerClientFactory>,
    pub mcp_sessions: McpProviderSessions,
    pub base_dir: String,
    pub attachments_dir: String,
    pub provider_status_cache_dir: PathBuf,
    pub id_allocator: IdAllocatorV2,
    pub continuation_requests: ProviderContinuationRequests,
    pub watch_command_stops: WatchCommandStops,
}

/// `createCodexAdapterV2` with its services.
pub fn create_codex_adapter_v2(env: CodexAdapterV2DriverEnv) -> CreateCodexAdapterV2 {
    Arc::new(move |input, options| {
        let env = env.clone();
        async move { create(env, &input, options) }.boxed()
    })
}

fn create(
    env: CodexAdapterV2DriverEnv,
    input: &ProviderDriverCreateInput<CodexSettings>,
    hooks: codex_driver::CodexAdapterV2Options,
) -> Result<Arc<dyn ProviderAdapterV2>, String> {
    let home_layout = resolve_codex_home_layout(
        &CodexHomeSettings {
            home_path: input.config.home_path.clone(),
            shadow_home_path: input.config.shadow_home_path.clone(),
        },
        &env.codex.home,
    );
    materialize_codex_shadow_home(&home_layout)
        .map_err(|cause| format!("Failed to materialize the Codex shadow home. {cause}"))?;
    let settings = CodexAppServerSettings {
        binary_path: expand_home_path(&input.config.binary_path, &env.codex.home),
        home_path: home_layout.effective_home_path.clone().unwrap_or_default(),
        launch_args: codex_home_launch_args(&home_layout, &input.config.launch_args),
    };
    let environment = merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &env.host_environment,
        &env.codex.home,
        &env.platform,
    );
    let launch = CodexAppServerLaunch {
        binary_path: settings.binary_path.clone(),
        home_path: settings.home_path.clone(),
        launch_args: resolve_codex_launch_args(
            Some(&settings.launch_args),
            environment
                .get(ORTRES_CODEX_LAUNCH_ARGS_ENV)
                .map(String::as_str),
        ),
        environment: environment.clone(),
    };
    let catalog = CodexModelCatalogTarget {
        directory: env.provider_status_cache_dir.join("codex-model-catalogs"),
        codex_version: hooks.codex_version,
    };
    let mut adapter = CodexAdapterV2::new(CodexAdapterV2Options {
        instance_id: input.instance_id.clone(),
        settings,
        environment,
        client_factory: env.client_factory,
        gateway: Some(make_codex_gateway_source(
            env.gateway,
            &input.instance_id,
            Some(catalog),
        )),
        linked_to_inference_server: input.inference_server_id.is_some(),
        on_usage_limits: Some(hooks.on_usage_limits),
        models: Some(hooks.models),
        resolve_runtime: hooks.resolve_runtime,
        compatibility: hooks.compatibility,
        mcp_sessions: env.mcp_sessions,
        base_dir: env.base_dir,
        attachments_dir: env.attachments_dir,
        id_allocator: env.id_allocator,
        continuation_requests: Some(env.continuation_requests),
        watch_command_stops: Some(env.watch_command_stops),
    });
    let (services, launch) = (env.codex, Arc::new(launch));
    adapter.delete_native_thread = Some(Arc::new(move |native_thread_id| {
        delete_native_thread(services.clone(), Arc::clone(&launch), native_thread_id).boxed()
    }));
    Ok(Arc::new(adapter))
}

pub(super) type DeleteNativeThread =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> + Send + Sync>;

/// `deleteNativeThread`: a short-lived app-server under the sessions' `CODEX_HOME`, so it works
/// with no session open.
async fn delete_native_thread(
    services: CodexProviderServices,
    launch: Arc<CodexAppServerLaunch>,
    native_thread_id: String,
) -> Result<(), ProviderAdapterV2Error> {
    let delete = async {
        let (session, _) = with_codex_app_server_client(&services, &launch, &current_dir()).await?;
        let params = json!({ "threadId": native_thread_id });
        let deleted = session.client.request("thread/delete", Some(&params)).await;
        session.close().await;
        match deleted.map_err(CodexFailure::from) {
            // Already gone is what the caller wants.
            Err(failure) if !is_thread_not_found(&failure) => Err(failure),
            _ => Ok(()),
        }
    };
    let limit_ms = u64::try_from(DELETE_THREAD_TIMEOUT.as_millis()).unwrap_or(u64::MAX);
    timeout_option(&services.commands.sleep, limit_ms, delete)
        .await
        .unwrap_or(Err(CodexFailure::TimedOut(DELETE_THREAD_TIMEOUT)))
        .map_err(|failure| ProviderAdapterV2Error::DeleteNativeThread {
            driver: CODEX_PROVIDER.to_owned(),
            native_thread_id: native_thread_id.clone(),
            cause: Some(failure.into_cause()),
        })
}

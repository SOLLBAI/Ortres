//! The adapter as the Claude driver makes it.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_paths::expand_home_path;
use ortres_provider::claude_query_runner_layer::{
    ClaudeHistory, ProtocolLoggerFor, resolve_settings,
};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::EventNdjsonWriteFn;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::server_settings_pick_override_keys::global_idle_compaction;
use ortres_shared::shell::SpawnExecutableResolver;
use serde_json::{Map, Value, json};

use super::{ClaudeAdapterV2, ClaudeAdapterV2Input, ClaudeQueryRunner, Clock, DRIVER};
use crate::provider::built_in_drivers::decode_claude_settings;
use crate::provider::claude_code_model_routes::ClaudeModelSettingsReadError;
use crate::provider::drivers::claude_driver::{
    ClaudeAdapterV2Options, ClaudeDriverSettings, CreateClaudeAdapterV2, ResolveClaudeSettings,
    instance_variables,
};
use crate::provider::drivers::claude_executable::{
    ClaudeExecutableFileCheck, claude_program_reader, resolve_claude_sdk_executable_path,
};
use crate::provider::drivers::claude_home::{
    make_claude_environment, merge_claude_process_environment,
};
use crate::provider::event_ndjson_logger::summarize_provider_event::bound_provider_event_for_logging;
use crate::provider::event_ndjson_logger::{EventNdjsonStream, should_persist_provider_event};
use crate::provider_installation_gate::ProviderInstallationGate;

pub type ReadServerSettings =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// `ClaudeAdapterV2DriverEnv`, with what the adapter reads of the host.
#[derive(Clone)]
pub struct ClaudeAdapterV2DriverEnv {
    pub query_runner: Arc<dyn ClaudeQueryRunner>,
    pub continuation_requests: ProviderContinuationRequests,
    pub mcp_sessions: McpProviderSessions,
    pub installation_gate: Option<Arc<ProviderInstallationGate>>,
    pub resolve_settings: ResolveClaudeSettings,
    /// `HostProcess.Environment`.
    pub host_environment: Vec<(String, String)>,
    pub home_directory: String,
    pub platform: String,
    pub attachments_dir: String,
    pub library_directory: Option<String>,
    /// `SpawnExecutableResolution`.
    pub resolve_executable: Arc<SpawnExecutableResolver>,
    pub is_executable_file: Arc<ClaudeExecutableFileCheck>,
    /// `ServerSettingsService.getSettings`.
    pub get_settings: ReadServerSettings,
    pub clock: Clock,
}

/// `createClaudeAdapterV2` with its services.
pub fn create_claude_adapter_v2(env: ClaudeAdapterV2DriverEnv) -> CreateClaudeAdapterV2 {
    Arc::new(move |input, hooks| {
        let env = env.clone();
        async move {
            let adapter = ClaudeAdapterV2::make(adapter_input(env, input, hooks)).await?;
            Ok(Arc::new(adapter) as Arc<dyn ProviderAdapterV2>)
        }
        .boxed()
    })
}

fn adapter_input(
    env: ClaudeAdapterV2DriverEnv,
    input: ProviderDriverCreateInput<ClaudeDriverSettings>,
    hooks: ClaudeAdapterV2Options,
) -> ClaudeAdapterV2Input {
    let home = input.config.home();
    let base_environment = merge_claude_process_environment(
        &home,
        Some(&instance_variables(&input.environment)),
        &env.host_environment,
    );
    let environment = make_claude_environment(&home, &base_environment);
    let environment_map: HashMap<String, String> = environment.iter().cloned().collect();
    let binary_path = resolve_claude_sdk_executable_path(
        &expand_home_path(&input.config.binary_path, &env.home_directory),
        &environment_map,
        &env.platform,
        env.resolve_executable.as_ref(),
        env.is_executable_file.as_ref(),
    );
    let read_program = {
        let (binary_path, platform) = (binary_path.clone(), env.platform.clone());
        let resolve = env.resolve_executable;
        Arc::new(move || {
            claude_program_reader(&binary_path, &environment_map, &platform, resolve.as_ref())()
        })
    };
    let idle_compaction = {
        let (get_settings, instance_id) = (env.get_settings, input.instance_id.clone());
        Arc::new(move || {
            let (settings, instance_id) = (get_settings(), instance_id.clone());
            async move {
                let settings = settings.await.ok()?;
                Some(resolve_idle_compaction(&settings, &instance_id))
            }
            .boxed()
        })
    };
    ClaudeAdapterV2Input {
        instance_id: input.instance_id,
        settings: ClaudeDriverSettings {
            enabled: input.enabled,
            binary_path,
            ..input.config
        },
        environment,
        host_environment: env.host_environment,
        home_directory: env.home_directory,
        platform: env.platform,
        attachments_dir: env.attachments_dir,
        library_directory: env.library_directory,
        query_runner: env.query_runner,
        continuation_requests: env.continuation_requests,
        mcp_sessions: env.mcp_sessions,
        installation_gate: env.installation_gate,
        resolve_settings: env.resolve_settings,
        read_program,
        idle_compaction,
        hooks,
        clock: env.clock,
    }
}

/// `resolveIdleCompaction` of `packages/contracts/src/settings.ts`.
pub(super) fn resolve_idle_compaction(settings: &Value, instance_id: &str) -> String {
    let config = settings
        .get("providerInstances")
        .and_then(|instances| instances.get(instance_id)?.get("config"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    decode_claude_settings(&config)
        .ok()
        .map(|config| config.idle_compaction)
        .filter(|mode| mode != "default")
        .unwrap_or_else(|| global_idle_compaction(settings.as_object().unwrap_or(&Map::new())))
}

/// The Agent SDK's `resolveSettings`, which reads the user's settings of the server's own
/// environment.
pub fn resolve_claude_settings(
    history: Arc<dyn ClaudeHistory>,
    host_environment: Vec<(String, String)>,
) -> ResolveClaudeSettings {
    let host = Arc::new((history, host_environment));
    Arc::new(move |options| {
        let host = Arc::clone(&host);
        async move {
            let mut asked =
                Map::from_iter([("settingSources".to_owned(), json!(options.setting_sources))]);
            if let Some(cwd) = options.cwd {
                asked.insert("cwd".to_owned(), cwd.into());
            }
            if let Some(managed) = options.server_managed_settings {
                asked.insert("serverManagedSettings".to_owned(), managed);
            }
            let (history, environment) = &*host;
            let failed = |cause: String| ClaudeModelSettingsReadError { cause };
            let resolved = resolve_settings(history.as_ref(), &Value::Object(asked), environment)
                .await
                .map_err(|error| failed(error.cause.to_string()))?;
            serde_json::from_value(resolved).map_err(|error| failed(error.to_string()))
        }
        .boxed()
    })
}

/// `makeClaudeAgentSdkProtocolLogger`.
pub fn claude_protocol_logger(write: EventNdjsonWriteFn) -> ProtocolLoggerFor {
    Arc::new(move |thread_id, provider_session_id| {
        let write = Arc::clone(&write);
        let (thread_id, session_id) = (thread_id.to_owned(), provider_session_id.to_owned());
        Arc::new(move |event| {
            if !should_persist_provider_event(EventNdjsonStream::Native, &event) {
                return std::future::ready(()).boxed();
            }
            let record = json!({
                "provider": DRIVER,
                "protocol": "claude-agent-sdk.query",
                "kind": "protocol",
                "providerSessionId": session_id,
                "event": bound_provider_event_for_logging(&event),
            });
            write(record, thread_id.clone()).map(|_| ()).boxed()
        })
    })
}

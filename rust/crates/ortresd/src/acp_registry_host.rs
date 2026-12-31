#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `AcpRegistryAdapterV2Driver` of `packages/provider-acp-registry/src/server/adapter.ts` with the
//! services of this process, and the sessions its adapters have open. An instance that runs on
//! `kilo serve` gets the OpenCode adapter of `kilo_serve_host` instead.

#[path = "kilo_serve_host.rs"]
pub(crate) mod kilo_serve_host;

use self::kilo_serve_host::{KiloProcess, KiloServeHost, KiloServeHostInput};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_acp::server_adapter::AcpCallback;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_acp::server_adapter::acp_mcp_call_launcher::AcpMcpContext;
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::acp_provider_capabilities_v2;
use ortres_provider::provider_acp::server_adapter::acp_session::{
    AcpSessionHost, T3AcpInstructionState,
};
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services,
};
use ortres_provider::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_acp_registry::server_adapter::acp_registry_adapter::{
    AcpRegistryAdapterServices, KiloAcp, create_acp_registry_adapter_v2,
};
use ortres_provider::provider_acp_registry::server_kilo_serve::runs_kilo_serve;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use ortres_provider::runtime_instructions::t3_acp_prompt_with_instructions;
use ortres_provider::server_acp_session_runtime::linux_cgroup::LinuxCgroupController;
use ortres_provider::server_acp_session_runtime::spawn::{AcpNewSessionLauncher, AcpProcessHost};
use ortres_provider::server_acp_session_runtime::{
    acp_session_runtime_layer, acp_shared_process_pools,
};
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::settings::AcpRegistrySettings;
use ortres_shared::agent_scope::AgentScope;
use ortres_shared::host_process;
use ortres_shared::node_runtime::SelfInvocation;
use ortres_shared::ortres_env::apply_ortres_env_aliases;
use serde_json::Value;

use crate::process::agent_guard::watch_agents;
use crate::process::new_session::NEW_SESSION_ARGUMENT;
use crate::provider::document_text;
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};

pub type AcpRegistryInstance = ProviderDriverCreateInput<AcpRegistrySettings>;

/// Starts the agents that `catalog` resolved, on the given host.
pub type MakeSessionRuntimes = Arc<dyn Fn(AcpProcessHost) -> AcpSessionRuntimeLayer + Send + Sync>;

/// What the adapters need and this process cannot know: Node owns the MCP sessions, the
/// continuation requests, the native event log, the folders and the installed agents.
pub struct AcpRegistryHostInput {
    pub paths: ProviderHostPaths,
    pub id_allocator: IdAllocatorV2,
    pub mcp_sessions: McpProviderSessions,
    /// `continuationRequests.offer`.
    pub continuation_requests: AcpCallback<ProviderContinuationRequest>,
    pub catalog: Arc<dyn AcpRegistryCatalog>,
    pub runtime_coordinator: AcpRegistryRuntimeCoordinator,
    /// `ProviderEventLoggers.native`.
    pub native_events: Option<NativeEventWrite>,
    /// How to start Node's server, which has the `acp-mcp-bridge` commands.
    pub self_invocation: SelfInvocation,
    pub process: AcpProcessHost,
    /// `None` when Node resolves the agents and keeps their files.
    pub session_runtimes: Option<MakeSessionRuntimes>,
}

/// Set without Node, which has both in its own environment and gives them to ortresd: the names
/// of old for `ORTRES_*`, and the program that keeps an agent under its memory limit.
static SUPERVISOR: OnceLock<Option<String>> = OnceLock::new();

/// From now on the environment of the agents is made here. `supervisor` is `None` when there is no
/// such program.
pub fn own_agent_environment(supervisor: Option<String>) {
    let _ = SUPERVISOR.set(supervisor);
}

/// `T3_RESOURCE_MONITOR_PATH`, which a server that runs in another may have been given.
pub fn supervised(
    mut environment: HashMap<String, String>,
    supervisor: Option<&str>,
) -> HashMap<String, String> {
    if let Some(supervisor) = supervisor {
        let named = environment.entry("T3_RESOURCE_MONITOR_PATH".to_owned());
        named.or_insert_with(|| supervisor.to_owned());
    }
    environment
}

fn agent_environment(
    mut environment: host_process::Environment,
    own: Option<&Option<String>>,
) -> HashMap<String, String> {
    if own.is_some() {
        apply_ortres_env_aliases(&mut environment, &mut |_| {});
    }
    let environment = environment.into_iter();
    let environment = environment.filter_map(|(name, value)| Some((name, value?)));
    supervised(environment.collect(), own.and_then(Option::as_deref))
}

/// The services with which this process starts agents.
pub fn agent_process_host() -> AcpProcessHost {
    AcpProcessHost {
        process_watch: Some(watch_agents()),
        platform: host_process::platform().to_owned(),
        home_directory: host_process::home_directory(),
        environment: agent_environment(host_process::environment(), SUPERVISOR.get()),
        new_session: AcpNewSessionLauncher {
            program: host_process::executable_path(),
            args: vec![NEW_SESSION_ARGUMENT.to_owned()],
        },
        agent_scope: Arc::new(AgentScope),
        linux_cgroup_controller: Some(Arc::new(LinuxCgroupController)),
        posix_process_tree_controller: None,
        windows_process_tree_terminator: None,
    }
}

struct SessionHost {
    attachments_dir: String,
}

impl AcpSessionHost for SessionHost {
    fn now_ms(&self) -> i64 {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    }
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        async move { tokio::time::sleep(duration).await }.boxed()
    }
    fn random_uuid(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
    fn cwd(&self) -> String {
        host_process::working_directory()
    }
    fn href(&self, url: &str) -> Option<String> {
        reqwest::Url::parse(url).ok().map(String::from)
    }
    fn log_info(&self, message: &str, annotations: Value) {
        tracing::info!(%annotations, "{message}");
    }
    fn log_warning(&self, message: &str, annotations: Value) {
        tracing::warn!(%annotations, "{message}");
    }
    fn log_error(&self, message: &str, annotations: Value) {
        tracing::error!(%annotations, "{message}");
    }
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        state: T3AcpInstructionState,
        previous_state: Option<T3AcpInstructionState>,
        user_request_first: bool,
    ) -> String {
        t3_acp_prompt_with_instructions(prompt, state, previous_state, user_request_first)
    }
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String> {
        let attachment: ChatAttachment = serde_json::from_value(attachment.clone()).ok()?;
        resolve_attachment_path(&self.attachments_dir, &attachment)
    }
    fn resolve_extracted_text_path(&self, path: &str) -> Option<String> {
        // The resolver only reads file metadata, so it finishes on its first poll.
        document_text::resolve_extracted_text_path(path)
            .now_or_never()
            .flatten()
    }
    // The adapter answers these two itself; without it there is no MCP session and no flavor.
    fn read_mcp_context(&self, _thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext> {
        std::future::ready(AcpMcpContext::default()).boxed()
    }
    fn read_capabilities(&self) -> BoxFuture<'static, Value> {
        std::future::ready(acp_provider_capabilities_v2()).boxed()
    }
}

pub(crate) fn open_code_host(paths: &ProviderHostPaths) -> OpenCodeProviderHost {
    let attachments = SessionHost {
        attachments_dir: paths.attachments_dir.clone(),
    };
    OpenCodeProviderHost {
        cwd: paths.cwd.clone(),
        base_dir: paths.base_dir.clone(),
        compatibility: Arc::new(|_, _| None),
        resolve_attachment_path: Arc::new(move |attachment| {
            attachments.resolve_attachment_path(attachment)
        }),
        resolve_extracted_text_path: Some(Arc::new(|path: &str| {
            document_text::resolve_extracted_text_path(path)
                .now_or_never()
                .flatten()
        })),
    }
}

/// What every ACP driver makes its adapters from.
pub(crate) fn acp_driver_services(
    paths: ProviderHostPaths,
    id_allocator: IdAllocatorV2,
    mcp_sessions: McpProviderSessions,
    native_events: Option<NativeEventWrite>,
    self_invocation: SelfInvocation,
    process: AcpProcessHost,
) -> AcpDriverServices {
    let host = SessionHost {
        attachments_dir: paths.attachments_dir.clone(),
    };
    AcpDriverServices {
        adapter: AcpAdapterV2Services {
            host: Arc::new(host),
            paths,
            id_allocator: Arc::new(id_allocator),
            mcp_sessions,
            client_terminals: AcpClientTerminalsServices::live(),
            make_shared_process_pool: acp_shared_process_pools(),
        },
        session_runtime: acp_session_runtime_layer(process.clone()),
        native_events,
        self_invocation,
        host_environment: process.environment,
        home: process.home_directory,
        platform: process.platform,
    }
}

/// The ACP Registry adapters of this process and their open sessions.
pub struct AcpRegistryHost {
    driver: AcpDriverServices,
    services: AcpRegistryAdapterServices,
    kilo: KiloServeHost,
    continuation_requests: AcpCallback<ProviderContinuationRequest>,
    adapters: tokio::sync::Mutex<HashMap<String, (AcpRegistryInstance, Arc<AcpAdapterV2>)>>,
}

impl AcpRegistryHost {
    pub fn new(input: AcpRegistryHostInput) -> Self {
        let kilo = KiloServeHost::new(KiloServeHostInput {
            paths: input.paths.clone(),
            id_allocator: input.id_allocator.clone(),
            mcp_sessions: input.mcp_sessions.clone(),
            continuation_requests: Arc::clone(&input.continuation_requests),
            native_events: input.native_events.clone(),
            host: open_code_host(&input.paths),
            process: KiloProcess::live(&input.process),
        });
        let session_runtime = input
            .session_runtimes
            .map(|make| make(input.process.clone()));
        let driver = acp_driver_services(
            input.paths,
            input.id_allocator,
            input.mcp_sessions,
            input.native_events,
            input.self_invocation,
            input.process,
        );
        Self {
            kilo,
            services: AcpRegistryAdapterServices {
                catalog: input.catalog,
                runtime_coordinator: Some(input.runtime_coordinator),
                session_runtime: session_runtime
                    .unwrap_or_else(|| Arc::clone(&driver.session_runtime)),
                kilo: KiloAcp::default(),
            },
            driver,
            continuation_requests: input.continuation_requests,
            adapters: tokio::sync::Mutex::default(),
        }
    }

    /// What the other ACP drivers of this process make their adapters from.
    pub fn driver_services(&self) -> &AcpDriverServices {
        &self.driver
    }

    /// The adapter of a provider instance. Other settings make a new one; the sessions of the old
    /// one keep what they were opened with.
    pub async fn adapter(&self, instance: &AcpRegistryInstance) -> Arc<AcpAdapterV2> {
        let mut adapters = self.adapters.lock().await;
        if let Some((made_for, adapter)) = adapters.get(&instance.instance_id)
            && made_for == instance
        {
            return Arc::clone(adapter);
        }
        let adapter = Arc::new(
            create_acp_registry_adapter_v2(
                instance,
                &self.driver,
                &self.services,
                Arc::clone(&self.continuation_requests),
            )
            .await,
        );
        adapters.insert(
            instance.instance_id.clone(),
            (instance.clone(), Arc::clone(&adapter)),
        );
        adapter
    }

    /// The adapter of a provider instance for the orchestrator, which holds the sessions itself.
    pub async fn provider_adapter(
        &self,
        instance: &AcpRegistryInstance,
    ) -> Result<Arc<dyn ProviderAdapterV2>, String> {
        if runs_kilo_serve(&instance.config, &instance.environment) {
            return self.kilo.adapter(instance).await;
        }
        Ok(self.adapter(instance).await)
    }
}

/// Stops every `kilo serve` of this process and waits until it is gone. Call it before the process
/// ends: the tasks that stop agents end with the runtime.
pub async fn close_all() {
    kilo_serve_host::close_all().await;
}

#[cfg(test)]
#[path = "acp_registry_host_tests.rs"]
pub(crate) mod tests;

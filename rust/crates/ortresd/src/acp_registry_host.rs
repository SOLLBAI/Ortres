#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]

//! `AcpRegistryAdapterV2Driver` of `packages/provider-acp-registry/src/server/adapter.ts` with the
//! services of this process, and the sessions its adapters have open. An instance that runs on
//! `kilo serve` gets the OpenCode adapter of `kilo_serve_host` instead.

#[path = "kilo_serve_host.rs"]
pub(crate) mod kilo_serve_host;

use self::kilo_serve_host::{KiloProcess, KiloServeHost, KiloServeHostInput};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::{BoxFuture, join_all};
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_provider::provider_acp::server_adapter::AcpCallback;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_acp::server_adapter::acp_mcp_call_launcher::AcpMcpContext;
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::acp_provider_capabilities_v2;
use ortres_provider::provider_acp::server_adapter::acp_session::{
    AcpSessionHost, T3AcpInstructionState,
};
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::provider_acp::server_adapter::acp_session_scope::{AcpScope, lock};
use ortres_provider::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services,
};
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_acp_registry::server_adapter::acp_registry_adapter::{
    ACP_REGISTRY_PROVIDER, AcpRegistryAdapterServices, KiloAcp, create_acp_registry_adapter_v2,
};
use ortres_provider::provider_acp_registry::server_kilo_serve::runs_kilo_serve;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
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
use tokio::sync::oneshot;

use crate::process::agent_guard::watch_agents;
use crate::process::new_session::NEW_SESSION_ARGUMENT;
use crate::provider::document_text;
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};

pub type AcpRegistrySession = Arc<dyn ProviderAdapterV2SessionRuntime>;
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

enum Opener {
    Acp(Arc<AcpAdapterV2>),
    Kilo(Arc<dyn ProviderAdapterV2>),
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

struct OpenSession {
    stop: AcpDeferred,
    ended: AcpDeferred,
    /// `None` until the agent has answered.
    runtime: Option<AcpRegistrySession>,
}

#[derive(Default)]
struct Sessions {
    closed: bool,
    by_id: HashMap<String, OpenSession>,
}

/// Takes the session out of the table and wakes those that close it, also after a panic.
struct SessionEnd {
    sessions: Arc<Mutex<Sessions>>,
    id: String,
    ended: AcpDeferred,
}

impl Drop for SessionEnd {
    fn drop(&mut self) {
        let removed = lock(&self.sessions).by_id.remove(&self.id);
        drop(removed);
        self.ended.succeed(());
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
    sessions: Arc<Mutex<Sessions>>,
}

fn refused(detail: String) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: ACP_REGISTRY_PROVIDER.to_owned(),
        detail,
        reason: None,
        payload: None,
        cause: None,
    }
}

fn stopped() -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::SessionStopped {
        driver: ACP_REGISTRY_PROVIDER.to_owned(),
    }
}

impl AcpRegistryHost {
    pub fn new(input: AcpRegistryHostInput) -> Self {
        let sessions = Arc::<Mutex<Sessions>>::default();
        {
            let mut tables = lock(&TABLES);
            tables.retain(|table| table.strong_count() > 0);
            tables.push(Arc::downgrade(&sessions));
        }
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
            sessions,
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

    /// The adapter of a provider instance for the orchestrator, which holds the sessions itself:
    /// they are not in this table.
    pub async fn provider_adapter(
        &self,
        instance: &AcpRegistryInstance,
    ) -> Result<Arc<dyn ProviderAdapterV2>, String> {
        if runs_kilo_serve(&instance.config, &instance.environment) {
            return self.kilo.adapter(instance).await;
        }
        Ok(self.adapter(instance).await)
    }

    /// Opens a session, which stays open until `close_session` or `close`. A caller that stops
    /// waiting closes it.
    pub async fn open_session(
        &self,
        instance: &AcpRegistryInstance,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Result<AcpRegistrySession, ProviderAdapterV2Error> {
        let opener = if runs_kilo_serve(&instance.config, &instance.environment) {
            let adapter = self.kilo.adapter(instance).await;
            Opener::Kilo(adapter.map_err(refused)?)
        } else {
            Opener::Acp(self.adapter(instance).await)
        };
        let id = input.provider_session_id.clone();
        let (stop, ended) = (AcpDeferred::new(), AcpDeferred::new());
        {
            let mut sessions = lock(&self.sessions);
            if sessions.closed {
                return Err(stopped());
            }
            if sessions.by_id.contains_key(&id) {
                return Err(refused(format!("session {id} is already open")));
            }
            let session = OpenSession {
                stop: stop.clone(),
                ended: ended.clone(),
                runtime: None,
            };
            sessions.by_id.insert(id.clone(), session);
        }
        let end = SessionEnd {
            sessions: Arc::clone(&self.sessions),
            id,
            ended,
        };
        let (reply, opened) = oneshot::channel();
        // The task owns the session, so a caller that goes away cannot leave a process behind.
        tokio::spawn(async move {
            let scope = AcpScope::make();
            let opening = async {
                match &opener {
                    Opener::Acp(adapter) => adapter.open_session_in(input, scope.clone()).await,
                    Opener::Kilo(adapter) => adapter.open_session(input).await,
                }
            };
            let result = tokio::select! {
                result = opening => result,
                () = stop.wait() => Err(stopped()),
            };
            let mut open = None;
            let error = match result {
                Ok(runtime) => {
                    open = Some(Arc::clone(&runtime));
                    if let Some(session) = lock(&end.sessions).by_id.get_mut(&end.id) {
                        session.runtime = Some(Arc::clone(&runtime));
                    }
                    if reply.send(Ok(runtime)).is_ok() {
                        stop.wait().await;
                    }
                    None
                }
                Err(error) => Some((reply, error)),
            };
            // A session that ends with its runtime, not with `scope`.
            if let Some(closing) = open.and_then(|runtime| runtime.close()) {
                closing.await;
            }
            scope.close().await;
            drop(end);
            if let Some((reply, error)) = error {
                // A caller that went away needs no answer.
                let _ = reply.send(Err(error));
            }
        });
        opened.await.unwrap_or_else(|_| Err(stopped()))
    }

    /// `None` when no session has this id or it is still opening.
    pub fn session(&self, provider_session_id: &str) -> Option<AcpRegistrySession> {
        let sessions = lock(&self.sessions);
        sessions.by_id.get(provider_session_id)?.runtime.clone()
    }

    /// Stops the session and waits until its process is gone. `false` when it is not open.
    pub async fn close_session(&self, provider_session_id: &str) -> bool {
        let ended = {
            let sessions = lock(&self.sessions);
            let Some(session) = sessions.by_id.get(provider_session_id) else {
                return false;
            };
            session.stop.succeed(());
            session.ended.clone()
        };
        ended.wait().await;
        true
    }

    /// The events of an open session, up to the last one it sent before it was closed.
    pub fn events(&self, provider_session_id: &str) -> Option<ProviderAdapterV2EventStream> {
        let (events, ended) = {
            let sessions = lock(&self.sessions);
            let session = sessions.by_id.get(provider_session_id)?;
            (session.runtime.as_ref()?.events(), session.ended.clone())
        };
        let events = stream::unfold((events, ended), |(mut events, ended)| async move {
            let event = tokio::select! {
                biased;
                event = events.next() => event,
                () = ended.wait() => events.next().now_or_never().flatten(),
            };
            Some((event?, (events, ended)))
        });
        Some(events.boxed())
    }

    /// Starts to stop every session, also those that are opening, and opens no more.
    pub fn stop(&self) {
        stop_sessions(&self.sessions);
    }

    /// `stop`, and waits until every process is gone.
    pub async fn close(&self) {
        wait_all(&stop_sessions(&self.sessions)).await;
        self.kilo.close().await;
    }
}

impl Drop for AcpRegistryHost {
    fn drop(&mut self) {
        self.stop();
    }
}

fn stop_sessions(sessions: &Mutex<Sessions>) -> Vec<AcpDeferred> {
    let mut sessions = lock(sessions);
    sessions.closed = true;
    let open = sessions.by_id.values();
    open.map(|session| {
        session.stop.succeed(());
        session.ended.clone()
    })
    .collect()
}

async fn wait_all(ended: &[AcpDeferred]) {
    join_all(ended.iter().map(AcpDeferred::wait)).await;
}

/// The session tables of this process. A table lives as long as one of its sessions.
static TABLES: Mutex<Vec<Weak<Mutex<Sessions>>>> = Mutex::new(Vec::new());

/// Stops every ACP Registry session of this process and waits until their agents are gone. Call it
/// before the process ends: the tasks that stop agents end with the runtime.
pub async fn close_all() {
    let tables: Vec<_> = lock(&TABLES).iter().filter_map(Weak::upgrade).collect();
    let ended: Vec<AcpDeferred> = tables
        .iter()
        .flat_map(|sessions| stop_sessions(sessions))
        .collect();
    tokio::join!(
        wait_all(&ended),
        crate::acp_registry_routes::close_sign_ins()
    );
    kilo_serve_host::close_all().await;
}

#[cfg(test)]
#[path = "acp_registry_host_tests.rs"]
pub(crate) mod tests;

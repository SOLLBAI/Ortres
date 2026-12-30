//! Builds the orchestrator over ortresd's own services and runs it, once Node left the threads to
//! ortresd (`takeover_rpc.rs`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_db::Database;
use ortres_orchestration::provider_adapter_registry::{
    ProviderAdapterRegistryV2, from_provider_instance_registry,
};
use ortres_orchestration::provider_commit_batch::{self, BoxError};
use ortres_orchestration::provider_continuation_service::ProviderContinuationService;
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2LayerOptions, RuntimeClock,
};
use ortres_orchestration::provider_turn_start_service::ProviderTurnStartAuth;
use ortres_orchestration::run_output_schemas::JsonOutputSchemas;
use ortres_orchestration::runtime_layer::{
    HostPorts, MakeProviderAuth, OrchestrationRuntime, RunningWorkers, RuntimeStores, layer,
};
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_launch_service::ThreadLaunchInput;
use ortres_orchestration::thread_management_service::ThreadManagementSendInput;
use ortres_provider::provider_core::server_compatibility::{
    CompatibilityAdvisory, ProviderCompatibilityLookup,
};
use ortres_provider::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_mcp_provider_sessions::{
    McpProviderSessions, make as make_mcp_sessions,
};
use ortres_shared::composer_context_references::project_composer_context_for_provider;
use ortres_shared::host_process;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, watch};

use super::client_files::{self, ClientFiles};
use super::host_ports::{
    AgentProfiles, AgentTurns, AppModelContext, InstallationGate, Memory, VcsStatus,
};
use super::node_agents::{ThreadAgents, ThreadAgentsInput};
use super::node_cleanup::NodeCleanup;
use super::node_codex::{self, NodeCodexInput};
use super::node_credentials::{NodeCredentials, routes_alike};
use super::node_drivers::{self, NodeDriversInput};
use super::node_instances::{KnownInstances, NodeInstances};
use super::node_launches::NodeLaunches;
use super::node_settings::NodeServerSettings;
use super::node_work::{NodeCaches, NodeTitles};
use super::runtime_sources::{ModelServers, PolicySources, Teams};
use super::start_gate::StartGate;
use super::takeover::Ownership;
use super::takeover_rpc::{Alone, Granted, RunThreads};
use crate::acp_registry_host::agent_process_host;
use crate::acp_registry_host::kilo_serve_host::KiloProcess;
use crate::acp_registry_routes::ConnectPayload;
use crate::agent_profiles::agent_profile_service::AgentProfileService;
use crate::agent_profiles::agent_profile_service::rpc::AgentProfilesHost;
use crate::device::local_device_host::scope::SystemClock;
use crate::forge::source_control_definitions::registry::canonicalize_git_cafe_pull_request_url;
use crate::mcp::worktree_mcp_service::{WorktreeMcpService, WorktreeMcpServiceDeps};
use crate::orchestrator_host_ports::reactors::{self, ReactorInputs, RunningReactors};
use crate::orchestrator_host_ports::reads::{
    read_timeline_index, resolve_branch_name, usage_limit_reset_at,
};
use crate::orchestrator_host_ports::settings::NodeSettings;
use crate::orchestrator_host_ports::workspace::{WorkspaceInputs, workspace_ports};
use crate::owned_tables::{OwnedTables, now_millis};
use crate::preview::own_server_browser;
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::preview_agent_activity;
use crate::process::agent_scope;
use crate::project::managed_project_folders::ManagedProjectFolders;
use crate::project::project_enrichment_service::ProjectEnrichmentService;
use crate::project::project_service::ProjectService;
use crate::project::project_setup_script_runner::ProjectSetupScriptRunner;
use crate::provider::claude_adapter_v2::node_host::{NodeClaudeHost, make_node_claude_adapter};
use crate::provider::model_manifest::{BUNDLED_MODEL_MANIFEST, provider_compatibility};
use crate::provider::provider_turn_start_auth::make_provider_auth;
use crate::provider_installation_gate::NodeInstallationGate;
use crate::pull_request::pull_request_service::live::PullRequestLive;
use crate::resource_monitor::host_resources::{self, HostResourcesInput};
use crate::scheduled_tasks::host::{LocalThreads, SCHEDULED_TASKS};
use crate::scheduled_tasks::scheduled_task_service::{SendFailure, send_failure};
use crate::source_control::source_control_services::SourceControlServices;
use crate::source_control::thread_pull_requests;
use crate::vcs_branch::VcsState;
use crate::workspace::restore_missing_worktree::PrepareTerminalLaunch;

/// How long `begin` waits for the services that ortresd makes once Node listens.
const SERVICES_TIMEOUT: Duration = Duration::from_secs(60);

/// ortresd's own services, made in `main.rs` after Node's listen line.
#[derive(Clone)]
pub struct ServerServices {
    pub vcs: Arc<VcsState>,
    pub tables: Arc<OwnedTables>,
    pub source_control: Arc<SourceControlServices>,
    pub pull_requests: Arc<PullRequestLive>,
    pub git: String,
    pub agent_profiles: Arc<AgentProfilesHost>,
    pub ports: Arc<PortDiscovery>,
}

/// `None` inside when this server has no Git that ortresd can run.
static SERVICES: LazyLock<watch::Sender<Option<Option<ServerServices>>>> =
    LazyLock::new(|| watch::channel(None).0);

pub fn set_services(services: Option<ServerServices>) {
    SERVICES.send_replace(Some(services));
}

/// The services, once made. `None` where ortresd has none.
pub fn made_services() -> Option<ServerServices> {
    SERVICES.borrow().clone().flatten()
}

async fn services() -> Result<ServerServices, String> {
    let mut made = SERVICES.subscribe();
    let made = tokio::time::timeout(SERVICES_TIMEOUT, made.wait_for(Option::is_some)).await;
    let made = made.ok().and_then(|it| it.ok()?.clone().flatten());
    made.ok_or_else(|| "ortresd has no source control to run threads with".to_owned())
}

/// Filled before `begin`, and after each change.
pub static INSTANCES: LazyLock<KnownInstances> = LazyLock::new(KnownInstances::default);

/// What `begin` says of Node's server.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    agents: ConnectPayload,
    worktrees_dir: String,
    home_directory: String,
}

struct Work {
    /// Empty until Node, which they need, is in charge of its server.
    reactors: Option<RunningReactors>,
    workers: RunningWorkers,
    _continuations: ProviderContinuationService,
}

/// What the MCP tools need of what the threads were built with.
pub struct ToolServices {
    pub agent_profiles: Arc<AgentProfileService>,
    pub managed_folders: Arc<ManagedProjectFolders>,
    pub providers: NodeInstances,
    pub git: String,
}

/// The threads that run in this process.
pub struct RunningThreads {
    pub runtime: OrchestrationRuntime,
    pub agents: Arc<ThreadAgents>,
    pub project_enrichment: Arc<ProjectEnrichmentService>,
    pub launches: NodeLaunches,
    reactor_inputs: ReactorInputs,
    pub mcp_sessions: McpProviderSessions,
    pub projects: Arc<ProjectService>,
    /// One per process: it holds which threads have a worktree handoff in flight.
    pub worktrees: Arc<WorktreeMcpService>,
    pub provider_adapters: Arc<dyn ProviderAdapterRegistryV2>,
    pub files: ClientFiles,
    pub tools: ToolServices,
    /// Brings back the worktree that a terminal is to open in.
    pub terminal_launches: Arc<PrepareTerminalLaunch>,
    /// Empty once the threads were stopped.
    work: Mutex<Option<Work>>,
    /// Held for the life of the process, as `runtime` can write that long. Its connection is not
    /// `Sync`; nobody locks it.
    _ownership: std::sync::Mutex<Ownership>,
}

impl RunningThreads {
    /// Starts what acts on the threads without a request, once. A restarted Node asks again, and
    /// after the stop nothing starts.
    pub async fn start_reactors(&self) -> Result<(), BoxError> {
        let mut work = self.work.lock().await;
        if let Some(work) = work.as_mut().filter(|work| work.reactors.is_none()) {
            let inputs = self.reactor_inputs.clone();
            let started = Box::pin(reactors::start(&self.runtime, inputs)).await?;
            work.reactors = Some(started);
            tracing::info!("ortresd acts on its threads by itself");
        }
        Ok(())
    }

    /// The Git and forge services that the threads run over.
    pub fn source_control(&self) -> &Arc<SourceControlServices> {
        &self.reactor_inputs.source_control
    }

    pub fn pull_requests(&self) -> &Arc<PullRequestLive> {
        &self.reactor_inputs.pull_requests
    }

    pub fn setup_script_runner(&self) -> &Arc<ProjectSetupScriptRunner> {
        &self.reactor_inputs.setup_script_runner
    }

    /// Has a pull request read soon. Before the start nobody has to: the first sweep reads it.
    pub async fn sync_pull_request(&self, key: &Value) {
        let work = self.work.lock().await;
        if let Some(reactors) = work.as_ref().and_then(|work| work.reactors.as_ref()) {
            reactors.sync_pull_request(key);
        }
    }
}

static RUNNING: OnceLock<Arc<RunningThreads>> = OnceLock::new();

pub fn running() -> Result<Arc<RunningThreads>, String> {
    let running = RUNNING.get().cloned();
    running.ok_or_else(|| "ortresd does not run the threads".to_owned())
}

/// For the scheduled tasks. Until `begin` they ask Node, which waits for it.
pub fn local_threads() -> Option<Arc<dyn LocalThreads>> {
    Some(Arc::clone(RUNNING.get()?) as _)
}

impl LocalThreads for RunningThreads {
    fn launch(
        self: Arc<Self>,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'static, Result<String, String>> {
        async move {
            let launched = self.launches.launches.launch(input).await;
            launched
                .map(|launched| launched.thread_id)
                .map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn send(
        self: Arc<Self>,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'static, Result<(), SendFailure>> {
        async move {
            let threads = self.runtime.threads.management();
            let sent = threads.send_to_thread(&input).await;
            sent.map(|_| ()).map_err(send_failure)
        }
        .boxed()
    }
}

/// Leaves each live run its continuation and ends every agent. It runs once: Node asks for it
/// while it still answers, and `main.rs` on every way out of ortresd.
pub async fn stop() {
    ALONE.settled().await;
    let Some(threads) = RUNNING.get() else {
        return;
    };
    SCHEDULED_TASKS.stop().await;
    // Held until the end, so that a second caller waits for the first.
    let mut work = threads.work.lock().await;
    if let Some(Work {
        reactors,
        workers,
        _continuations: continuations,
    }) = work.take()
    {
        // First, so that none of them starts a run on what stops.
        drop(reactors);
        drop(continuations);
        threads.launches.stop().await;
        threads.runtime.stop(workers).await;
    }
}

/// Only a server without Node goes through it: a Node that restarts can begin after a stop.
static ALONE: LazyLock<StartGate> = LazyLock::new(StartGate::default);

/// On the way out of a server without Node: no start goes on that has written nothing yet, and
/// [`stop`] waits for one that has.
pub fn begin_stop() {
    ALONE.close();
}

pub fn run_threads() -> RunThreads {
    Arc::new(|granted| start(granted).boxed())
}

async fn start(granted: Granted) -> Result<(), String> {
    let server: Server = serde_json::from_value(granted.server)
        .map_err(|error| format!("Node's description of its server cannot be read: {error}"))?;
    // Until `RUNNING` is set, which is what a stop looks at.
    let (services, _starting) = if granted.alone.is_some() {
        let starting = ALONE.enter().await?;
        (ALONE.unless_closed(services()).await?, Some(starting))
    } else {
        (services().await?, None)
    };
    let node = Arc::clone(services.vcs.node());

    let mut sql = SqlClient::new(granted.database.into_connection());
    match Database::open(&granted.database_path, granted.migration_head) {
        Ok(reader) => sql = sql.with_reader(reader.into_connection()),
        Err(error) => tracing::warn!(%error, "ortresd reads the threads on their writer"),
    }
    let clock = Arc::new(RuntimeClock(Arc::new(now_millis)));
    let batches = provider_commit_batch::enabled().map_err(|error| error.to_string())?;
    let definitions = Arc::clone(&services.source_control.definitions);
    let hosts = Arc::new(thread_pull_requests::Hosts(definitions));
    let stores = RuntimeStores::open(sql.clone(), hosts, clock.clone(), batches);

    let uploads = server.agents.paths.attachments_dir.clone();
    let (mcp_sessions, continuation_requests, own_auth, session_runtimes) = match granted.alone {
        Some(Alone {
            mcp_sessions,
            continuation_requests,
            auth,
            session_runtimes,
        }) => (
            mcp_sessions,
            continuation_requests,
            Some(auth),
            Some(session_runtimes),
        ),
        None => (
            make_mcp_sessions(),
            server_provider_continuation_requests::layer(),
            None,
            None,
        ),
    };
    let (cwd, base_dir) = (
        server.agents.paths.cwd.clone(),
        server.agents.paths.base_dir.clone(),
    );
    let attachments_dir = server.agents.paths.attachments_dir.clone();
    let provider_status_cache_dir = server.agents.paths.provider_status_cache_dir.clone();
    let legacy_subagent_thread_ids = server.agents.legacy_subagent_thread_ids.clone();
    let agent_scope = agent_scope::layer(&server.agents.paths.state_dir);
    let process_host = || AcpProcessHost {
        agent_scope: Arc::clone(&agent_scope),
        ..agent_process_host()
    };
    let process = process_host();
    let host_environment = process.environment.clone();
    let agents = ThreadAgents::new(ThreadAgentsInput {
        node: Arc::clone(&node),
        host: server.agents,
        mcp_sessions: mcp_sessions.clone(),
        continuation_requests: continuation_requests.clone(),
        process: process.clone(),
        session_runtimes,
    });
    let codex = node_codex::make_adapter(NodeCodexInput {
        node: Arc::clone(&node),
        instances: INSTANCES.clone(),
        ports: Arc::clone(&services.ports),
        agent_scope: Arc::clone(&agent_scope),
        native_events: agents.native_event_logger(),
        mcp_sessions: mcp_sessions.clone(),
        continuation_requests: continuation_requests.clone(),
        legacy_subagent_thread_ids: legacy_subagent_thread_ids.clone(),
        host_environment,
        base_dir: base_dir.clone(),
        attachments_dir: attachments_dir.clone(),
        provider_status_cache_dir: provider_status_cache_dir.into(),
    });
    let claude = make_node_claude_adapter(NodeClaudeHost {
        node: Arc::clone(&node),
        process: process_host(),
        mcp_sessions: mcp_sessions.clone(),
        continuation_requests: continuation_requests.clone(),
        base_dir: base_dir.clone(),
        attachments_dir: attachments_dir.clone(),
        native_events: agents.native_event_logger(),
        ports: Arc::clone(&services.ports),
    });
    let compatibility: Arc<ProviderCompatibilityLookup> = Arc::new(|driver, version| {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref().ok()?;
        let advisory = provider_compatibility(manifest, driver, Some(version))?;
        Some(CompatibilityAdvisory {
            status: advisory.status,
            recommended_version: advisory.recommended_version,
            recommended_range: advisory.recommended_range,
        })
    });
    let mut adapters = HashMap::from([
        ("acpRegistry".to_owned(), agents.make_adapter()),
        ("codex".to_owned(), codex),
        ("claudeAgent".to_owned(), claude),
    ]);
    adapters.extend(node_drivers::make_adapters(NodeDriversInput {
        node: Arc::clone(&node),
        ports: Arc::clone(&services.ports),
        acp: agents.driver_services().clone(),
        process: KiloProcess::live(&process_host()),
        instances: INSTANCES.clone(),
        continuation_requests: continuation_requests.clone(),
        compatibility: Arc::clone(&compatibility),
        id_allocator: Arc::new(layer_with_legacy_subagent_threads(
            legacy_subagent_thread_ids,
        )),
    }));
    let instances = NodeInstances::new(Arc::clone(&node), INSTANCES.clone(), adapters);
    let workspace = workspace_ports(WorkspaceInputs {
        vcs: Arc::clone(&services.vcs),
        source_control: Arc::clone(&services.source_control),
        tables: Arc::clone(&services.tables),
        stores: stores.clone(),
        settings: Arc::new(NodeSettings(Arc::clone(&node))),
        git: services.git.clone(),
        base_dir,
        worktrees_dir: server.worktrees_dir,
        home_directory: server.home_directory,
    });
    let project_enrichment = Arc::clone(&workspace.enrichment);
    let reactor_inputs = ReactorInputs {
        vcs: Arc::clone(&services.vcs),
        source_control: Arc::clone(&services.source_control),
        pull_requests: services.pull_requests,
        projects: Arc::clone(&workspace.projects),
        setup_script_runner: Arc::clone(&workspace.setup_script_runner),
        git: services.git.clone(),
    };
    let profiles = services.agent_profiles.service().await;
    let profiles = profiles.map_err(|error| format!("The agent profiles: {error}"))?;
    let credentials = Arc::new(NodeCredentials(Arc::clone(&node)));
    let provider_auth: MakeProviderAuth = match own_auth {
        Some(auth) => make_provider_auth(auth, sql.clone()),
        None => {
            let auth: Arc<dyn ProviderTurnStartAuth> = Arc::new(instances.clone());
            Box::new(move |_| auth)
        }
    };
    let tools = ToolServices {
        agent_profiles: Arc::clone(&profiles),
        managed_folders: Arc::clone(&workspace.managed_folders),
        providers: instances.clone(),
        git: services.git.clone(),
    };
    let (launch_ports, launch_providers) = (workspace.launch, instances.clone());
    let launch_node = Arc::clone(&node);
    let is_alone = node.answers_here();

    let ports = HostPorts {
        provider_adapters: from_provider_instance_registry(
            Arc::new(instances.clone()),
            compatibility,
        ),
        get_provider_instance: instances.get_instance_snapshot(),
        provider_registry: Arc::new(instances.clone()),
        make_provider_auth: provider_auth,
        installation_gate: Arc::new(InstallationGate(Arc::new(NodeInstallationGate(
            Arc::clone(&node),
        )))),
        usage_limit_reset_at: usage_limit_reset_at(Arc::clone(&node)),
        inference_servers: Arc::new(ModelServers),
        routes_alike,
        server_settings: Arc::new(NodeServerSettings(Arc::clone(&node))),
        // Node keeps the threads under a policy (OrtresdOrchestration.ts).
        managed_policy: None,
        runtime_policy_sources: Arc::new(PolicySources {
            sql: sql.clone(),
            instances,
            folders: workspace.folders,
        }),
        output_schemas: Arc::new(JsonOutputSchemas),
        mcp_session_registry: credentials.clone(),
        mcp_provider_sessions: mcp_sessions.clone(),
        active_mcp_threads: credentials,
        mcp_app_model_context: Arc::new(AppModelContext(sql.clone())),
        agent_scope,
        agent_profiles: Arc::new(AgentProfiles(profiles)),
        preview_agent_activity: Arc::new(AgentTurns(preview_agent_activity::shared())),
        host_resources: Arc::new(Memory(Arc::new(host_resources::make(HostResourcesInput {
            platform: host_process::platform().to_owned(),
            os: host_resources::node_os(),
            read_file: host_resources::read_file(),
            vm_stat: host_resources::vm_stat(),
            clock: Arc::new(SystemClock),
        })))),
        session_projects: workspace.session_projects,
        team_workspaces: Arc::new(Teams(sql.clone())),
        session_options: ProviderSessionManagerV2LayerOptions {
            without_browser: node.answers_here() && own_server_browser::running().is_none(),
            ..ProviderSessionManagerV2LayerOptions::default()
        },
        continuation_requests: continuation_requests.clone(),
        baseline_checkpoints: workspace.baseline_checkpoints,
        checkpoint_capture: workspace.checkpoint_capture,
        rollback_checkpoints: workspace.rollback_checkpoints,
        rollback_git: workspace.rollback_git,
        rollback_task_folders: workspace.rollback_task_folders,
        rollback_workspace: workspace.rollback_workspace,
        is_managed_worktree_path: workspace.is_managed_worktree_path,
        turn_start_leases: workspace.turn_start_leases,
        turn_start_projects: workspace.turn_start_projects,
        turn_start_worktrees: workspace.turn_start_worktrees,
        setup_scripts: workspace.setup_scripts,
        worktree_restore: workspace.worktree_restore,
        task_folders: workspace.task_folders,
        finalization_caches: Arc::new(NodeCaches(Arc::clone(&node))),
        vcs_status: Arc::new(VcsStatus(Arc::clone(&services.vcs))),
        finalization_projects: workspace.finalization_projects,
        resolve_branch_name: resolve_branch_name(services.git),
        canonicalize_git_cafe_pull_request_url: Arc::new(canonicalize_git_cafe_pull_request_url),
        title_generation: Arc::new(NodeTitles(Arc::clone(&node))),
        resource_owners: Arc::new(NodeCleanup(node)),
        attachments_dir,
        project_composer_context_for_provider: Arc::new(project_composer_context_for_provider),
        read_timeline_index: read_timeline_index(),
        cwd,
        worker_id: format!("orchestration-v2:ortresd:{}", std::process::id()),
    };
    let provider_adapters = Arc::clone(&ports.provider_adapters);
    // From here on the start writes, and runs to its end.
    if is_alone {
        ALONE.check()?;
    }
    let runtime = layer(stores, ports).await;
    let runtime = runtime.map_err(|error| format!("The orchestrator did not start: {error}"))?;
    let (workers, recovered) = runtime.start().await.map_err(|error| error.to_string())?;
    if !recovered.skipped_threads.is_empty() {
        tracing::error!(
            threads = ?recovered.skipped_threads,
            "Some threads could not be recovered; each has a notice, unless an error above says why not"
        );
    }
    let launches = NodeLaunches::new(&runtime, launch_ports, launch_providers, launch_node);
    let threads = runtime.threads.management();
    let launcher = Arc::clone(&launches.launches);
    let files = client_files::make(Arc::clone(&threads), launcher, uploads, is_alone);
    let continuations = ProviderContinuationService::new(continuation_requests, threads, clock);
    let worktree_tools = workspace.worktree_tools;
    let worktrees = Arc::new(WorktreeMcpService::new(WorktreeMcpServiceDeps {
        threads: runtime.threads.management(),
        projects: workspace.projects.clone(),
        settings: worktree_tools.settings,
        git: worktree_tools.git,
        setup_scripts: workspace.setup_script_runner.clone(),
        task_folders: worktree_tools.task_folders,
        // Under a policy Node runs the threads.
        max_runtime_mode: None,
    }));
    let running = Arc::new(RunningThreads {
        runtime,
        agents,
        project_enrichment,
        launches,
        reactor_inputs,
        mcp_sessions,
        projects: workspace.projects,
        worktrees,
        provider_adapters,
        files,
        tools,
        terminal_launches: workspace.terminal_launches,
        work: Mutex::new(Some(Work {
            reactors: None,
            workers,
            _continuations: continuations,
        })),
        _ownership: std::sync::Mutex::new(granted.ownership),
    });
    if RUNNING.set(running).is_err() {
        return Err("ortresd already runs the threads".to_owned());
    }
    tracing::info!(
        database = %granted.database_path.display(),
        "ortresd runs the threads"
    );
    Ok(())
}

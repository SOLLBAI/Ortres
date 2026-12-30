//! The provider registry over the settings and the secrets of this process. Its drivers need
//! nothing of a Node server; Cursor and Muse run their JavaScript SDKs in [`super::js_helper`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, anyhow};
use futures::future::{BoxFuture, ready};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::outbound_client::{self, trusting};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_acp_registry::server_adapter::acp_registry_adapter::KiloAcp;
use ortres_provider::provider_acp_registry::server_driver::AcpRegistryDriverEnv;
use ortres_provider::provider_acp_registry::server_kilo_serve::KiloServeEnv;
use ortres_provider::provider_core::server_compatibility::{
    CompatibilityAdvisory, ProviderCompatibilityLookup,
};
use ortres_provider::provider_core::server_driver_snapshot::DriverSnapshotServices;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_inference_gateway::InferenceGatewayAccess;
use ortres_provider::provider_core::server_maintenance_resolver::claude_maintenance::make_claude_maintenance_resolution;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::HostResolverServices;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_text_generation_operations::GitBranchNames;
use ortres_provider::provider_cursor::server_adapter::CURSOR_DRIVER_KIND;
use ortres_provider::provider_cursor::server_adapter::cursor_projection_target::{
    CursorAdapterServices, CursorProviderHost, t3_orchestration_prompt,
};
use ortres_provider::provider_cursor::server_credential_store::cursor_credential_store_over;
use ortres_provider::provider_cursor::server_driver::{CursorDriverEnv, live_cursor_usage_limits};
use ortres_provider::provider_cursor::server_text_generation::{
    CursorTextGenerationSdk, TextGenerationAgents, TextGenerationStore,
};
use ortres_provider::provider_fx::server_driver::FxDriverEnv;
use ortres_provider::provider_grok::server_driver::GrokDriverEnv;
use ortres_provider::provider_kiro::server_driver::KiroDriverEnv;
use ortres_provider::provider_muse::server_adapter::tools_with_native_rows::{
    MuseAdapterServices, MuseProviderHost,
};
use ortres_provider::provider_muse::server_driver::MuseDriverEnv;
use ortres_provider::provider_noname::server_driver::NoNameDriverEnv;
use ortres_provider::provider_noname::server_status::{MakeNoNameClient, NoNameProbeServices};
use ortres_provider::provider_opencode::server_adapter::input_provider_session_id::OpenCodeAdapterV2DriverServices;
use ortres_provider::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use ortres_provider::provider_opencode::server_driver::OpenCodeDriverEnv;
use ortres_provider::provider_opencode::server_open_code_runtime::resolve_open_code_variant::OpenCodeRuntime;
use ortres_provider::provider_opencode::server_v2_open_code2_client::{
    OpenCode2Client, reqwest_http,
};
use ortres_provider::provider_pi::server_adapter::rpiv_decoded::PiAdapterV2DriverEnv;
use ortres_provider::provider_pi::server_adapter::{PiAdapterServices, PiProviderHost, PiTimeouts};
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_cursor_sdk_catalog;
use ortres_provider::server_driver::PiDriverEnv;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::host_process::{self, repaired_environment};
use ortres_shared::node_runtime::{HostProcess, SelfInvocation};
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::acp_registry_catalog::{AgentPty, AgentRuntimes, Catalog};
use super::inference_access::{CodexGateway, gateway_access};
use super::js_helper::{JsHelper, Sdk};
use super::node_scripts::saying_what_needs_node;
use super::open_code_service::LiveOpenCodeService;
use super::provider_answers::Providers;
use super::settings::SettingsService;
use super::thread_credentials::ThreadCredentials;
use super::upkeep_answers::Upkeep;
use super::{cursor_login, no_name_client, probe_commands};
use crate::acp_registry_host::kilo_serve_host::{KiloProcess, close_at_exit, post_json};
use crate::acp_registry_host::{acp_driver_services, agent_process_host, open_code_host};
use crate::acp_registry_routes::sign_in::pty::SignInPty;
use crate::antigravity_auth_support::rule_copies_json::AntigravityProfileServices;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::background::background_policy::BackgroundScope;
use crate::environment::server_environment::make_identity;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_drivers::http_get;
use crate::orchestrator_runtime::node_muse::{MuseWorkers, host_maker};
use crate::orchestrator_runtime::{node_cursor, run};
use crate::os_jank::{FixPathServices, fix_path};
use crate::owned_tables::{now_iso, now_millis};
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::process::agent_scope;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::built_in_auth::BuiltInAuthInstances;
use crate::provider::built_in_drivers::{DriversWithoutNodeEnv, drivers_without_node};
use crate::provider::claude_adapter_v2::create::create_claude_adapter_v2;
use crate::provider::claude_adapter_v2::local_history::LocalHistory;
use crate::provider::claude_adapter_v2::node_host::{
    NodeClaudeHost, driver_env_over as claude_adapter_env,
};
use crate::provider::claude_provider::non_empty_probe_string::ClaudeProbeHost;
use crate::provider::claude_reset_credits::ReqwestClaudeHttpClient;
use crate::provider::codex_adapter_v2::create::CodexAdapterV2DriverEnv;
use crate::provider::codex_installation::{
    CodexExecutable, CodexInstallation, CodexInstallationError,
};
use crate::provider::codex_managed_runtime::{
    CodexManagedRuntimeServices, ManagedCodexInstallation,
};
use crate::provider::codex_managed_token_broker::CodexManagedTokenBroker;
use crate::provider::codex_provider::{CodexProviderServices, open_codex_app_server};
use crate::provider::drivers::antigravity_driver::AntigravityDriverEnv;
use crate::provider::drivers::antigravity_driver::code::live_antigravity_usage_command;
use crate::provider::drivers::claude_driver::{ClaudeDriverEnv, live_connect_claude_probe};
use crate::provider::drivers::codex_driver::CodexDriverEnv;
use crate::provider::drivers::codex_driver_env::{
    CodexDriverServices, codex_driver_env, codex_processes,
};
use crate::provider::harness_discovery::rpc::DISCOVERY;
use crate::provider::model_manifest::{
    self, BUNDLED_MODEL_MANIFEST, layer_model_catalog, provider_compatibility,
};
use crate::provider::provider_auth_service::make_auth_service_before_sessions;
use crate::provider::provider_host_live::credentials;
use crate::provider::provider_installation::InstallationChecks;
use crate::provider::provider_instance_registry::Scope;
use crate::provider::provider_instance_registry_hydration::{
    DevReplayHost, LocalAgentHost, ProviderInstanceRegistryHydrationEnv, layer_with_drivers,
};
use crate::provider::provider_registry::carry_saved_antigravity_account::{
    LiveProviderStatusCacheFiles, ProviderRegistryServices, model_manifest_service,
};
use crate::provider::provider_registry::probe::HostProcessEnvironment;
use crate::provider::provider_registry::recover_refresh_failure;
use crate::provider_install;
use crate::provider_sign_in::chat_gpt::owned_chat_gpt_access;
use crate::provider_sign_in::own_chat_gpt::OwnChatGpt;
use crate::reset_credit_coordinator::{self, ResetCreditCoordinator};
use crate::server_secret_resolver::SecretResolver;
use crate::source_control::source_control_host_secrets::invalidate_settings_secrets;
use crate::text_generation::claude_text_generation::CliTextGenerationServices;
use crate::usage::usage_limit_sources::ShouldRunScopeWork;
use crate::usage::usage_limit_sources_host::USAGE_LIMIT_SOURCES;
use crate::usage_instances::node_environment;
use crate::without_node::shell_environment::{
    ShellEnvironment, following_drivers, rebuild_on_path_change,
};

type Environment = HashMap<String, String>;

const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";

pub struct Inputs {
    pub node: Arc<NodeCalls>,
    pub settings: SettingsService,
    pub secrets: Arc<SecretResolver>,
    pub credentials: Arc<ThreadCredentials>,
    pub ports: Arc<PortDiscovery>,
    pub should_run_scope_work: ShouldRunScopeWork,
    /// The sessions that the session manager writes.
    pub mcp_sessions: McpProviderSessions,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,
    /// The connections of managed Codex, from [`own_chat_gpt`].
    pub chat_gpt: OwnChatGpt,
    pub acp_registry: Arc<Catalog>,
    /// Shared with what the agents of threads tell.
    pub acp_coordinator: AcpRegistryRuntimeCoordinator,
    pub paths: ProviderHostPaths,
    /// What the providers start from.
    pub environment: Environment,
    pub home: String,
    /// The desktop's late shell environment, and the signal that it changed PATH.
    pub shell: DesktopShell,
}

pub type DesktopShell = (ShellEnvironment, watch::Receiver<u64>);

/// `fixPath` for this process: what a login shell sets, which a server started by a desktop or a
/// service manager lacks. Providers copy it when they are built.
pub async fn repaired() -> anyhow::Result<Environment> {
    let environment = node_environment()
        .context("the environment holds text that is not valid or an AppImage")?;
    let mut environment: Environment = environment.into_iter().collect();
    let environment = tokio::task::spawn_blocking(move || {
        fix_path(&mut environment, false, &FixPathServices::live());
        environment
    })
    .await?;
    repaired_environment().replace(environment.clone());
    Ok(environment)
}

/// `origin`: where a browser on this machine finds this server.
pub fn own_chat_gpt(state_dir: &Path, origin: &str) -> anyhow::Result<OwnChatGpt> {
    let identity = make_identity(state_dir, &state_dir.join("environment-id"))
        .map_err(|_| anyhow!("the id of this environment cannot be read"))?;
    let secrets = Arc::new(ServerSecretStore::open(state_dir.join("secrets"))?);
    Ok(OwnChatGpt::new(
        secrets,
        identity.get_environment_id(),
        origin,
    ))
}

/// Runs until `scope` closes.
pub async fn start(inputs: Inputs, scope: &Scope) -> anyhow::Result<Arc<Providers>> {
    let environment = Arc::new(Mutex::new(inputs.environment.clone()));
    let settings = inputs.settings.clone();
    let secrets = Arc::clone(&inputs.secrets);
    let cache_dir = inputs.paths.provider_status_cache_dir.clone();
    let home = inputs.home.clone();
    let latest_versions = Arc::new(ProviderLatestVersions::new());
    // Local servers and the requests with their passwords take no proxy.
    let http = trusting(reqwest::Client::builder()).no_proxy().build()?;
    let make_no_name_client = no_name_client::make(http.clone());
    let hydration = ProviderInstanceRegistryHydrationEnv {
        server_settings: Arc::new(settings.clone()),
        dev_replay: DevReplayHost {
            dev_url: None,
            agent_path: String::new(),
            executable_path: String::new(),
        },
        local_agents: LocalAgentHost {
            platform: host_process::platform().to_owned(),
            environment: inputs.environment.clone(),
            no_name: NoNameProbeServices {
                make_no_name_client: Arc::clone(&make_no_name_client),
                sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
            },
        },
        harness_discovery: Some(Arc::clone(&DISCOVERY)),
        host_environment: Arc::clone(&environment),
        secrets: Arc::clone(&secrets) as _,
    };
    let (shell, path_changes) = inputs.shell.clone();
    let shared = Shared::make(
        inputs,
        http,
        make_no_name_client,
        Arc::clone(&latest_versions),
        Arc::new(JsHelper::new(
            Arc::clone(&environment),
            probe_commands::live(),
        )),
        scope.clone(),
    )
    .await?;
    shell.follow(Arc::clone(&environment));
    let shared = Arc::new(shared);
    let instances = layer_with_drivers(
        hydration,
        |host_environment| {
            let (shared, home) = (Arc::clone(&shared), home.clone());
            following_drivers(host_environment, move |environment| {
                let drivers = drivers_without_node(&shared.drivers(environment.clone()));
                saying_what_needs_node(drivers, environment, &home, &shared.js_helper)
            })
        },
        scope,
    )
    .await;
    let manifest = model_manifest::make().map_err(|error| anyhow!(error))?;
    let registry = recover_refresh_failure::layer(
        ProviderRegistryServices {
            instance_registry: Arc::clone(&instances.registry),
            instance_registry_mutator: Arc::clone(&instances.mutator),
            model_manifest: model_manifest_service(&manifest),
            latest_versions: Arc::clone(&latest_versions),
            host_environment: Arc::new(HostProcessEnvironment::live(Arc::clone(&environment))),
            provider_status_cache_dir: cache_dir,
            status_cache_files: Arc::new(LiveProviderStatusCacheFiles),
            now_millis: Arc::new(now_millis),
        },
        scope,
    )
    .await
    .map_err(|error| anyhow!(error))?;
    let watching = rebuild_on_path_change(path_changes, Arc::clone(&registry));
    scope
        .add_finalizer(move || async move { drop(watching) })
        .await;
    let sign_ins = BuiltInAuthInstances::new(Arc::clone(&instances.registry))
        .with_chat_gpt(shared.chat_gpt.owners());
    let checks = InstallationChecks {
        instances: Arc::clone(&instances.registry),
        providers: Arc::clone(&registry),
        settings: Arc::new(settings.clone()),
        host_environment: environment,
        platform: host_process::platform().to_owned(),
        home,
    };
    let http_client = Arc::clone(&shared.snapshot.http_client);
    Ok(Arc::new(Providers {
        registry,
        auth: make_auth_service_before_sessions(Arc::new(sign_ins)),
        js_helper: Arc::clone(&shared.js_helper),
        upkeep: Upkeep::new(checks, http_client, latest_versions, scope.clone()),
        instances: instances.registry,
        forget_secrets: Arc::new(move || {
            let (settings, secrets) = (settings.clone(), Arc::clone(&secrets));
            async move {
                let settings = settings.get().await.ok();
                invalidate_settings_secrets(&*secrets, settings.as_deref()).await;
            }
            .boxed()
        }),
        workspace_scan_directory: Arc::new(|cwd| scan_directory(cwd).boxed()),
        usage_limit_sources: Arc::new(usage_limit_sources),
    }))
}

/// No thread runs, and so no removed worktree stands for its project, where nobody can sign in.
pub(super) async fn scan_directory(cwd: String) -> String {
    match run::running() {
        Ok(threads) => threads.projects.workspace_scan_directory(&cwd).await,
        Err(_) => cwd,
    }
}

fn usage_limit_sources() -> BoxStream<'static, Vec<Value>> {
    let started = async { USAGE_LIMIT_SOURCES.get()?.when_started().await };
    stream::once(started)
        .filter_map(ready)
        .flat_map(|sources| sources.stream_changes())
        .boxed()
}

/// What the drivers share.
struct Shared {
    node: Arc<NodeCalls>,
    gateway_access: InferenceGatewayAccess,
    ports: Arc<PortDiscovery>,
    paths: ProviderHostPaths,
    process: AcpProcessHost,
    snapshot: DriverSnapshotServices,
    secrets: Arc<ServerSecretStore>,
    js_helper: Arc<JsHelper>,
    mcp_sessions: McpProviderSessions,
    continuation_requests: ProviderContinuationRequests,
    chat_gpt: OwnChatGpt,
    reset_credits: Arc<ResetCreditCoordinator>,
    text_generation: CliTextGenerationServices,
    claude_probe_host: Arc<ClaudeProbeHost>,
    environment_id: String,
    http: reqwest::Client,
    make_no_name_client: MakeNoNameClient,
    open_code_runtime: Arc<OpenCodeRuntime>,
    acp_registry: Arc<Catalog>,
    acp_coordinator: AcpRegistryRuntimeCoordinator,
    /// Of the sign-ins that run in a terminal.
    sign_in_pty: Arc<SignInPty>,
    scope: Scope,
}

impl Shared {
    async fn make(
        inputs: Inputs,
        http: reqwest::Client,
        make_no_name_client: MakeNoNameClient,
        latest_versions: Arc<ProviderLatestVersions>,
        js_helper: Arc<JsHelper>,
        scope: Scope,
    ) -> anyhow::Result<Self> {
        let state_dir = Path::new(&inputs.paths.state_dir);
        let identity = make_identity(state_dir, &state_dir.join("environment-id"))
            .map_err(|_| anyhow!("the id of this environment cannot be read"))?;
        let http_client: Arc<dyn RegistryClient> = Arc::new(http.clone());
        let (now, followed) = (inputs.settings.clone(), inputs.settings);
        let should_run = inputs.should_run_scope_work;
        let kernel_release = tokio::task::spawn_blocking(host_process::kernel_release).await?;
        let process = AcpProcessHost {
            agent_scope: agent_scope::layer(&inputs.paths.state_dir),
            home_directory: inputs.home.clone(),
            ..agent_process_host()
        };
        let sign_ins = ProviderAuthScope::make();
        let sign_in_pty = Arc::new(SignInPty::native(&sign_ins));
        scope
            .add_finalizer(move || async move { sign_ins.close().await })
            .await;
        let open_code = KiloProcess::live(&process);
        let open_code_runtime = open_code.runtime(inputs.paths.state_dir.clone()).await;
        Ok(Self {
            gateway_access: gateway_access(&inputs.node, &inputs.credentials),
            node: inputs.node,
            ports: inputs.ports,
            secrets: Arc::new(ServerSecretStore::open(state_dir.join("secrets"))?),
            js_helper,
            open_code_runtime,
            acp_registry: inputs.acp_registry,
            acp_coordinator: inputs.acp_coordinator,
            sign_in_pty,
            http,
            make_no_name_client,
            scope,
            process,
            snapshot: DriverSnapshotServices {
                get_settings: Arc::new(move || {
                    let settings = now.now().map_err(|error| error.to_string())?;
                    Ok(Value::clone(&settings))
                }),
                subscribe_settings: Arc::new(move || {
                    let changes = stream::unfold(followed.changes(), |mut changes| async move {
                        changes.changed().await.ok()?;
                        let settings = changes.borrow_and_update().clone();
                        Some((settings, changes))
                    });
                    let settings = changes.filter_map(|settings| {
                        ready(settings.map(|settings| Value::clone(&settings)))
                    });
                    Ok(settings.boxed())
                }),
                should_run_background_work: Arc::new(move |scope| {
                    let scope = serde_json::from_value::<BackgroundScope>(scope.clone());
                    // The drivers cannot wait for the policy, which answers at once.
                    scope.is_ok_and(|scope| should_run(scope).now_or_never().unwrap_or(false))
                }),
                // The listener is open before the drivers are made.
                await_server_ready: None,
                log_error: Arc::new(|message| tracing::error!("{message}")),
                commands: probe_commands::live(),
                http_client,
                latest_versions,
                maintenance: HostResolverServices::live(),
                kernel_release,
                now_iso: Arc::new(now_iso),
            },
            mcp_sessions: inputs.mcp_sessions,
            continuation_requests: inputs.continuation_requests,
            chat_gpt: inputs.chat_gpt,
            reset_credits: Arc::new(reset_credit_coordinator::layer()),
            text_generation: CliTextGenerationServices {
                spawner: Arc::new(NodeChildProcessSpawner::default()),
                attachments_dir: inputs.paths.attachments_dir.clone(),
                branch_names: Arc::new(GitBranchNames),
            },
            claude_probe_host: Arc::new(ClaudeProbeHost {
                home: inputs.home,
                ..ClaudeProbeHost::live().await
            }),
            environment_id: identity.get_environment_id().to_owned(),
            paths: inputs.paths,
        })
    }

    fn drivers(&self, environment: Environment) -> DriversWithoutNodeEnv {
        let process = AcpProcessHost {
            environment,
            ..self.process.clone()
        };
        let adapter = acp_driver_services(
            self.paths.clone(),
            IdAllocatorV2::default(),
            self.mcp_sessions.clone(),
            None,
            SelfInvocation {
                command: host_process::executable_path(),
                entrypoint: None,
            },
            process.clone(),
        );
        let continuation_requests = self.continuation_requests.clone();
        let pi = self.pi(&adapter, &process);
        DriversWithoutNodeEnv {
            codex: self.codex(&process),
            chat_gpt: self.chat_gpt.clone(),
            open_code: self.open_code(&process),
            antigravity: self.antigravity(&adapter, &process),
            acp_registry: self.acp_registry(&adapter, &process),
            no_name: NoNameDriverEnv {
                adapter: adapter.clone(),
                snapshot: self.snapshot.clone(),
                make_no_name_client: Arc::clone(&self.make_no_name_client),
            },
            cursor: self.cursor(&process),
            muse: self.muse(&process),
            claude: self.claude(process),
            grok: GrokDriverEnv {
                adapter: adapter.clone(),
                snapshot: self.snapshot.clone(),
                continuation_requests: Arc::new(move |request| {
                    continuation_requests.offer(request);
                    ready(()).boxed()
                }),
                log_warning: Arc::new(|message, cause| tracing::warn!(cause, "{message}")),
            },
            fx: FxDriverEnv {
                adapter: adapter.clone(),
                snapshot: self.snapshot.clone(),
            },
            kiro: KiroDriverEnv {
                adapter,
                snapshot: self.snapshot.clone(),
                working_directory: host_process::working_directory(),
            },
            omp: pi.clone(),
            pi,
        }
    }

    fn acp_registry(
        &self,
        acp: &AcpDriverServices,
        process: &AcpProcessHost,
    ) -> AcpRegistryDriverEnv {
        let continuation_requests = self.continuation_requests.clone();
        let runtimes = Arc::new(AgentRuntimes {
            catalog: Arc::clone(&self.acp_registry),
            host: process.clone(),
        });
        let pty = AgentPty {
            catalog: Arc::clone(&self.acp_registry),
            pty: Arc::clone(&self.sign_in_pty) as _,
        };
        AcpRegistryDriverEnv {
            adapter: acp.clone(),
            snapshot: self.snapshot.clone(),
            catalog: Arc::clone(&self.acp_registry) as _,
            runtimes: Arc::clone(&runtimes) as _,
            auth_runtimes: runtimes,
            pty: Some(Arc::new(pty)),
            runtime_coordinator: Some(self.acp_coordinator.clone()),
            kilo: KiloAcp::default(),
            continuation_requests: Arc::new(move |request| {
                continuation_requests.offer(request);
                ready(()).boxed()
            }),
            kilo_serve: KiloServeEnv {
                open_code: self.open_code(process),
                post_json: post_json(),
                provider_status_cache_dir: self.paths.provider_status_cache_dir.clone(),
            },
            cwd: self.paths.cwd.clone(),
        }
    }

    fn pi(&self, acp: &AcpDriverServices, process: &AcpProcessHost) -> PiDriverEnv {
        let host = open_code_host(&self.paths);
        let ports = Arc::clone(&self.ports);
        PiDriverEnv {
            adapter: PiAdapterV2DriverEnv {
                adapter: PiAdapterServices {
                    resolve_spawn: Arc::new(|command, args, environment| {
                        let options = SpawnCommandOptions {
                            env: Some(environment),
                            extend_env: None,
                            bypass_npm_shim: None,
                        };
                        Ok(resolve_spawn_command(&command, &args, &options))
                    }),
                    agent_scope: Arc::clone(&process.agent_scope),
                    host: PiProviderHost {
                        cwd: host.cwd,
                        provider_status_cache_dir: self.paths.provider_status_cache_dir.clone(),
                        resolve_attachment_path: host.resolve_attachment_path,
                        resolve_extracted_text_path: host.resolve_extracted_text_path,
                        track_agent: Some(Arc::new(move || {
                            let agent = ports.track_agent();
                            Box::new(move || drop(agent))
                        })),
                    },
                    mcp_sessions: acp.adapter.mcp_sessions.clone(),
                    log_warning: Arc::new(|message, annotations| {
                        tracing::warn!(%annotations, "{message}");
                    }),
                    timeouts: PiTimeouts::default(),
                },
                continuation_requests: self.continuation_requests.clone(),
                gateway_access: Some(self.gateway_access.clone()),
                host_environment: process.environment.clone(),
                home: process.home_directory.clone(),
            },
            snapshot: self.snapshot.clone(),
            compatibility: compatibility(),
            log_warning: Arc::new(|message, annotations| {
                tracing::warn!(%annotations, "{message}");
            }),
        }
    }

    fn open_code(&self, process: &AcpProcessHost) -> OpenCodeDriverEnv {
        let id_allocator = Arc::<IdAllocatorV2>::default();
        OpenCodeDriverEnv {
            adapter: OpenCodeAdapterV2DriverServices {
                runtime: Arc::clone(&self.open_code_runtime),
                id_allocator: Arc::clone(&id_allocator),
                host: OpenCodeProviderHost {
                    compatibility: compatibility(),
                    ..open_code_host(&self.paths)
                },
                mcp_sessions: self.mcp_sessions.clone(),
                continuation_requests: self.continuation_requests.clone(),
                log_warning: Arc::new(|message, annotations| {
                    tracing::warn!(%annotations, "{message}");
                }),
                native_event_logger: None,
                gateway_access: Some(self.gateway_access.clone()),
                server_owner: None,
                host_environment: process.environment.clone(),
                home: process.home_directory.clone(),
                platform: process.platform.clone(),
            },
            snapshot: self.snapshot.clone(),
            http_get: http_get(self.http.clone()),
            open_code2_client: OpenCode2Client::make(reqwest_http(self.http.clone())),
            id_allocator,
            log_info: Arc::new(|message, annotations| {
                tracing::info!(%annotations, "{message}");
            }),
            open_code2_adapter: None,
            service: Arc::new(LiveOpenCodeService::new(self.http.clone())),
            go_usage_url: OPENCODE_GO_USAGE_URL.to_owned(),
            sleep: Arc::clone(&self.snapshot.commands.sleep),
            keep_owner: Arc::new(close_at_exit),
        }
    }

    fn antigravity(
        &self,
        acp: &AcpDriverServices,
        process: &AcpProcessHost,
    ) -> AntigravityDriverEnv {
        let continuation_requests = self.continuation_requests.clone();
        AntigravityDriverEnv {
            installation: Arc::new(|| {
                async { provider_install::host()?.antigravity_runtime().await }.boxed()
            }),
            acp: acp.clone(),
            snapshot: self.snapshot.clone(),
            profile: AntigravityProfileServices {
                host: HostProcess {
                    environment: process.environment.clone(),
                    ..HostProcess::current()
                },
                own_browser_helper: true,
                home_directory: process.home_directory.clone(),
                ..AntigravityProfileServices::current()
            },
            run_usage_command: live_antigravity_usage_command(),
            current_model_catalog: Arc::new(|| {
                layer_model_catalog(model_manifest::make().ok()?, now_millis).current("antigravity")
            }),
            refresh_model_catalog: Arc::new(refresh_model_catalog),
            continuation_requests: Some(Arc::new(move |request| {
                continuation_requests.offer(request);
                ready(()).boxed()
            })),
            branch_names: Arc::new(GitBranchNames),
            scope: self.scope.clone(),
        }
    }

    fn claude(&self, process: AcpProcessHost) -> ClaudeDriverEnv {
        let host_environment = process.environment.clone().into_iter().collect();
        let host = NodeClaudeHost {
            node: Arc::clone(&self.node),
            process,
            mcp_sessions: self.mcp_sessions.clone(),
            continuation_requests: self.continuation_requests.clone(),
            base_dir: self.paths.base_dir.clone(),
            attachments_dir: self.paths.attachments_dir.clone(),
            native_events: None,
            ports: Arc::clone(&self.ports),
        };
        let adapter = claude_adapter_env(host, Arc::new(LocalHistory));
        let http_client = Arc::clone(&self.snapshot.http_client);
        ClaudeDriverEnv {
            snapshot: self.snapshot.clone(),
            probe_host: Arc::clone(&self.claude_probe_host),
            host_environment,
            state_dir: self.paths.state_dir.clone(),
            current_model_catalog: Arc::new(|| {
                layer_model_catalog(model_manifest::make().ok()?, now_millis).current("claudeAgent")
            }),
            refresh_model_catalog: Arc::new(refresh_model_catalog),
            resolve_settings: Arc::clone(&adapter.resolve_settings),
            connect_probe: live_connect_claude_probe(),
            maintenance: Arc::new(move |binary_path, environment| {
                make_claude_maintenance_resolution(
                    Arc::new(HostResolverServices),
                    Arc::clone(&http_client),
                    Some(binary_path),
                    Some(environment),
                )
            }),
            reset_credits: Arc::clone(&self.reset_credits),
            reset_credits_http: Arc::new(ReqwestClaudeHttpClient),
            text_generation: self.text_generation.clone(),
            create_claude_adapter_v2: create_claude_adapter_v2(adapter),
        }
    }

    fn cursor(&self, process: &AcpProcessHost) -> CursorDriverEnv {
        let host = open_code_host(&self.paths);
        let secrets = Arc::clone(&self.secrets);
        let runner = node_cursor::runner_over(
            self.js_helper.resolver(Sdk::Cursor),
            Arc::clone(&process.agent_scope),
            process.process_watch.clone(),
            process.environment.clone(),
            None,
        );
        CursorDriverEnv {
            state_dir: self.paths.state_dir.clone(),
            make_cursor_credential_store: Arc::new(move |instance_id, legacy_file| {
                let credentials = credentials(&secrets, CURSOR_DRIVER_KIND, instance_id);
                cursor_credential_store_over(credentials, instance_id, legacy_file)
            }),
            adapter: CursorAdapterServices {
                log_warning: Arc::new(|message, annotations| {
                    tracing::warn!(%annotations, "{message}");
                }),
                ..CursorAdapterServices::new(
                    runner,
                    CursorProviderHost {
                        base_dir: host.base_dir,
                        resolve_attachment_path: host.resolve_attachment_path,
                        resolve_extracted_text_path: host.resolve_extracted_text_path,
                    },
                    self.mcp_sessions.clone(),
                    self.continuation_requests.clone(),
                    Arc::new(t3_orchestration_prompt),
                )
            },
            snapshot: self.snapshot.clone(),
            cursor_sdk_catalog: server_cursor_sdk_catalog::layer(
                outbound_client::client(),
                &process.environment,
            ),
            login: Some(cursor_login::login(&process.environment)),
            text_generation_sdk: Arc::new(TextsInWorker),
            read_cursor_usage_limits: live_cursor_usage_limits(),
            host_environment: process.environment.clone(),
            home: process.home_directory.clone(),
            log_warning: Arc::new(|message, cause| tracing::warn!(cause, "{message}")),
        }
    }

    fn muse(&self, process: &AcpProcessHost) -> MuseDriverEnv {
        let host = open_code_host(&self.paths);
        let continuation_requests = self.continuation_requests.clone();
        let workers = MuseWorkers::new(
            self.js_helper.resolver(Sdk::Muse),
            Arc::clone(&process.agent_scope),
            process.process_watch.clone(),
            process.environment.clone(),
        );
        MuseDriverEnv {
            adapter: MuseAdapterServices::new(
                MuseProviderHost {
                    cwd: host.cwd,
                    base_dir: host.base_dir,
                    resolve_attachment_path: host.resolve_attachment_path,
                    resolve_extracted_text_path: host.resolve_extracted_text_path,
                },
                self.mcp_sessions.clone(),
                Arc::clone(&process.agent_scope),
            ),
            snapshot: self.snapshot.clone(),
            create_host: host_maker(&workers),
            native_event_logger: None,
            continuation_requests: Arc::new(move |request| {
                continuation_requests.offer(request);
                ready(()).boxed()
            }),
            host_environment: process.environment.clone(),
            home: process.home_directory.clone(),
        }
    }

    fn codex(&self, process: &AcpProcessHost) -> CodexDriverEnv {
        let (client_factory, watch_command_stops) =
            codex_processes(&self.ports, Arc::clone(&process.agent_scope), None);
        let owners = self.chat_gpt.owners();
        let access = owned_chat_gpt_access(Arc::clone(&owners));
        codex_driver_env(CodexDriverServices {
            adapter: CodexAdapterV2DriverEnv {
                codex: CodexProviderServices {
                    open_app_server: open_codex_app_server(),
                    commands: self.snapshot.commands.clone(),
                    home: process.home_directory.clone(),
                    now_ms: Arc::new(now_millis),
                    now_iso: Arc::new(now_iso),
                },
                host_environment: process.environment.clone(),
                platform: process.platform.clone(),
                gateway: Some(Arc::new(CodexGateway(self.gateway_access.clone()))),
                client_factory,
                mcp_sessions: self.mcp_sessions.clone(),
                base_dir: self.paths.base_dir.clone(),
                attachments_dir: self.paths.attachments_dir.clone(),
                provider_status_cache_dir: self.paths.provider_status_cache_dir.clone().into(),
                id_allocator: IdAllocatorV2::default(),
                continuation_requests: self.continuation_requests.clone(),
                watch_command_stops,
            },
            snapshot: self.snapshot.clone(),
            refresh_model_catalog: Arc::new(refresh_model_catalog),
            current_model_catalog: Arc::new(|| {
                layer_model_catalog(model_manifest::make().ok()?, now_millis).current("codex")
            }),
            reset_credits: Arc::clone(&self.reset_credits),
            compatibility: Arc::new(|version| {
                let manifest = BUNDLED_MODEL_MANIFEST.as_ref().ok()?;
                provider_compatibility(manifest, "codex", Some(version))
            }),
            text_generation: self.text_generation.clone(),
            managed_runtime: CodexManagedRuntimeServices {
                installation: Arc::new(ManagedCodex),
                broker: Arc::new(CodexManagedTokenBroker::make(&self.environment_id, access)),
                auth: owners,
                environment_id: self.environment_id.clone(),
                // This program answers the token helper's argument itself, with no script before it.
                host_process: HostProcess {
                    environment: process.environment.clone(),
                    is_executable: true,
                    ..HostProcess::current()
                },
                home: process.home_directory.clone(),
                state_dir: self.paths.state_dir.clone(),
            },
        })
    }
}

/// The worker writes the texts of Cursor, so nothing asks for its SDK here.
struct TextsInWorker;

const NO_SDK: &str = "The Cursor SDK runs in a process of its own.";

impl CursorTextGenerationSdk for TextsInWorker {
    fn load(&self) -> Result<Arc<dyn TextGenerationAgents>, Value> {
        Err(json!(NO_SDK))
    }

    fn open_store(
        &self,
        _workspace_ref: String,
        _state_root: String,
    ) -> BoxFuture<'static, Result<Arc<dyn TextGenerationStore>, Value>> {
        ready(Err(json!(NO_SDK))).boxed()
    }
}

fn compatibility() -> Arc<ProviderCompatibilityLookup> {
    Arc::new(|driver, version| {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref().ok()?;
        let advisory = provider_compatibility(manifest, driver, Some(version))?;
        Some(CompatibilityAdvisory {
            status: advisory.status,
            recommended_version: advisory.recommended_version,
            recommended_range: advisory.recommended_range,
        })
    })
}

fn refresh_model_catalog() {
    if let Ok(manifest) = model_manifest::make() {
        layer_model_catalog(manifest, now_millis).refresh_in_background();
    }
}

/// The Codex that [`provider_install`] downloads for ChatGPT sign-ins. It takes its installs over
/// only after the providers are made.
struct ManagedCodex;

type Installed = BoxFuture<'static, Result<CodexExecutable, CodexInstallationError>>;

async fn managed_codex() -> Result<Arc<CodexInstallation>, CodexInstallationError> {
    let installed = match provider_install::host() {
        Some(installs) => installs.codex_runtime().await,
        None => None,
    };
    installed.ok_or_else(|| CodexInstallationError {
        operation: "resolve".to_owned(),
        detail: "The Codex installation is not ready yet. Try again.".to_owned(),
        cause: None,
    })
}

impl ManagedCodexInstallation for ManagedCodex {
    fn resolve(&self) -> Installed {
        async { ManagedCodexInstallation::resolve(&managed_codex().await?).await }.boxed()
    }

    fn acquire(&self, scope: ProviderAuthScope) -> Installed {
        async move { ManagedCodexInstallation::acquire(&managed_codex().await?, scope).await }
            .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator;
    use ortres_provider::provider_core::server_provider_continuation_requests;
    use ortres_provider::provider_core::server_snapshot::ServerProvider;
    use ortres_provider::server_mcp_provider_sessions;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::preview::port_scanner::testkit::Host;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
        DesktopShellEnvironmentSnapshot, make_desktop_shell_environment_updates,
    };
    use crate::without_node::new_database;

    /// Over a `home` with a `userdata` folder and an `empty` one, which is all of PATH.
    fn inputs(home: &Path, file: &Value) -> Inputs {
        let state_dir = home.join("userdata");
        std::fs::write(state_dir.join("settings.json"), file.to_string()).unwrap();
        let database = state_dir.join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let settings = SettingsService::open(&state_dir, database).unwrap();
        let folder = |name: &str| home.join(name).to_str().unwrap().to_owned();
        let environment = ["PATH", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"]
            .map(|name| (name.to_owned(), folder("empty")));
        Inputs {
            node: Arc::default(),
            settings,
            secrets: Arc::new(crate::server_secret_resolver::make(
                Vec::new(),
                HashMap::new,
            )),
            credentials: ThreadCredentials::new(
                Arc::new(|| ready(None).boxed()),
                Arc::new(|_| ready(None).boxed()),
                Arc::new(Vec::new),
            ),
            ports: Host::new("linux").discover().0,
            should_run_scope_work: Arc::new(|_| ready(false).boxed()),
            mcp_sessions: server_mcp_provider_sessions::make(),
            continuation_requests: server_provider_continuation_requests::layer(),
            chat_gpt: OwnChatGpt::offline(Arc::new(
                ServerSecretStore::open(state_dir.join("secrets")).unwrap(),
            )),
            acp_registry: Arc::new(Catalog::new(home).unwrap()),
            acp_coordinator: server_acp_registry_runtime_coordinator::make(),
            paths: ProviderHostPaths {
                cwd: folder("empty"),
                base_dir: folder("."),
                state_dir: folder("userdata"),
                provider_status_cache_dir: folder("caches"),
                attachments_dir: folder("userdata/attachments"),
            },
            environment: HashMap::from(environment),
            home: folder("empty"),
            shell: (ShellEnvironment::default(), watch::channel(0).1),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn finds_a_program_once_the_desktop_sends_its_path() {
        use std::os::unix::fs::PermissionsExt as _;

        let home = tempfile::tempdir().unwrap();
        for folder in ["userdata", "empty", "bin"] {
            std::fs::create_dir(home.path().join(folder)).unwrap();
        }
        let program = home.path().join("bin").join("grok");
        std::fs::write(&program, "#!/bin/sh\necho 1.0.0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = json!({ "providerInstances": {
            "grok": { "driver": "grok", "enabled": true },
        } });
        let shell = ShellEnvironment::default();
        let updates = make_desktop_shell_environment_updates(Arc::default(), shell.applier());
        let inputs = Inputs {
            shell: (shell, updates.path_changes()),
            ..inputs(home.path(), &file)
        };
        let scope = Scope::default();
        let providers = start(inputs, &scope).await.unwrap();
        let installed = |listed: &[ServerProvider]| {
            let mut listed = listed.iter().map(|provider| json!(provider));
            listed.any(|listed| listed["instanceId"] == "grok" && listed["installed"] == true)
        };
        assert!(!installed(&providers.registry.refresh(None).await));
        let mut changes = providers.registry.stream_changes();

        // What this process has stays behind it, for the tests that share it.
        let inherited = std::env::var("PATH").unwrap_or_default();
        let path = format!("{}:{inherited}", home.path().join("bin").display());
        updates.apply(&DesktopShellEnvironmentSnapshot {
            version: 1,
            discovered: true,
            platform: host_process::platform().to_owned(),
            environment: HashMap::from([("PATH".to_owned(), Some(path))]),
        });

        let found = async {
            while let Some(listed) = changes.next().await {
                if installed(&listed) {
                    return true;
                }
            }
            false
        };
        let found = tokio::time::timeout(std::time::Duration::from_secs(60), found).await;
        scope.close().await;
        assert_eq!(found, Ok(true));
    }

    /// No agent is installed: what a probe could find is only on a PATH with nothing on it.
    #[tokio::test]
    async fn lists_the_providers_of_the_settings() {
        let home = tempfile::tempdir().unwrap();
        let state_dir = home.path().join("userdata");
        let empty = home.path().join("empty");
        for folder in [&state_dir, &empty] {
            std::fs::create_dir(folder).unwrap();
        }
        let off = |driver: &str| json!({ "driver": driver, "enabled": false });
        let mut managed = off("codex");
        managed["config"] = json!({ "setupMode": "managed" });
        let on = |driver: &str| json!({ "driver": driver, "enabled": true });
        let file = json!({ "providerInstances": {
            "codex": off("codex"),
            "codex_work": managed.clone(),
            "claudeAgent": off("claudeAgent"),
            "grok": off("grok"),
            "opencode": off("opencode"),
            "antigravity": off("antigravity"),
            "noname": off("noname"),
            "cursor": on("cursor"),
            "muse": on("muse"),
            "cursor_off": off("cursor"),
            "muse_off": off("muse"),
            "agent": { "driver": "acpRegistry", "enabled": false, "config": { "agentId": "agent" } },
        } });
        let inputs = inputs(home.path(), &file);
        let scope = Scope::default();
        let providers = start(inputs, &scope).await.unwrap();
        let mut listed: Vec<(String, bool, String)> = Vec::new();
        let mut names: HashMap<String, String> = HashMap::new();
        for provider in providers.registry.get_providers().await {
            let provider = json!(provider);
            let text = |name: &str| provider[name].as_str().unwrap_or_default().to_owned();
            let enabled = provider["enabled"] == true;
            names.insert(text("instanceId"), text("displayName"));
            listed.push((text("instanceId"), enabled, text("unavailableReason")));
        }
        scope.close().await;
        listed.retain(|(id, _, _)| file["providerInstances"].get(id).is_some());
        listed.sort();
        let of =
            |id: &str, enabled: bool, reason: &str| (id.to_owned(), enabled, reason.to_owned());
        assert_eq!(
            listed,
            [
                of("agent", false, ""),
                of("antigravity", false, ""),
                of("claudeAgent", false, ""),
                of("codex", false, ""),
                of("codex_work", false, ""),
                of("cursor", true, ""),
                of("cursor_off", false, ""),
                of("grok", false, ""),
                of("muse", true, ""),
                of("muse_off", false, ""),
                of("noname", false, ""),
                of("opencode", false, ""),
            ]
        );
        assert_eq!(names["cursor_off"], "Cursor");
        assert_eq!(names["muse_off"], "Muse Code");
    }
}

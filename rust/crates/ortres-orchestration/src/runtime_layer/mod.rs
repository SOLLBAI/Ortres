#![allow(dead_code)]

//! The composition root of the orchestration runtime: `layer` of
//! `apps/server/src/orchestration-v2/runtimeLayer.ts`.
//!
//! [`RuntimeStores::open`] builds what sits directly on the database, which the host's own
//! services (projects, scheduled tasks) write through too. [`layer`] builds every service over it
//! from the host's [`HostPorts`]. Nothing runs effects until [`OrchestrationRuntime::effect_worker`]
//! is started, so a host can recover first, as `serverRuntimeStartup.ts` does.

use std::sync::Arc;

use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_id_allocator::allocate::{self, EventInput};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_handoff_budget::handoff_token_cap_config;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_projection_wire::project_turn_item_for_detail;
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use ortres_store::tool_output_attachments::thread_html_render_attachment_ids;
use serde_json::Value;

use crate::checkpoint_capture_service::CheckpointCaptureServiceV2Shape;
use crate::checkpoint_rollback_service::service::{
    self as checkpoint_rollback, IsManagedWorktreePath, RollbackCheckpoints, RollbackGit,
    RollbackServices, RollbackTaskFolders, RollbackWorkspace,
};
use crate::command_output_hub::{CommandOutputHub, HubDeps};
use crate::context_handoff_service::make_context_handoff_service;
use crate::effect_worker::{EffectExecutorServices, EffectWorker, layer_executor};
use crate::event_sink::EventSinkStreamError;
use crate::event_sink::sql_context::{self, EventSinkOptions, SqlEventSink};
use crate::legacy_legacy_v1_thread_importer::chunks::{self, LegacyV1ThreadImporter};
use crate::orchestrator::{
    self, OrchestratorServices, OrchestratorV2, OutputSchemas, RenderAttachmentIds, TaskFolders,
};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2;
use crate::provider_event_ingestor::normalize::{
    self, GetInstance, ProviderEventIngestorServices, ResolveBranchName, UsageLimitResetAt,
};
use crate::provider_runtime_recovery_service::{
    self as provider_runtime_recovery, ProviderRuntimeRecoveryService,
    ProviderRuntimeRecoveryServices,
};
use crate::provider_session_manager::{
    self, HostFileSystem, ProviderSessionClock, ProviderSessionHostResources,
    ProviderSessionInstallationGate, ProviderSessionManagerV2,
    ProviderSessionManagerV2LayerOptions, ProviderSessionManagerV2Services,
    ProviderSessionManagerV2Shape, ProviderSessionMcpRegistry, ProviderSessionProjects,
    ProviderSessionTeams,
};
use crate::provider_turn_control_service::{
    self as provider_turn_control, ProjectComposerContextForProvider, ProviderTurnControlServices,
};
use crate::provider_turn_start_service::{
    self as provider_turn_start, ProviderTurnStartAuth, ProviderTurnStartInferenceServers,
    ProviderTurnStartLeases, ProviderTurnStartProjects, ProviderTurnStartProviders,
    ProviderTurnStartServices, ProviderTurnStartSetupScripts, ProviderTurnStartWorktrees,
};
use crate::resource_cleanup_service::{self, ResourceOwners};
use crate::run_execution_service::{
    self as run_execution, RunExecutionAgentProfiles, RunExecutionCheckpoints,
    RunExecutionMcpAppModelContext, RunExecutionMcpSessions, RunExecutionPreviewAgentActivity,
    RunExecutionServerSettings, RunExecutionServices,
};
use crate::run_finalization_service::{
    self as run_finalization, RunFinalizationCaches, RunFinalizationObserver,
    RunFinalizationProjects, RunFinalizationVcsStatus,
};
use crate::runtime_policy::{self, ManagedRuntimeCeiling, RuntimePolicySources};
use crate::runtime_request_service;
use crate::sql_client::{Clock, SqlClient};
use crate::thread_command_executor::{self, ThreadCommandExecutor};
use crate::thread_find::{ReadIndex, ThreadFind};
use crate::thread_management_service::{
    self as thread_management, ThreadManagementService, ThreadManagementServices,
    ThreadWorktreeRestore,
};
use crate::thread_title_regeneration_service::{
    self as thread_title_regeneration, ThreadTitleRegenerationServices, TitleGeneration,
};
use crate::thread_viewers::{self, ThreadViewers};

mod adapters;
mod client_commands;
mod client_launch;
mod client_message_fields;
mod client_shell;
mod client_thread;
mod lifecycle;
mod skipped_threads;
#[cfg(test)]
mod tests;

pub use client_commands::{
    ClientCommandError, dispatch_for_client, is_client_command, is_client_launch,
    is_preparation_retry, launches_with_sign_out_prompt, refused_agent_profile, retry_for_client,
    sends_provider_sign_out_prompt,
};
pub use client_launch::launch_for_client;
pub use client_message_fields::named_attachments;
pub use client_shell::{ProjectIdentity, ShellProjects, ShellSubscription};
pub use client_thread::{ThreadItems, ThreadSubscription};
pub use lifecycle::{RunningWorkers, StartError};

/// What sits directly on the database. One value of this owns the orchestration tables: every
/// write goes through its `sql`.
#[derive(Clone)]
pub struct RuntimeStores {
    pub sql: SqlClient,
    pub event_sink: Arc<SqlEventSink>,
    pub thread_viewers: Arc<ThreadViewers>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub command_output: Arc<CommandOutputHub>,
    pub legacy_importer: Arc<LegacyV1ThreadImporter>,
    pub change_request_hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    pub clock: Arc<dyn ProviderSessionClock>,
}

impl RuntimeStores {
    /// Call it inside a tokio runtime: the event sink starts a worker task.
    pub fn open(
        sql: SqlClient,
        change_request_hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
        clock: Arc<dyn ProviderSessionClock>,
        batch_provider_commits: bool,
    ) -> Self {
        let now = clock_now(&clock);
        let thread_viewers = Arc::new(thread_viewers::layer());
        let viewers = Arc::clone(&thread_viewers);
        let event_sink = Arc::new(sql_context::layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::clone(&change_request_hosts),
                now: Arc::clone(&now),
                batch_provider_commits,
                is_viewed: Arc::new(move |thread_id| viewers.is_viewed(thread_id)),
            },
        ));
        let command_output = HubDeps::new(Arc::clone(&event_sink), sql.clone());
        let legacy_importer = chunks::layer(
            sql.clone(),
            Arc::clone(&event_sink),
            Arc::clone(&change_request_hosts),
            now,
        );
        Self {
            sql,
            event_sink,
            thread_viewers,
            thread_commands: Arc::new(thread_command_executor::layer()),
            command_output: Arc::new(CommandOutputHub::new(command_output)),
            legacy_importer: Arc::new(legacy_importer),
            change_request_hosts,
            clock,
        }
    }
}

fn clock_now(clock: &Arc<dyn ProviderSessionClock>) -> Clock {
    let clock = Arc::clone(clock);
    Arc::new(move || clock.now())
}

/// Builds `ProviderAuthService`, which reads the live sessions that [`layer`] builds.
pub type MakeProviderAuth = Box<
    dyn FnOnce(Arc<dyn ProviderSessionManagerV2Shape>) -> Arc<dyn ProviderTurnStartAuth> + Send,
>;

/// What the runtime needs of the server around it.
pub struct HostPorts {
    pub provider_adapters: Arc<dyn ProviderAdapterRegistryV2>,
    pub get_provider_instance: GetInstance,
    pub provider_registry: Arc<dyn ProviderTurnStartProviders>,
    pub make_provider_auth: MakeProviderAuth,
    pub installation_gate: Arc<dyn ProviderSessionInstallationGate>,
    pub usage_limit_reset_at: UsageLimitResetAt,
    pub inference_servers: Arc<dyn ProviderTurnStartInferenceServers>,
    /// `InferenceServerRegistry.routesAlike`.
    pub routes_alike: fn(&Value, &Value) -> bool,

    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    /// `serverSettings.managedPolicy`, which is fixed for the server's life.
    pub managed_policy: Option<ManagedRuntimeCeiling>,
    pub runtime_policy_sources: Arc<dyn RuntimePolicySources>,
    pub output_schemas: Arc<dyn OutputSchemas>,

    pub mcp_session_registry: Arc<dyn ProviderSessionMcpRegistry>,
    /// The sessions that the adapters read their MCP configuration from.
    pub mcp_provider_sessions: McpProviderSessions,
    pub active_mcp_threads: Arc<dyn RunExecutionMcpSessions>,
    pub mcp_app_model_context: Arc<dyn RunExecutionMcpAppModelContext>,

    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub agent_profiles: Arc<dyn RunExecutionAgentProfiles>,
    pub preview_agent_activity: Arc<dyn RunExecutionPreviewAgentActivity>,
    pub host_resources: Arc<dyn ProviderSessionHostResources>,
    pub session_projects: Arc<dyn ProviderSessionProjects>,
    pub team_workspaces: Arc<dyn ProviderSessionTeams>,
    pub session_options: ProviderSessionManagerV2LayerOptions,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,

    pub baseline_checkpoints: Arc<dyn RunExecutionCheckpoints>,
    pub checkpoint_capture: Arc<dyn CheckpointCaptureServiceV2Shape>,
    pub rollback_checkpoints: Arc<dyn RollbackCheckpoints>,
    pub rollback_git: Arc<dyn RollbackGit>,
    pub rollback_task_folders: Arc<dyn RollbackTaskFolders>,
    pub rollback_workspace: Arc<dyn RollbackWorkspace>,
    pub is_managed_worktree_path: IsManagedWorktreePath,

    pub turn_start_leases: Arc<dyn ProviderTurnStartLeases>,
    pub turn_start_projects: Arc<dyn ProviderTurnStartProjects>,
    pub turn_start_worktrees: Arc<dyn ProviderTurnStartWorktrees>,
    pub setup_scripts: Arc<dyn ProviderTurnStartSetupScripts>,
    /// The same recreations as `turn_start_worktrees` takes.
    pub worktree_restore: Arc<dyn ThreadWorktreeRestore>,
    pub task_folders: Arc<dyn TaskFolders>,

    pub finalization_caches: Arc<dyn RunFinalizationCaches>,
    pub vcs_status: Arc<dyn RunFinalizationVcsStatus>,
    pub finalization_projects: Arc<dyn RunFinalizationProjects>,
    pub resolve_branch_name: ResolveBranchName,
    pub canonicalize_git_cafe_pull_request_url: Arc<dyn Fn(&str) -> String + Send + Sync>,

    pub title_generation: Arc<dyn TitleGeneration>,
    pub resource_owners: Arc<dyn ResourceOwners>,
    pub attachments_dir: String,
    /// `projectComposerContextForProvider` of `packages/shared`.
    pub project_composer_context_for_provider: ProjectComposerContextForProvider,
    pub read_timeline_index: ReadIndex,
    /// `process.cwd()`.
    pub cwd: String,
    /// Names this process on the effects it claims.
    pub worker_id: String,
}

/// The running services. Dropping it ends the orchestrator's reactions and drops live sessions;
/// call [`ProviderSessionManagerV2::close_layer`] first to let them close.
pub struct OrchestrationRuntime {
    pub stores: RuntimeStores,
    pub orchestrator: Arc<OrchestratorV2>,
    pub threads: Arc<ThreadManagementService>,
    pub provider_sessions: Arc<ProviderSessionManagerV2>,
    pub effect_worker: Arc<EffectWorker>,
    pub recovery: Arc<ProviderRuntimeRecoveryService>,
}

/// `layer`. The orchestrator reacts to the events stored after this call.
#[allow(clippy::too_many_lines)]
pub async fn layer(
    stores: RuntimeStores,
    host: HostPorts,
) -> Result<OrchestrationRuntime, EventSinkStreamError> {
    let RuntimeStores {
        sql,
        event_sink,
        thread_commands,
        change_request_hosts,
        clock,
        ..
    } = &stores;
    let now = clock_now(clock);
    let ids = Arc::new(IdAllocatorV2::default());
    let render_attachment_ids: RenderAttachmentIds = Arc::new(thread_html_render_attachment_ids);
    let runtime_policy = runtime_policy::from_project_store(
        host.runtime_policy_sources,
        host.managed_policy.clone(),
    );
    let context_handoffs = make_context_handoff_service::layer(ids.clone());

    let ingestor = Arc::new(normalize::layer(ProviderEventIngestorServices {
        event_sink: event_sink.clone(),
        projections: sql.clone(),
        resolve_branch_name: host.resolve_branch_name,
        thread_commands: Arc::clone(thread_commands),
        agent_scope: Arc::clone(&host.agent_scope),
        get_instance: host.get_provider_instance,
        usage_limit_reset_at: host.usage_limit_reset_at,
        now: Arc::clone(&now),
    }));

    let session_manager = Arc::new(provider_session_manager::layer_with_options(
        ProviderSessionManagerV2Services {
            registry: Arc::clone(&host.provider_adapters),
            file_system: Arc::new(HostFileSystem),
            mcp_session_registry: host.mcp_session_registry,
            routes_alike: host.routes_alike,
            mcp_sessions: host.mcp_provider_sessions,
            server_settings: Some(Arc::clone(&host.server_settings)),
            project_service: Some(host.session_projects),
            team_workspaces: Some(host.team_workspaces),
            event_sink: event_sink.clone(),
            command_output: Arc::clone(&stores.command_output),
            provider_event_ingestor: ingestor.clone(),
            projection_store: sql.clone(),
            agent_scope: Arc::clone(&host.agent_scope),
            installation_gate: host.installation_gate,
            host_resources: Some(host.host_resources),
            clock: Arc::clone(clock),
        },
        host.session_options,
    ));
    let sessions: Arc<dyn ProviderSessionManagerV2Shape> = session_manager.clone();
    let provider_auth = (host.make_provider_auth)(Arc::clone(&sessions));

    let observer: Arc<dyn RunFinalizationObserver> = Arc::new(run_finalization::layer_observer(
        host.finalization_caches,
        host.vcs_status,
        Arc::new(sql.clone()),
        host.finalization_projects,
    ));
    let run_execution = Arc::new(run_execution::layer(RunExecutionServices {
        checkpoint_service: host.baseline_checkpoints,
        event_sink: event_sink.clone(),
        provider_event_ingestor: ingestor,
        server_settings: Arc::clone(&host.server_settings),
        mcp_app_model_context: Arc::clone(&host.mcp_app_model_context),
        agent_profiles: host.agent_profiles,
        preview_agent_activity: host.preview_agent_activity,
        mcp_sessions: host.active_mcp_threads,
        turn_item_positions: Arc::new(sql.clone()),
        finalization_observer: Arc::clone(&observer),
        thread_commands: Arc::clone(thread_commands),
        now: Arc::clone(&now),
    }));
    let token_cap = std::env::var("ORTRES_CONTEXT_HANDOFF_TOKEN_CAP").ok();
    let turn_start = provider_turn_start::layer(ProviderTurnStartServices {
        event_sink: event_sink.clone(),
        context_handoff_service: Arc::clone(&context_handoffs),
        leases: host.turn_start_leases,
        projects: host.turn_start_projects,
        setup_scripts: host.setup_scripts,
        provider_auth,
        projections: Arc::new(sql.clone()),
        records: Arc::new(sql.clone()),
        provider_sessions: Arc::clone(&sessions),
        run_execution,
        runtime_policy: Arc::clone(&runtime_policy),
        server_settings: Arc::clone(&host.server_settings),
        inference_servers: Some(host.inference_servers),
        provider_registry: Some(host.provider_registry),
        worktrees: host.turn_start_worktrees,
        turn_item_positions: Arc::new(sql.clone()),
        project_composer_context_for_provider: Arc::clone(
            &host.project_composer_context_for_provider,
        ),
        handoff_token_cap: handoff_token_cap_config(token_cap.as_deref()),
        now: Arc::clone(&now),
    });
    let turn_control = provider_turn_control::layer(ProviderTurnControlServices {
        event_sink: event_sink.clone(),
        projections: Arc::new(sql.clone()),
        sessions: Arc::clone(&sessions),
        mcp_app_model_context: host.mcp_app_model_context,
        project_composer_context_for_provider: host.project_composer_context_for_provider,
        clock: Arc::clone(clock),
    });
    let rollback_now = Arc::clone(&now);
    let rollback = checkpoint_rollback::layer(RollbackServices {
        sql: sql.clone(),
        events: event_sink.clone(),
        sessions: Arc::clone(&sessions),
        runtime_policy: Arc::clone(&runtime_policy),
        checkpoints: host.rollback_checkpoints,
        git: host.rollback_git,
        task_folders: host.rollback_task_folders,
        workspace: host.rollback_workspace,
        is_managed_worktree_path: Arc::clone(&host.is_managed_worktree_path),
        thread_commands: Arc::clone(thread_commands),
        allocate_event: Arc::new(|thread_id| {
            Ok(allocate::event(EventInput {
                thread_id: Some(thread_id),
                ..EventInput::default()
            }))
        }),
        now: Arc::new(move || format_iso_millis(rollback_now())),
    });
    let finalization =
        run_finalization::layer(host.checkpoint_capture, Arc::new(sql.clone()), observer);

    let orchestrator = Arc::new(
        orchestrator::layer(OrchestratorServices {
            sql: sql.clone(),
            event_sink: Arc::clone(event_sink),
            id_allocator: ids,
            thread_dispatch: Arc::clone(thread_commands),
            provider_adapters: Arc::clone(&host.provider_adapters),
            provider_sessions: Arc::new(Arc::clone(&sessions)),
            context_handoff_service: context_handoffs,
            runtime_policy,
            server_settings: Arc::clone(&host.server_settings),
            managed_policy: host.managed_policy,
            task_folder_store: host.task_folders,
            is_managed_worktree_path: host.is_managed_worktree_path,
            continuation_requests: host.continuation_requests,
            output_schemas: Arc::clone(&host.output_schemas),
            change_request_hosts: Arc::clone(change_request_hosts),
            canonicalize_git_cafe_pull_request_url: host.canonicalize_git_cafe_pull_request_url,
            checkpoint_restore_safety: Arc::new(sql.clone()),
            clock: Arc::clone(clock),
            render_attachment_ids: Arc::clone(&render_attachment_ids),
            thread_find: ThreadFind::new(sql.clone(), host.read_timeline_index),
            cwd: host.cwd,
        })
        .await?,
    );
    let threads = Arc::new(thread_management::layer(ThreadManagementServices {
        orchestrator: Arc::clone(&orchestrator),
        thread_dispatch: Arc::clone(thread_commands),
        sessions: Arc::clone(&sessions),
        agent_scope: host.agent_scope,
        legacy_importer: stores.legacy_importer.clone(),
        server_settings: Arc::clone(&host.server_settings),
        receipts: Arc::new(sql.clone()),
        worktree_restore: host.worktree_restore,
        output_schemas: host.output_schemas,
        change_request_hosts: Arc::clone(change_request_hosts),
        clock: Arc::clone(clock),
        project_turn_item_for_detail: Arc::new(project_turn_item_for_detail),
    }));
    let effect_threads = Arc::new(adapters::Threads(Arc::clone(&threads)));
    let titles = thread_title_regeneration::layer(ThreadTitleRegenerationServices {
        thread_records: effect_threads.clone(),
        thread_dispatch: effect_threads.clone(),
        projects: Arc::new(sql.clone()),
        server_settings: Arc::clone(&host.server_settings),
        text_generation: host.title_generation,
        clock: Arc::clone(clock),
    });

    let executor = layer_executor(EffectExecutorServices {
        threads: effect_threads,
        settings: Arc::clone(&host.server_settings),
        native_threads: Arc::new(adapters::NativeThreads(Arc::clone(&host.provider_adapters))),
        provider_adapters: host.provider_adapters,
        provider_sessions: Arc::clone(&sessions),
        provider_turn_control: Arc::new(turn_control),
        provider_turn_start: Arc::new(adapters::TurnStarts(Arc::new(turn_start))),
        runtime_requests: Arc::new(runtime_request_service::layer(
            Arc::new(sql.clone()),
            sessions,
        )),
        checkpoint_rollback: Arc::new(rollback),
        run_finalization: Arc::new(finalization),
        resource_cleanup: resource_cleanup_service::layer(
            host.resource_owners,
            host.attachments_dir,
        ),
        attachments: Arc::new(adapters::Attachments {
            sql: sql.clone(),
            render_attachment_ids,
        }),
        thread_titles: Arc::new(adapters::ThreadTitles(titles)),
        now: Arc::clone(&now),
    });
    let effect_worker = EffectWorker::new(
        event_sink.effect_outbox.clone(),
        Arc::new(executor),
        host.worker_id,
        Arc::clone(&now),
    );
    let recovery = provider_runtime_recovery::layer(ProviderRuntimeRecoveryServices {
        settings: host.server_settings,
        projections: Arc::new(sql.clone()),
        event_sink: event_sink.clone(),
        outbox: event_sink.effect_outbox.clone(),
        now,
    });
    Ok(OrchestrationRuntime {
        orchestrator,
        threads,
        provider_sessions: session_manager,
        effect_worker: Arc::new(effect_worker),
        recovery: Arc::new(recovery),
        stores,
    })
}

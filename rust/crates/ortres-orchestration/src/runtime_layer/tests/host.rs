//! A host for the runtime. What no case reaches panics.

use std::collections::HashMap;
use std::future::ready;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::provider_core::server_text_generation_operations::ThreadTitleGenerationResult;
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options;
use ortres_provider::server_mcp_provider_sessions;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::agent_scope::AgentScope;
use ortres_shared::server_settings::{ModelSelection, ServerSettings};
use serde_json::{Value, json};

use super::super::*;
use crate::checkpoint_capture_service::{
    self, CaptureCheckpoints, CaptureExecuteInput, CaptureInput, CaptureRepositoryInput,
    CaptureServices, CapturedRepository, CheckpointCaptureExecutionError,
    CheckpointCaptureServiceV2, MaterializeBaselineInput,
};
use crate::checkpoint_rollback_service::RollbackTaskFolder;
use crate::checkpoint_rollback_service::service::{RecreateCheckout, Rollback};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::world::services::{
    WorldOutputSchemas, WorldProjects, canonicalize_git_cafe_pull_request_url,
};
use crate::provider_adapter_registry;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::normalize::{ProviderInstanceSnapshot, no_usage_limit_reset};
use crate::provider_session_manager::{
    InferenceCaller, IssueMcpCredentialInput, OpenedSession, ResolvedMcpCredential,
};
use crate::provider_turn_start_service::{
    RecreatedWorktree, ServedContextWindow, SetupScriptInput, StartedSetupScript,
    TryHandlePromptCommandInput,
};
use crate::resource_cleanup_service::{DeviceCloseInput, DeviceSession, TerminalCloseInput};
use crate::run_execution_service::{CaptureBaselineInput, RunExecutionCause};
use crate::session_admission::HostMemory;

use super::provider::{ALTERNATE, Seen, adapters};

type Called<'a, T> = BoxFuture<'a, Result<T, RunExecutionCause>>;

/// What the runtime told the host.
pub(super) struct Host {
    pub(super) workspace_root: String,
    pub(super) attachments_dir: String,
    capture: CheckpointCaptureServiceV2,
    pub(super) baselines: Mutex<Vec<String>>,
    pub(super) captures: Mutex<Vec<CaptureExecuteInput>>,
    /// The folders are no Git repositories, so their checkpoints hold no files.
    pub(super) without_git: Arc<AtomicBool>,
    /// `continueThreadsAfterServerUpdate`.
    pub(super) continues_threads: AtomicBool,
    /// The threads whose scheduled tasks were deleted.
    pub(super) unscheduled: Mutex<Vec<String>>,
    /// The booted devices, each with the thread that uses it.
    pub(super) devices: Mutex<Vec<(String, DeviceSession)>>,
    /// The `ProviderRegistry` list.
    pub(super) providers: Mutex<Vec<Value>>,
    /// What an instance says of itself, which can be behind that list.
    pub(super) own_snapshot: Arc<Mutex<Option<Value>>>,
}

/// The checkpoints that Git would take, without files.
struct Snapshots(Arc<AtomicBool>);

impl Snapshots {
    fn checkpoint(&self, scope: &Value, ordinal: i64, fields: Value) -> Value {
        let id = format!("checkpoint:{}:{ordinal}", text(scope, "id").unwrap());
        let without_git = self.0.load(Ordering::SeqCst);
        let checkpoint = json!({
            "id": id,
            "threadId": scope["threadId"],
            "scopeId": scope["id"],
            "parentCheckpointId": null,
            "ordinalWithinScope": ordinal,
            "ref": format!("refs/{id}"),
            "status": if without_git { "missing" } else { "ready" },
            "files": [],
        });
        spread(&checkpoint, fields)
    }
}

impl CaptureCheckpoints for Snapshots {
    fn repository_scopes(
        &self,
        _root_scope: Value,
        _project_id: String,
        _worktree_path: Option<String>,
    ) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { Vec::new() })
    }

    fn nested_scope_paths(
        &self,
        _scopes: Vec<Value>,
    ) -> BoxFuture<'_, HashMap<String, Vec<String>>> {
        panic!("the threads have no repositories")
    }

    fn captures_so_far(&self, _cwd: &str) -> u64 {
        0
    }

    fn materialize_baseline_checkpoint(
        &self,
        input: MaterializeBaselineInput,
    ) -> BoxFuture<'_, Value> {
        let fields = json!({
            "runId": null,
            "nodeId": input.node_id,
            "appRunOrdinal": null,
            "capturedAt": input.captured_at,
        });
        let checkpoint = self.checkpoint(&input.scope, input.ordinal_within_scope, fields);
        Box::pin(async { checkpoint })
    }

    fn capture(&self, input: CaptureInput) -> BoxFuture<'_, Value> {
        let fields = json!({
            "runId": input.run_id,
            "nodeId": input.node_id,
            "appRunOrdinal": input.app_run_ordinal,
            "capturedAt": input.captured_at,
        });
        let checkpoint = self.checkpoint(&input.scope, input.ordinal_within_scope, fields);
        Box::pin(async { checkpoint })
    }

    fn capture_repository(
        &self,
        _input: CaptureRepositoryInput,
    ) -> BoxFuture<'_, Option<CapturedRepository>> {
        panic!("the threads have no repositories")
    }
}

impl Host {
    pub(super) fn new(
        workspace_root: String,
        attachments_dir: String,
        stores: &RuntimeStores,
    ) -> Self {
        let without_git = Arc::new(AtomicBool::default());
        let events: Arc<SqlEventSink> = Arc::clone(&stores.event_sink);
        let capture = checkpoint_capture_service::layer(CaptureServices {
            sql: stores.sql.clone(),
            events,
            checkpoints: Arc::new(Snapshots(Arc::clone(&without_git))),
            thread_commands: Arc::clone(&stores.thread_commands),
            now: clock_now(&stores.clock),
        });
        Self {
            workspace_root,
            attachments_dir,
            capture,
            baselines: Mutex::default(),
            captures: Mutex::default(),
            without_git,
            continues_threads: AtomicBool::default(),
            unscheduled: Mutex::default(),
            devices: Mutex::default(),
            providers: Mutex::default(),
            own_snapshot: Arc::default(),
        }
    }

    pub(super) fn ports(self: &Arc<Self>, sql: &SqlClient, provider: &Arc<Seen>) -> HostPorts {
        let auth = Arc::clone(self);
        let own_snapshot = Arc::clone(&self.own_snapshot);
        HostPorts {
            provider_adapters: provider_adapter_registry::from_adapters(adapters(provider)),
            get_provider_instance: Arc::new(move |_| {
                let own = Self::lock(&own_snapshot).clone();
                let instance = own.map(|own| ProviderInstanceSnapshot {
                    get_snapshot: Arc::new(move || Box::pin(ready(own.clone()))),
                    refresh_usage: None,
                });
                Box::pin(ready(instance))
            }),
            provider_registry: self.clone(),
            make_provider_auth: Box::new(move |_| auth),
            installation_gate: self.clone(),
            usage_limit_reset_at: no_usage_limit_reset(),
            inference_servers: self.clone(),
            routes_alike: |left, right| left == right,
            server_settings: self.clone(),
            managed_policy: None,
            runtime_policy_sources: Arc::new(WorldProjects(sql.clone())),
            output_schemas: Arc::new(WorldOutputSchemas),
            mcp_session_registry: self.clone(),
            mcp_provider_sessions: server_mcp_provider_sessions::make(),
            active_mcp_threads: self.clone(),
            mcp_app_model_context: self.clone(),
            agent_scope: Arc::new(AgentScope),
            agent_profiles: self.clone(),
            preview_agent_activity: self.clone(),
            host_resources: self.clone(),
            session_projects: self.clone(),
            team_workspaces: self.clone(),
            session_options: ProviderSessionManagerV2LayerOptions {
                idle_timeout_ms: None,
                max_idle_pin_ms: None,
                max_live_sessions: None,
                configure_mcp: Some(false),
                without_browser: false,
            },
            continuation_requests: server_provider_continuation_requests::layer(),
            baseline_checkpoints: self.clone(),
            checkpoint_capture: self.clone(),
            rollback_checkpoints: self.clone(),
            rollback_git: self.clone(),
            rollback_task_folders: self.clone(),
            rollback_workspace: self.clone(),
            is_managed_worktree_path: Arc::new(|_| Box::pin(async { false })),
            turn_start_leases: self.clone(),
            turn_start_projects: self.clone(),
            turn_start_worktrees: self.clone(),
            setup_scripts: self.clone(),
            worktree_restore: self.clone(),
            task_folders: self.clone(),
            finalization_caches: self.clone(),
            vcs_status: self.clone(),
            finalization_projects: self.clone(),
            resolve_branch_name: Arc::new(|_, _| Box::pin(async { Ok(None) })),
            canonicalize_git_cafe_pull_request_url: Arc::new(
                canonicalize_git_cafe_pull_request_url,
            ),
            title_generation: self.clone(),
            resource_owners: self.clone(),
            attachments_dir: self.attachments_dir.clone(),
            project_composer_context_for_provider: Arc::new(|text, _| text.to_owned()),
            read_timeline_index: Arc::new(|_, _| Ok(Vec::new())),
            cwd: self.workspace_root.clone(),
            worker_id: "worker".to_owned(),
        }
    }

    fn lock<T>(values: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        values.lock().unwrap()
    }
}

impl ProviderTurnStartProviders for Host {
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(ready(Self::lock(&self.providers).clone()))
    }
}

impl ProviderTurnStartAuth for Host {
    fn try_handle_prompt_command(
        &self,
        _input: TryHandlePromptCommandInput,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }
}

impl ProviderSessionInstallationGate for Host {
    fn execute(
        &self,
        _instance_id: &str,
        effect: BoxFuture<'static, OpenedSession>,
    ) -> BoxFuture<'static, OpenedSession> {
        effect
    }
}

impl ProviderTurnStartInferenceServers for Host {
    fn served_context_window_for_model<'a>(
        &'a self,
        _settings: &'a ServerSettings,
        _selection: &'a provider_options::ModelSelection,
    ) -> BoxFuture<'a, ServedContextWindow> {
        Box::pin(async { ServedContextWindow::default() })
    }
}

impl RunExecutionServerSettings for Host {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        let settings = json!({
            "providerInstances": {
                "codex": { "driver": "codex", "enabled": true },
                ALTERNATE: { "driver": "codex", "enabled": true },
            },
            "continueThreadsAfterServerUpdate": self.continues_threads.load(Ordering::SeqCst),
        });
        Box::pin(async move { Ok(settings.as_object().unwrap().clone()) })
    }
}

impl ProviderSessionMcpRegistry for Host {
    fn issue(&self, input: IssueMcpCredentialInput) -> BoxFuture<'_, McpProviderSessionConfig> {
        panic!("a credential for {} is not expected", input.thread_id)
    }

    fn resolve<'a>(&'a self, _raw_token: &'a str) -> BoxFuture<'a, Option<ResolvedMcpCredential>> {
        Box::pin(async { None })
    }

    fn resolve_inference<'a>(
        &'a self,
        _raw_token: &'a str,
    ) -> BoxFuture<'a, Option<InferenceCaller>> {
        Box::pin(async { None })
    }

    fn revoke_provider_session<'a>(&'a self, _provider_session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn revoke_thread<'a>(&'a self, _thread_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl RunExecutionMcpSessions for Host {
    fn touch_active_mcp_thread(&self, _thread_id: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

impl RunExecutionMcpAppModelContext for Host {
    fn for_provider<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        Box::pin(async { Vec::new() })
    }
}

impl RunExecutionAgentProfiles for Host {
    fn agent_profile_model_context<'a>(
        &'a self,
        _profile_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        Box::pin(async { Vec::new() })
    }
}

impl RunExecutionPreviewAgentActivity for Host {
    fn begin(&self, _thread_id: &str) -> Box<dyn FnOnce() + Send> {
        Box::new(|| {})
    }
}

impl ProviderSessionHostResources for Host {
    fn read(&self) -> BoxFuture<'_, Result<HostMemory, BoxError>> {
        Box::pin(async {
            Ok(HostMemory {
                available_memory_bytes: 64 << 30,
                total_memory_bytes: 64 << 30,
            })
        })
    }
}

impl ProviderSessionProjects for Host {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async move { Ok(Some(json!({ "id": project_id }))) })
    }
}

impl ProviderSessionTeams for Host {
    fn is_member<'a>(
        &'a self,
        _project_id: &'a str,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async { Ok(false) })
    }
}

impl RunExecutionCheckpoints for Host {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> BoxFuture<'_, Result<(), BoxError>> {
        let thread_id = input.thread["id"].as_str().unwrap().to_owned();
        Self::lock(&self.baselines).push(thread_id);
        Box::pin(async { Ok(()) })
    }
}

impl CheckpointCaptureServiceV2Shape for Host {
    fn execute<'a>(
        &'a self,
        input: &'a CaptureExecuteInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), CheckpointCaptureExecutionError>> + Send + 'a>>
    {
        Self::lock(&self.captures).push(input.clone());
        self.capture.execute(input)
    }
}

impl RollbackCheckpoints for Host {
    fn repository_scopes_if_readable(
        &self,
        _root_scope: Value,
        _project_id: String,
        _worktree_path: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<Value>>> {
        Box::pin(async { Some(Vec::new()) })
    }

    fn restore(&self, _targets: Vec<(Value, Value)>, _scopes: Vec<Value>) -> Called<'_, ()> {
        panic!("not reached")
    }

    fn delete_stale_refs(&self, _scope: Value, _checkpoints: Vec<Value>) -> Called<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn discard_repository_snapshots(
        &self,
        _root_scope: Value,
        _thread: Value,
        _ordinals: Vec<i64>,
    ) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl RollbackGit for Host {
    fn prune_worktrees(&self, _cwd: String) -> Called<'_, ()> {
        panic!("not reached")
    }

    fn create_worktree(&self, _cwd: String, _ref_name: String, _path: String) -> Called<'_, ()> {
        panic!("not reached")
    }
}

impl RollbackTaskFolders for Host {
    fn find(&self, _worktree_path: String) -> Called<'_, Option<RollbackTaskFolder>> {
        Box::pin(async { Ok(None) })
    }

    fn restore(
        &self,
        _task_folder: RollbackTaskFolder,
        _branch: String,
        _link_origin: Value,
        _recreate: RecreateCheckout,
    ) -> Called<'_, ()> {
        panic!("not reached")
    }
}

impl RollbackWorkspace for Host {
    fn with_workspace_lease<'a>(&'a self, _cwd: &'a str, effect: Rollback<'a>) -> Rollback<'a> {
        effect
    }

    fn with_checkpoint_restore_reservation<'a>(
        &'a self,
        _cwd: &'a str,
        effect: Rollback<'a>,
    ) -> Rollback<'a> {
        effect
    }
}

impl ProviderTurnStartLeases for Host {
    fn with_turn_start_reservation<'a>(
        &'a self,
        _cwd: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        startup
    }

    fn with_workspace_lease<'a>(
        &'a self,
        _worktree_path: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        startup
    }
}

impl ProviderTurnStartProjects for Host {
    fn get_workspace_root<'a>(&'a self, _project_id: &'a str) -> Called<'a, Option<String>> {
        Box::pin(async { Ok(Some(self.workspace_root.clone())) })
    }
}

impl ProviderTurnStartWorktrees for Host {
    fn restore_missing_worktree<'a>(
        &'a self,
        _thread: &'a Value,
    ) -> Called<'a, Option<RecreatedWorktree>> {
        Box::pin(async { Ok(None) })
    }

    fn take_recreated(&self, _thread_id: &str) -> Option<RecreatedWorktree> {
        None
    }
}

impl ProviderTurnStartSetupScripts for Host {
    fn run_for_thread(&self, _input: SetupScriptInput) -> Called<'_, Option<StartedSetupScript>> {
        panic!("not reached")
    }
}

impl ThreadWorktreeRestore for Host {
    fn restore<'a>(&'a self, _thread: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async { Ok(()) })
    }
}

impl TaskFolders for Host {
    fn find_containing<'a>(
        &'a self,
        _worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        Box::pin(async { Ok(None) })
    }
}

impl RunFinalizationCaches for Host {
    fn refresh<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl RunFinalizationVcsStatus for Host {
    fn refresh_local_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, Result<Value, BoxError>> {
        Box::pin(async { Ok(json!({})) })
    }

    fn refresh_pull_request_status<'a>(
        &'a self,
        _cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

impl RunFinalizationProjects for Host {
    fn get_by_id<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async { Ok(Some(self.workspace_root.clone())) })
    }

    fn read_repository_identity<'a>(
        &'a self,
        _workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<Value>> {
        Box::pin(async { None })
    }

    fn refresh_repository_identity<'a>(&'a self, _workspace_root: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl TitleGeneration for Host {
    fn generate_thread_title<'a>(
        &'a self,
        _cwd: &'a str,
        _model_selection: &'a ModelSelection,
        _project_id: &'a str,
        _input: ThreadTitlePromptInput,
    ) -> BoxFuture<'a, Result<ThreadTitleGenerationResult, TextGenerationError>> {
        Box::pin(async {
            Ok(ThreadTitleGenerationResult {
                title: "Generated title".to_owned(),
                needs_refinement: None,
            })
        })
    }
}

impl ResourceOwners for Host {
    fn delete_scheduled_tasks_for_thread(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        Self::lock(&self.unscheduled).push(thread_id);
        Box::pin(async { Ok(()) })
    }

    fn close_terminals(&self, _input: TerminalCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(async { Ok(()) })
    }

    fn close_previews(&self, _thread_id: String) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(async { Ok(()) })
    }

    fn device_sessions_for_thread(&self, thread_id: String) -> BoxFuture<'_, Vec<DeviceSession>> {
        let devices = Self::lock(&self.devices).clone().into_iter();
        let of_thread = devices.filter(|(user, _)| *user == thread_id);
        let sessions = of_thread.map(|(_, device)| device).collect();
        Box::pin(async { sessions })
    }

    fn close_device(&self, input: DeviceCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        let closed = DeviceSession {
            host_id: input.host_id,
            device_id: input.device_id,
        };
        Self::lock(&self.devices)
            .retain(|(user, device)| *user != input.thread_id || *device != closed);
        Box::pin(async { Ok(()) })
    }
}

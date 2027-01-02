#![allow(dead_code)]

//! The host ports that read and change projects, checkouts and checkpoints, over one
//! `ProjectService`, one `TaskFolderService` and one `CheckpointService`.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::checkpoint_capture_service::{
    self, CaptureServices, CheckpointCaptureServiceV2Shape,
};
use ortres_orchestration::checkpoint_rollback_service::service::{
    IsManagedWorktreePath, RollbackCheckpoints, RollbackGit, RollbackTaskFolders, RollbackWorkspace,
};
use ortres_orchestration::orchestrator::TaskFolders;
use ortres_orchestration::provider_session_manager::ProviderSessionProjects;
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartLeases, ProviderTurnStartProjects, ProviderTurnStartSetupScripts,
    ProviderTurnStartWorktrees,
};
use ortres_orchestration::run_execution_service::RunExecutionCheckpoints;
use ortres_orchestration::run_finalization_service::RunFinalizationProjects;
use ortres_orchestration::runtime_layer::RuntimeStores;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_management_service::ThreadWorktreeRestore;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_store::project_store::get_project;
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use serde_json::Value;

use super::launch::{
    ClonesHere, LaunchPorts, LaunchedCheckpoints, LaunchedProjects, LaunchedScripts,
    ManagedFolders, NodeBranchNames, SetupTerminals,
};
use super::launch_git::LaunchedGit;
use super::launch_task_folders::LaunchedTaskFolders;
use crate::checkpoint_rollback::{RollbackGitWorkflow, WorkspaceLeases};
use crate::checkpoint_service::{CheckpointService, CheckpointServiceDeps};
use crate::mcp::worktree_mcp_service::host::ServerWorktreeGit;
use crate::mcp::worktree_mcp_service::{WorktreeGit, WorktreeTaskFolders};
use crate::orchestrator_runtime::host_ports::{Projects, SetupScripts, TurnStartLeases, Worktrees};
use crate::owned_tables::{Caller, OwnedTables, now_iso};
use crate::policy::managed_policy::{self, PolicyCapability, denied_by};
use crate::project::managed_project_folders::{
    self, ManagedProjectFolders, ManagedProjectFoldersDeps,
};
use crate::project::node_projects::ServerGit;
use crate::project::project_clone_host::PROJECT_CLONES;
use crate::project::project_enrichment_service::{self, ProjectEnrichmentService};
use crate::project::project_favicon_resolver::ProjectFaviconResolver;
use crate::project::project_service::{
    self, ProjectService, ProjectServiceDeps, ServerSettingsService,
};
use crate::project::project_setup_script_runner::{
    self, ProjectSetupScriptRunner, ProjectSetupScriptRunnerDeps, TerminalManager,
    TerminalSubscription,
};
use crate::project::run_finalization_projects::ProjectServices;
use crate::project::t3_project_file_loader;
use crate::scheduled_tasks::scheduled_task_service::runtime_mode_denial;
use crate::server_git_workflow::ServerGitWorkflow;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::source_control::source_control_services::SourceControlServices;
use crate::terminal_host::{Listener, TerminalHost};
use crate::terminal_rpc::TERMINALS;
use crate::terminal_session::{OpenInput, TerminalError, WriteInput};
use crate::vcs_branch::VcsState;
use crate::vcs_checkpoint_store::VcsCheckpointStore;
use crate::workspace::restore_missing_worktree::{
    GetThreadShell, PrepareTerminalLaunch, RestoreMissingWorktreeDeps, WorktreeThread,
    layer_thread_worktree_restore, make_prepare_terminal_launch, make_restore_missing_worktree,
};
use crate::workspace::task_folders::store::TaskFolderStore;
use crate::workspace::task_folders::{TaskFolderService, TaskFolderServiceDeps};
use crate::workspace::workspace_folders::{
    HostFolderFileSystem, ProjectFolders, WorkspaceFolders, WorkspaceFoldersDeps,
};
use crate::workspace_paths;

pub struct WorkspaceInputs {
    pub vcs: Arc<VcsState>,
    pub source_control: Arc<SourceControlServices>,
    pub tables: Arc<OwnedTables>,
    pub stores: RuntimeStores,
    pub settings: Arc<dyn ServerSettingsService>,
    /// The Git executable.
    pub git: String,
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    pub home_directory: String,
}

/// The fields of `HostPorts` of the same names, and what else is built over the same services.
pub struct WorkspacePorts {
    pub projects: Arc<ProjectService>,
    pub enrichment: Arc<ProjectEnrichmentService>,
    pub folders: WorkspaceFolders,
    pub session_projects: Arc<dyn ProviderSessionProjects>,
    pub turn_start_projects: Arc<dyn ProviderTurnStartProjects>,
    pub finalization_projects: Arc<dyn RunFinalizationProjects>,
    pub baseline_checkpoints: Arc<dyn RunExecutionCheckpoints>,
    pub checkpoint_capture: Arc<dyn CheckpointCaptureServiceV2Shape>,
    pub rollback_checkpoints: Arc<dyn RollbackCheckpoints>,
    pub rollback_git: Arc<dyn RollbackGit>,
    pub rollback_task_folders: Arc<dyn RollbackTaskFolders>,
    pub rollback_workspace: Arc<dyn RollbackWorkspace>,
    pub is_managed_worktree_path: IsManagedWorktreePath,
    pub turn_start_leases: Arc<dyn ProviderTurnStartLeases>,
    pub turn_start_worktrees: Arc<dyn ProviderTurnStartWorktrees>,
    pub worktree_restore: Arc<dyn ThreadWorktreeRestore>,
    pub setup_scripts: Arc<dyn ProviderTurnStartSetupScripts>,
    pub setup_script_runner: Arc<ProjectSetupScriptRunner>,
    pub task_folders: Arc<dyn TaskFolders>,
    pub launch: LaunchPorts,
    pub worktree_tools: WorktreeToolParts,
    pub terminal_launches: Arc<PrepareTerminalLaunch>,
    /// The one the launches use.
    pub managed_folders: Arc<ManagedProjectFolders>,
}

/// What the worktree MCP tools need besides the thread service.
pub struct WorktreeToolParts {
    pub git: Arc<dyn WorktreeGit>,
    pub task_folders: Arc<dyn WorktreeTaskFolders>,
    pub settings: Arc<dyn ServerSettingsService>,
}

/// The terminals of this process, which Node starts after the orchestrator is built.
struct LiveTerminals;

pub(super) fn terminals() -> Result<Arc<TerminalHost>, TerminalError> {
    (TERMINALS.host())
        .map_err(|_| TerminalError::Unavailable("The terminals have not started.".to_owned()))
}

impl TerminalManager for LiveTerminals {
    fn open(&self, input: OpenInput) -> BoxFuture<'_, Result<Value, TerminalError>> {
        Box::pin(async move { TerminalManager::open(&terminals()?, input).await })
    }

    fn get_shell(&self, thread_id: &str, terminal_id: &str) -> Result<String, TerminalError> {
        TerminalManager::get_shell(&terminals()?, thread_id, terminal_id)
    }

    fn subscribe(&self, listener: Listener) -> TerminalSubscription {
        match terminals() {
            Ok(terminals) => TerminalManager::subscribe(&terminals, listener),
            Err(_) => Box::new(()),
        }
    }

    fn write(&self, input: &WriteInput) -> Result<(), TerminalError> {
        TerminalManager::write(&terminals()?, input)
    }

    fn close<'a>(
        &'a self,
        thread_id: &'a str,
        terminal_id: &'a str,
    ) -> BoxFuture<'a, Result<(), TerminalError>> {
        Box::pin(async move { TerminalManager::close(&terminals()?, thread_id, terminal_id).await })
    }

    fn close_idle<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(terminals) = terminals() {
                TerminalManager::close_idle(&terminals, thread_id, terminal_id).await;
            }
        })
    }
}

fn thread_shells(sql: SqlClient) -> GetThreadShell {
    Arc::new(move |thread_id| {
        let sql = sql.clone();
        Box::pin(async move {
            let read = sql.read(|connection| get_thread_shell_by_value(connection, &thread_id));
            let shell = read
                .await
                .ok_or_else(|| error_defect("Error", "The thread could not be read."))?;
            Ok(shell.as_ref().map(WorktreeThread::of_shell))
        })
    })
}

async fn project_folders(
    sql: SqlClient,
    project_id: String,
) -> Result<Option<ProjectFolders>, String> {
    let project = sql.read(|connection| get_project(connection, &project_id, false));
    let Some(project) = project.await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let tracked_folders =
        serde_json::from_value(project.tracked_folders).map_err(|error| error.to_string())?;
    Ok(Some(ProjectFolders {
        workspace_root: project.workspace_root,
        tracked_folders,
    }))
}

fn workspace_folders(
    sql: SqlClient,
    task_folders: &Arc<TaskFolderService>,
    home_directory: String,
) -> WorkspaceFolders {
    let task_folders = Arc::clone(task_folders);
    WorkspaceFolders::new(WorkspaceFoldersDeps {
        home_directory,
        file_system: Arc::new(HostFolderFileSystem),
        get_project: Arc::new(move |id| Box::pin(project_folders(sql.clone(), id))),
        find_containing_task_folder: Arc::new(move |path| {
            let task_folders = Arc::clone(&task_folders);
            Box::pin(async move {
                let found = task_folders.store().find_containing(&path).await;
                found.map_err(|error| error.detail)
            })
        }),
    })
}

pub(crate) fn layout_commands_off_by() -> Option<String> {
    let policy = managed_policy::in_force()?;
    denied_by(policy, PolicyCapability::WorktreeLayoutCommands)
}

pub(crate) fn full_access_off() -> Option<String> {
    runtime_mode_denial(managed_policy::in_force()?, "full-access")
}

/// Call it inside a tokio runtime, and never under a managed policy: its limits on layout commands
/// and on full access are not read here.
pub fn workspace_ports(inputs: WorkspaceInputs) -> WorkspacePorts {
    let WorkspaceInputs {
        vcs,
        source_control,
        tables,
        stores,
        settings,
        git,
        base_dir,
        worktrees_dir,
        home_directory,
    } = inputs;
    let sql = stores.sql;
    let clock = stores.clock;
    let now: Clock = Arc::new(move || clock.now());

    let node = Arc::clone(vcs.node());
    let host = HostGit::new(git.clone(), Arc::clone(&source_control.definitions))
        .locked_by(Arc::clone(&node));
    let server_git = Arc::new(ServerGitWorkflow {
        vcs,
        registry: Arc::clone(&source_control.vcs),
        git: git.clone(),
        host: Arc::new(host),
        sql: sql.clone(),
        server_settings: Arc::clone(&settings),
        worktrees_dir: worktrees_dir.clone(),
        home_directory: home_directory.clone(),
    });
    let task_folders = Arc::new(TaskFolderService::new(TaskFolderServiceDeps {
        sql: sql.clone(),
        store: TaskFolderStore {
            sql: sql.clone(),
            // `OwnedTables` stays the table's one writer: the clients' requests go through it too.
            owned: Some((tables, Caller::Node)),
            now: Arc::new(now_iso),
        },
        git: server_git.clone(),
        server_settings: Arc::clone(&settings),
        worktrees_dir: worktrees_dir.clone(),
        home_directory: home_directory.clone(),
        layout_commands_off_by: layout_commands_off_by(),
        full_access_off: full_access_off(),
    }));
    let folders = workspace_folders(sql.clone(), &task_folders, home_directory.clone());

    let enrichment = Arc::new(project_enrichment_service::layer(
        source_control.repository_identities.clone(),
        Arc::new(ProjectFaviconResolver::make(
            home_directory.clone(),
            t3_project_file_loader::make(),
        )),
    ));
    let paths = workspace_paths::make(home_directory.clone());
    let projects = Arc::new(project_service::make(ProjectServiceDeps {
        sql: sql.clone(),
        event_sink: stores.event_sink.clone(),
        legacy_importer: stores.legacy_importer,
        thread_commands: Arc::clone(&stores.thread_commands),
        project_enrichment: Arc::clone(&enrichment),
        server_settings: Arc::clone(&settings),
        normalize_workspace_root: Arc::new(move |root, create_if_missing| {
            paths.normalize_workspace_root(root, create_if_missing)
        }),
        now: Arc::clone(&now),
        worktrees_dir: worktrees_dir.clone(),
        home_directory: home_directory.clone(),
        is_windows: cfg!(windows),
    }));

    let checkpoint_store = Arc::new(VcsCheckpointStore::new(
        Arc::clone(&source_control.vcs),
        &git,
    ));
    let checkpoints = Arc::new(CheckpointService::new(CheckpointServiceDeps {
        store: checkpoint_store.clone(),
        workspace_folders: folders.clone(),
        now: Arc::clone(&now),
    }));
    let managed_folders = Arc::new(managed_project_folders::make(ManagedProjectFoldersDeps {
        base_dir: base_dir.clone(),
        git_workflow: server_git.clone(),
        git: Arc::new(ServerGit(git.clone())),
        projects: projects.clone(),
        now: Arc::clone(&now),
    }));
    let capture = checkpoint_capture_service::layer(CaptureServices {
        sql: sql.clone(),
        events: stores.event_sink,
        checkpoints: checkpoints.clone(),
        thread_commands: stores.thread_commands,
        now: Arc::clone(&now),
    });

    let missing = Arc::new(make_restore_missing_worktree(RestoreMissingWorktreeDeps {
        git_workflow: server_git.clone(),
        projects: Arc::clone(&projects),
        task_folders: task_folders.clone(),
        server_settings: Arc::clone(&settings),
        base_dir,
        worktrees_dir: worktrees_dir.clone(),
        home_directory: home_directory.clone(),
    }));
    let terminal_launches = Arc::new(make_prepare_terminal_launch(
        Arc::clone(&missing),
        thread_shells(sql.clone()),
    ));
    let worktrees = Arc::new(Worktrees {
        before_send: Arc::new(layer_thread_worktree_restore(Arc::clone(&missing))),
        missing,
    });
    let setup_script_runner = Arc::new(project_setup_script_runner::make(
        ProjectSetupScriptRunnerDeps {
            projects: Arc::clone(&projects),
            get_thread_shell: thread_shells(sql),
            terminal_manager: Arc::new(LiveTerminals),
            server_settings: Arc::clone(&settings),
            uuid_v4: Arc::new(random_uuid_v4),
            now,
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
        },
    ));
    let project_reads = Arc::new(Projects(Arc::clone(&projects)));
    let launch_git = Arc::new(LaunchedGit::new(Arc::clone(&server_git)));
    let worktree_tools = WorktreeToolParts {
        git: Arc::new(ServerWorktreeGit {
            git: Arc::clone(&server_git),
            creations: launch_git.clone(),
        }),
        task_folders: Arc::new(Arc::clone(&task_folders)),
        settings: Arc::clone(&settings),
    };
    let launch = LaunchPorts {
        projects: Arc::new(LaunchedProjects(Arc::clone(&projects))),
        clones: Arc::new(ClonesHere(&PROJECT_CLONES)),
        terminals: Arc::new(SetupTerminals),
        git: launch_git,
        checkpoint_store: Arc::new(LaunchedCheckpoints(checkpoint_store)),
        setup_scripts: Arc::new(LaunchedScripts(Arc::clone(&setup_script_runner))),
        text_generation: Arc::new(NodeBranchNames(node)),
        managed_folders: Arc::new(ManagedFolders(Arc::clone(&managed_folders))),
        task_folders: Arc::new(LaunchedTaskFolders::new(Arc::clone(&task_folders))),
    };

    WorkspacePorts {
        managed_folders,
        folders,
        session_projects: project_reads.clone(),
        turn_start_projects: project_reads,
        finalization_projects: Arc::new(ProjectServices {
            projects: Arc::clone(&projects),
            enrichment: Arc::clone(&enrichment),
        }),
        projects,
        enrichment,
        baseline_checkpoints: checkpoints.clone(),
        checkpoint_capture: Arc::new(capture),
        rollback_checkpoints: checkpoints,
        rollback_git: Arc::new(RollbackGitWorkflow {
            registry: Arc::clone(&source_control.vcs),
            git,
            checkout_cache: {
                let server_git = Arc::clone(&server_git);
                Arc::new(move |cwd| {
                    let server_git = Arc::clone(&server_git);
                    Box::pin(async move { server_git.checkout_cache(&cwd).await })
                })
            },
            project_submodules: Arc::new(move |cwd| {
                let server_git = Arc::clone(&server_git);
                Box::pin(async move { server_git.project_submodules(&cwd).await })
            }),
        }),
        rollback_task_folders: task_folders.clone(),
        rollback_workspace: Arc::new(WorkspaceLeases),
        is_managed_worktree_path: Arc::new(move |path| {
            let settings = Arc::clone(&settings);
            let (worktrees_dir, home) = (worktrees_dir.clone(), home_directory.clone());
            Box::pin(async move {
                let settings = settings.as_ref();
                project_service::is_managed_worktree_path(settings, &worktrees_dir, &home, &path)
                    .await
            })
        }),
        turn_start_leases: Arc::new(TurnStartLeases),
        turn_start_worktrees: worktrees.clone(),
        worktree_restore: worktrees,
        setup_scripts: Arc::new(SetupScripts(Arc::clone(&setup_script_runner))),
        setup_script_runner,
        task_folders,
        launch,
        worktree_tools,
        terminal_launches,
    }
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;

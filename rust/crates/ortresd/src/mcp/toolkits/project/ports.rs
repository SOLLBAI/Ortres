//! The services the project tools call, named after their TypeScript methods, and the ones of the
//! threads this process runs.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::provider_turn_start_service::ProviderTurnStartProviders as _;
use ortres_orchestration::thread_launch_service::{
    CheckWorktreeBaseInput, ThreadLaunchService, WorktreeBaseError,
};
use ortres_orchestration::thread_management_service::{
    ProjectThread, ThreadManagementError, ThreadManagementFailure, ThreadManagementWaitInput,
    ThreadManagementWaitResult,
};
use ortres_orchestration::thread_message_intake::{ThreadLaunchResult, ThreadMessageIntakeError};
use ortres_shared::server_settings::{ServerProvider, ServerSettings};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::agent_profiles::agent_profile_service::AgentProfileSnapshot;
use crate::git_execute::{GitResult, GitRun, execute_git};
use crate::mcp::orchestrator_mcp_service::scan_workspace;
use crate::mcp::thread_access::ThreadAccessReads;
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::project::managed_project_folders::NamedProject;
use crate::project::project_clone_host::PROJECT_CLONES;
use crate::project::project_service::{
    Project, ProjectCreateInput, ProjectDeleteInput, ProjectPage, ProjectServiceError,
    ProjectUpdateInput,
};
use crate::source_control::source_control_repository_service::{
    CloneInput, CloneOptions, CloneRepositoryResult,
};
use crate::source_control::source_control_rpc::SourceControlState;

type Answer<'a, T> = BoxFuture<'a, T>;

pub trait ProjectPorts: ThreadAccessReads {
    /// `ServerSettingsService.getSettings`; `None` when it could not be read.
    fn get_settings(&self) -> Answer<'_, Option<ServerSettings>>;
    fn list_page(
        &self,
        cursor: usize,
        limit: usize,
    ) -> Answer<'_, Result<ProjectPage, ProjectServiceError>>;
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> Answer<'a, Result<Option<Project>, ProjectServiceError>>;
    fn create(&self, input: ProjectCreateInput)
    -> Answer<'_, Result<Project, ProjectServiceError>>;
    fn update(&self, input: ProjectUpdateInput)
    -> Answer<'_, Result<Project, ProjectServiceError>>;
    /// Whether this process can stop a deleted project's clone.
    fn clones_are_here(&self) -> bool;
    fn delete(&self, input: ProjectDeleteInput)
    -> Answer<'_, Result<Project, ProjectServiceError>>;
    /// Stops a deleted project's clone and forgets its record.
    fn discard_clone<'a>(&'a self, project_id: &'a str) -> Answer<'a, ()>;
    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> Answer<'a, bool>;
    /// The project id of `ensureScratchProject`, or its error's message.
    fn ensure_scratch_project(&self) -> Answer<'_, Result<String, String>>;
    /// `createNamedProject`, or its error's message.
    fn create_named_project(&self, name: String) -> Answer<'_, Result<NamedProject, String>>;
    /// Whether this process can clone like Node.
    fn can_clone(&self) -> bool;
    /// `cloneRepository`, or its error's `detail`.
    fn clone_repository(
        &self,
        input: CloneInput,
        options: CloneOptions,
    ) -> Answer<'_, Result<CloneRepositoryResult, String>>;
    /// `AgentProfileService.list`; `None` when it could not be read.
    fn agent_profiles(&self) -> Answer<'_, Option<AgentProfileSnapshot>>;
    fn get_providers(&self) -> Answer<'_, Vec<ServerProvider>>;
    /// `refreshWorkspaceSnapshot` of the folder's `workspaceScanDirectory`; `None` where only Node
    /// can scan.
    fn scan_workspace<'a>(
        &'a self,
        instance_id: &'a str,
        cwd: &'a str,
    ) -> Answer<'a, Option<Vec<ServerProvider>>>;
    /// `GitVcsDriver.listWorktreePaths`; none when Git cannot list them.
    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>>;
    /// `GitVcsDriver.execute`; `None` when it failed.
    fn execute_git<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, Option<GitResult>>;
    fn check_worktree_base<'a>(
        &'a self,
        input: &'a CheckWorktreeBaseInput,
    ) -> Answer<'a, Result<(), WorktreeBaseError>>;
    /// `ThreadMessageIntake.launchThread`.
    fn launch_thread(
        &self,
        input: Value,
    ) -> Answer<'_, Result<ThreadLaunchResult, ThreadMessageIntakeError>>;
    /// `waitForThread`.
    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> Answer<'_, Result<ThreadManagementWaitResult, ThreadManagementError>>;
    /// `dispatch`.
    fn dispatch(
        &self,
        command: Value,
    ) -> Answer<'_, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;
}

pub struct LivePorts {
    pub threads: Arc<RunningThreads>,
    pub settings: NodeServerSettings,
}

impl LivePorts {
    fn launches(&self) -> &ThreadLaunchService {
        &self.threads.launches.launches
    }

    fn source_control(&self) -> Option<Arc<SourceControlState>> {
        PROJECT_CLONES
            .source_control()
            .filter(|state| (state.rpc.require_settings)().is_ok())
    }
}

impl ThreadAccessReads for LivePorts {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        async move {
            let management = self.threads.runtime.threads.management();
            management.get_thread_shell(thread_id).await
        }
        .boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        async move {
            let management = self.threads.runtime.threads.management();
            management
                .get_project_thread_records(input, fields, filter)
                .await
        }
        .boxed()
    }
}

impl ProjectPorts for LivePorts {
    fn get_settings(&self) -> Answer<'_, Option<ServerSettings>> {
        use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
        async move { self.settings.get_settings().await.ok() }.boxed()
    }

    fn list_page(
        &self,
        cursor: usize,
        limit: usize,
    ) -> Answer<'_, Result<ProjectPage, ProjectServiceError>> {
        self.threads.projects.list_page(cursor, limit).boxed()
    }

    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> Answer<'a, Result<Option<Project>, ProjectServiceError>> {
        self.threads.projects.get_by_id(project_id, false).boxed()
    }

    fn create(
        &self,
        input: ProjectCreateInput,
    ) -> Answer<'_, Result<Project, ProjectServiceError>> {
        self.threads.projects.create(input).boxed()
    }

    fn update(
        &self,
        input: ProjectUpdateInput,
    ) -> Answer<'_, Result<Project, ProjectServiceError>> {
        self.threads.projects.update(input).boxed()
    }

    fn clones_are_here(&self) -> bool {
        PROJECT_CLONES.may_delete(ortres_fs::collation::alone())
    }

    fn delete(
        &self,
        input: ProjectDeleteInput,
    ) -> Answer<'_, Result<Project, ProjectServiceError>> {
        self.threads.projects.delete(input).boxed()
    }

    fn discard_clone<'a>(&'a self, project_id: &'a str) -> Answer<'a, ()> {
        PROJECT_CLONES.discard(project_id).boxed()
    }

    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> Answer<'a, bool> {
        self.threads
            .tools
            .managed_folders
            .is_scratch_project(project_id)
            .boxed()
    }

    fn ensure_scratch_project(&self) -> Answer<'_, Result<String, String>> {
        async move {
            let ensured = self.threads.tools.managed_folders.ensure_scratch_project();
            let ensured = ensured.await.map_err(|error| error.message())?;
            Ok(ensured.project_id)
        }
        .boxed()
    }

    fn create_named_project(&self, name: String) -> Answer<'_, Result<NamedProject, String>> {
        async move {
            let folders = &self.threads.tools.managed_folders;
            let created = folders.create_named_project(name).await;
            created.map_err(|error| error.message())
        }
        .boxed()
    }

    fn can_clone(&self) -> bool {
        self.source_control().is_some()
    }

    fn clone_repository(
        &self,
        input: CloneInput,
        options: CloneOptions,
    ) -> Answer<'_, Result<CloneRepositoryResult, String>> {
        async move {
            let state = self
                .source_control()
                .ok_or_else(|| "Source control is not available.".to_owned())?;
            let cloned = state.rpc.repositories.clone_repository(&input, &options);
            cloned.await.map_err(|failure| failure.error.detail)
        }
        .boxed()
    }

    fn agent_profiles(&self) -> Answer<'_, Option<AgentProfileSnapshot>> {
        async move { self.threads.tools.agent_profiles.list().await.ok() }.boxed()
    }

    fn get_providers(&self) -> Answer<'_, Vec<ServerProvider>> {
        self.threads.tools.providers.get_providers()
    }

    fn scan_workspace<'a>(
        &'a self,
        instance_id: &'a str,
        cwd: &'a str,
    ) -> Answer<'a, Option<Vec<ServerProvider>>> {
        scan_workspace(&self.settings.0, instance_id, cwd).boxed()
    }

    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        list_worktree_paths(&self.threads.tools.git, cwd).boxed()
    }

    fn execute_git<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, Option<GitResult>> {
        async move { execute_git(&self.threads.tools.git, &run).await.ok() }.boxed()
    }

    fn check_worktree_base<'a>(
        &'a self,
        input: &'a CheckWorktreeBaseInput,
    ) -> Answer<'a, Result<(), WorktreeBaseError>> {
        self.launches().check_worktree_base(input).boxed()
    }

    fn launch_thread(
        &self,
        input: Value,
    ) -> Answer<'_, Result<ThreadLaunchResult, ThreadMessageIntakeError>> {
        async move { self.threads.files.intake.launch_thread(&input).await }.boxed()
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> Answer<'_, Result<ThreadManagementWaitResult, ThreadManagementError>> {
        async move {
            let management = self.threads.runtime.threads.management();
            management.wait_for_thread(&input).await
        }
        .boxed()
    }

    fn dispatch(
        &self,
        command: Value,
    ) -> Answer<'_, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        async move {
            let management = self.threads.runtime.threads.management();
            management.dispatch(&command).await
        }
        .boxed()
    }
}

/// `GitVcsDriver.listWorktreePaths`; none when Git cannot list them.
pub async fn list_worktree_paths(git: &str, cwd: &str) -> Vec<String> {
    let run = |args: Vec<String>| {
        let mut run = GitRun::new("GitVcsDriver.listWorktreePaths", cwd, args);
        run.allow_non_zero_exit = true;
        run
    };
    let list = run(crate::git_worktree_remove::worktree_list_args());
    let Ok(mut result) = execute_git(git, &list).await else {
        return Vec::new();
    };
    if result.exit_code != Some(0) {
        let list = run(crate::git_worktree_remove::worktree_list_fallback_args());
        let Ok(fallback) = execute_git(git, &list).await else {
            return Vec::new();
        };
        if fallback.exit_code != Some(0) {
            return Vec::new();
        }
        result = fallback;
        result.stdout = crate::git_worktree_remove::normalize_fallback_list(&result.stdout);
    }
    crate::git_worktree_remove::listed_worktree_paths(&result.stdout)
        .into_iter()
        .map(|path| crate::workspace_paths::path_resolve(&[cwd, &path]))
        .collect()
}

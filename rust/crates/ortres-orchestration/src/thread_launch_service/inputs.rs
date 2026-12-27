//! What the service calls outside its own file, as small traits named after the TypeScript methods.

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::branch_names::BranchNamingOptions;
use ortres_shared::server_settings::{ModelSelection, ServerProvider};
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::dispatch_mode_limit::{DispatchModesImpl, RuntimeMode};
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::project_commands::ProjectScript;
use crate::thread_management_service::{ThreadManagementFailure, ThreadManagementService};

pub type Answer<'a, T> = BoxFuture<'a, Result<T, WriteCause>>;
type Read<'a, T> = BoxFuture<'a, Result<T, OrchestratorError>>;

/// The members of `ThreadManagementService` that a launch calls.
pub trait LaunchThreads: Send + Sync {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;

    fn assert_provider_instance_enabled<'a>(
        &'a self,
        project_id: &'a str,
        command_id: &'a str,
        instance_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ThreadManagementFailure>>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords>;

    fn get_message_count<'a>(&'a self, thread_id: &'a str) -> Read<'a, i64>;
    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Read<'a, Option<Value>>;
    fn get_thread_projection<'a>(&'a self, thread_id: &'a str) -> Read<'a, Value>;
    fn get_shell_snapshot<'a>(&'a self, options: &'a ShellRowOptions) -> Read<'a, Value>;
    fn get_thread_event_sequence<'a>(&'a self, thread_id: &'a str) -> Read<'a, f64>;

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>>;
}

impl LaunchThreads for ThreadManagementService {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin((**self).dispatch(command))
    }

    fn assert_provider_instance_enabled<'a>(
        &'a self,
        project_id: &'a str,
        command_id: &'a str,
        instance_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ThreadManagementFailure>> {
        Box::pin((**self).assert_provider_instance_enabled(project_id, command_id, instance_id))
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        Box::pin((**self).get_thread_records(thread_id, fields, filter))
    }

    fn get_message_count<'a>(&'a self, thread_id: &'a str) -> Read<'a, i64> {
        Box::pin((**self).get_message_count(thread_id))
    }

    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Read<'a, Option<Value>> {
        Box::pin((**self).get_thread_shell(thread_id))
    }

    fn get_thread_projection<'a>(&'a self, thread_id: &'a str) -> Read<'a, Value> {
        Box::pin((**self).get_thread_projection(thread_id))
    }

    fn get_shell_snapshot<'a>(&'a self, options: &'a ShellRowOptions) -> Read<'a, Value> {
        Box::pin((**self).get_shell_snapshot(options))
    }

    fn get_thread_event_sequence<'a>(&'a self, thread_id: &'a str) -> Read<'a, f64> {
        Box::pin((**self).get_thread_event_sequence(thread_id))
    }

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        (**self).stream_stored_events_from(input)
    }
}

/// What a launch reads of an `OrchestrationProject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchProject {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    pub scripts: Vec<ProjectScript>,
}

/// `ProjectService.getById`: `None` without such a project, or for a deleted one.
pub trait LaunchProjects: Send + Sync {
    fn get_by_id<'a>(&'a self, project_id: &'a str) -> Answer<'a, Option<LaunchProject>>;
}

/// `ProjectCloneTracker.rejectCommandsDuringClone` for a `thread.create` in the project.
pub trait LaunchClones: Send + Sync {
    fn reject_commands_during_clone(&self, project_id: &str) -> Result<(), WriteCause>;
}

/// `GitVcsDriver.GitWorktreeBaseRemote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeBaseRemote {
    pub remote_name: String,
    pub branch_name: String,
}

/// What `fetchWorktreeBaseCommit` found on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeBaseCommit {
    pub commit_sha: String,
    pub remote_ref_name: String,
}

/// `VcsCreateWorktreeInput`, with its `path` left to the managed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateWorktreeInput {
    pub cwd: String,
    pub ref_name: String,
    pub new_ref_name: String,
    pub base_ref_name: String,
}

/// `VcsCreateWorktreeResult.worktree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub path: String,
    pub ref_name: String,
}

#[derive(Debug)]
pub enum CreateWorktreeError {
    /// A `GitCommandError` whose reason is `ref_not_found`.
    RefNotFound(WriteCause),
    Other(WriteCause),
}

/// `GitVcsDriver.CreateWorktreeProgress`, and the `onClaimed` and `onRepository` of
/// `TaskFolders.create`. The callee must not hold a lock over these calls that a removal takes.
pub trait CreateWorktreeProgress: Send + Sync {
    /// This call made the branch, and the checkout succeeded: from here on the launch owns their
    /// clean-up, which deletes the branch by force. An earlier call could cost a user's branch.
    fn on_worktree_claimed(&self, path: &str);
    fn on_checkout_progress(&self, percent: i64);
    fn on_submodules_started(&self);
    /// `source` is `settings` or `t3.json`.
    fn on_submodules_disabled(&self, source: &str);
    fn on_submodule_line(&self, line: &str);
    fn on_submodules_finished(&self, ok: bool, detail: Option<&str>);
    /// The task folder exists: from here on the launch owns its clean-up.
    fn on_task_folder_claimed(&self, root: &str, project_path: &str, branch: &str);
    fn on_repository(&self, name: &str, done: usize, total: usize);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameBranchInput {
    /// The worktree, or the root of the task folder.
    pub cwd: String,
    pub old_branch: String,
    pub new_branch: String,
    pub exact_name: bool,
}

/// `GitWorkflowService`.
pub trait LaunchGit: Send + Sync {
    /// `None` when the folder is in no Git repository.
    fn repository_root<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>>;
    fn has_commit<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool>;
    fn has_ref_named<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool>;
    fn list_local_branch_names<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>>;
    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>>;
    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String>;

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>>;

    fn resolve_worktree_base_remote<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> Answer<'a, Option<WorktreeBaseRemote>>;

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        remote: &'a WorktreeBaseRemote,
    ) -> Answer<'a, Option<WorktreeBaseCommit>>;

    /// Dropping the future cancels it. Git must have ended by then, or [`Self::remove_worktree`]
    /// must wait for that. A creation that ends before it claimed its worktree deletes the branch it
    /// made; a cancelled one removes the worktree too.
    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput,
        progress: Arc<dyn CreateWorktreeProgress>,
    ) -> BoxFuture<'a, Result<CreatedWorktree, CreateWorktreeError>>;

    /// `removeWorktree` with `force`.
    fn remove_worktree<'a>(&'a self, cwd: &'a str, path: &'a str) -> Answer<'a, ()>;
    /// `deleteLocalBranch` with `force`.
    fn delete_local_branch<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, ()>;
    /// Answers the name that the branch now has.
    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String>;
}

/// `CheckpointStore.isGitRepository`, which fails on a repository that Git cannot read.
pub trait LaunchCheckpointStore: Send + Sync {
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> Answer<'a, bool>;
}

/// `ProjectCommands` of `TaskFolders.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCommands {
    Permitted,
    RequestNotPermitted,
    AgentBelowFullAccess,
}

/// Asked again before each piece of the project's code, since fetching and checking out in between
/// can take minutes.
pub type ProjectCommandsNow = Arc<dyn Fn() -> BoxFuture<'static, ProjectCommands> + Send + Sync>;

pub struct CreateTaskFolder {
    pub branch: String,
    /// `projectStart`.
    pub start_ref_name: String,
    pub start_base_ref_name: String,
    pub base_branch: String,
    pub start_from_origin: bool,
    pub project_commands: ProjectCommandsNow,
    pub progress: Arc<dyn CreateWorktreeProgress>,
}

/// `TaskFolderPlan`.
pub trait PlannedTaskFolder: Send + Sync {
    fn project_is_repository(&self) -> bool;

    /// `TaskFolders.create` of this plan, which answers the project folder's worktree. A creation
    /// that fails rolls itself back, and deletes only the branches it made. Dropping the future
    /// cancels it: the rollback goes on, and a removal waits for that.
    fn create(&self, input: CreateTaskFolder) -> Answer<'_, CreatedWorktree>;
}

pub struct RemoveTaskFolder<'a> {
    pub root: &'a str,
    pub project_commands: ProjectCommandsNow,
    pub delete_branch: Option<&'a str>,
}

/// `TaskFolders`.
pub trait LaunchTaskFolders: Send + Sync {
    /// `None` for a project that needs a worktree and no task folder.
    fn plan<'a>(
        &'a self,
        project_id: &'a str,
        repositories: Option<&'a [String]>,
    ) -> Answer<'a, Option<Box<dyn PlannedTaskFolder>>>;

    /// Answers the name that the branches now have.
    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String>;

    /// `remove` with `force` and `forget`: the paths that it kept. It does nothing for a folder
    /// that is not recorded any more, as one that rolled itself back.
    fn remove<'a>(&'a self, input: RemoveTaskFolder<'a>) -> Answer<'a, Vec<String>>;

    /// `projectCommandsForLink`.
    fn project_commands_for_link(&self, link_origin: Option<&Value>) -> ProjectCommands;

    /// `projectCommandsForAgent`.
    fn project_commands_for_agent(
        &self,
        link_origin: Option<&Value>,
        modes: &DispatchModesImpl,
        max_runtime_mode: Option<RuntimeMode>,
    ) -> ProjectCommands;
}

/// Called in the terminal's own lock, so it must not call the terminals.
pub type OnOutputLine = Arc<dyn Fn(&str) + Send + Sync>;

pub struct RunSetupScript {
    pub thread_id: String,
    pub project: LaunchProject,
    pub worktree_path: String,
    /// `observeCompletion`; `None` does not watch for the end of the script.
    pub on_output_line: Option<OnOutputLine>,
}

/// `ProjectSetupScriptRunnerResultStarted`.
pub struct StartedSetupScript {
    pub script_name: String,
    pub script_command: String,
    pub terminal_id: String,
    pub r#async: bool,
    /// Answers the exit code. Dropping it once it was polled stops the writer of the command and
    /// closes the terminal.
    pub completion: Option<BoxFuture<'static, Option<i64>>>,
}

/// `ProjectSetupScriptRunner.runForThread`: `None` when no script runs, which includes a thread of
/// a fenced link (`skipped-for-link`). The runner reads the thread for that itself.
///
/// The last thing it does before it answers is to start the writer of the command, which waits for
/// the shell: after an error, no script runs. The terminal opens in `worktree_path`, with
/// `COLORTERM` and `ORTRES_TERMINAL_SHELL` empty, `NO_COLOR=1` and `FORCE_COLOR=0`.
pub trait LaunchSetupScripts: Send + Sync {
    fn run_for_thread(&self, input: RunSetupScript) -> Answer<'_, Option<StartedSetupScript>>;
}

/// `TerminalManager.close` with `deleteHistory`.
pub trait LaunchTerminals: Send + Sync {
    fn close<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> Answer<'a, ()>;
}

/// `ProviderRegistry.getProviders`.
pub trait LaunchProviders: Send + Sync {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>>;
}

/// `BranchNameGenerationInput`.
#[derive(Debug, Clone)]
pub struct GenerateBranchName {
    pub naming: BranchNamingOptions,
    pub cwd: String,
    pub message: String,
    pub attachments: Vec<Value>,
    pub context: Option<Value>,
    pub model_selection: ModelSelection,
    pub project_id: String,
}

/// `TextGeneration.generateBranchName`, whose only failure is a `TextGenerationError`.
pub trait LaunchTextGeneration: Send + Sync {
    fn generate_branch_name(&self, input: GenerateBranchName) -> Answer<'_, String>;
}

/// `ManagedProjectFolders`.
pub trait LaunchManagedFolders: Send + Sync {
    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool>;

    /// The folder of its own that a thread of this project gets.
    fn folder_for_thread<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        text: &'a str,
    ) -> Answer<'a, Option<String>>;
}

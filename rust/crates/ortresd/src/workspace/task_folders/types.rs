//! What the methods of [`super::TaskFolderService`] take and answer.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;
use serde_json::Value;

use crate::git_workflow_service::{GitWorkflow, RemoteTrackingCommit};
use crate::workspace::restore_missing_worktree::{ProjectCommands, TaskFolderCheckout};
use crate::workspace::workspace_folders::TaskFolder;

/// The methods of `GitWorkflowService.ts` and `GitVcsDriver.ts` that task folders need besides
/// [`GitWorkflow`]'s.
pub trait TaskFolderGit: GitWorkflow {
    /// `None` on a detached HEAD.
    fn current_branch<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>>;

    /// The driver's own, without a look for the repository first.
    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>>;

    /// Without a `remote` of the caller's. `None` when no remote serves the branch.
    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, Value>>;

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
        force: bool,
    ) -> BoxFuture<'a, Result<(), Value>>;

    /// With `force`.
    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>>;

    /// With `exactName`.
    fn rename_branch<'a>(
        &'a self,
        cwd: &'a str,
        old_branch: &'a str,
        new_branch: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>>;
}

/// `ProjectCommandsNow`: settled when it cannot change while the request lasts, or one to ask
/// again each time a command's turn comes, as for a thread whose modes can change.
#[derive(Clone)]
pub enum ProjectCommandsNow {
    Settled(ProjectCommands),
    Asked(Arc<dyn Fn() -> BoxFuture<'static, ProjectCommands> + Send + Sync>),
}

impl From<ProjectCommands> for ProjectCommandsNow {
    fn from(commands: ProjectCommands) -> Self {
        Self::Settled(commands)
    }
}

impl ProjectCommandsNow {
    pub(super) async fn ask(&self) -> ProjectCommands {
        match self {
            Self::Settled(commands) => *commands,
            Self::Asked(ask) => ask().await,
        }
    }
}

/// `TaskFolderPlan`: what a new task folder will hold, decided before anything is created.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskFolderPlan {
    pub project_id: String,
    pub project_root: String,
    pub project_is_repository: bool,
    pub anchor: String,
    /// The tracked Git folders that get a worktree.
    pub repositories: Vec<ProjectTrackedFolder>,
    /// Every tracked Git folder. None is linked into a plain project folder: a link is the
    /// original.
    pub tracked_repositories: Vec<String>,
}

/// Where a branch starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchStart {
    pub ref_name: String,
    pub base_ref_name: String,
}

/// As soon as the folder is recorded, so a cancelled caller knows what to remove.
pub type OnClaimed = Arc<dyn Fn(TaskFolder, String) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryProgress {
    pub name: String,
    pub done: usize,
    pub total: usize,
}

pub type OnRepository = Arc<dyn Fn(RepositoryProgress) -> BoxFuture<'static, ()> + Send + Sync>;

/// The input of `create`.
#[derive(Clone)]
pub struct CreateTaskFolder {
    pub plan: TaskFolderPlan,
    pub branch: String,
    /// Where the project folder's branch starts; unused when it is not a repository.
    pub project_start: BranchStart,
    /// The branch the thread starts from. A repository that has it starts there; one that does not
    /// starts from its own default branch.
    pub base_branch: Option<String>,
    pub start_from_origin: bool,
    /// Whether the project's own layout command may run for whoever asks. A project that declares
    /// one gets no worktree without it: the default layout is not what it asked for.
    pub project_commands: ProjectCommandsNow,
    /// Hears of the project folder's worktree.
    pub project_progress: Option<Arc<dyn CreateWorktreeProgress>>,
    /// Dropped once the creation is over, with its rollback.
    pub on_claimed: Option<OnClaimed>,
    pub on_repository: Option<OnRepository>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTaskFolder {
    pub task_folder: TaskFolder,
    pub branch: String,
    /// The project's own command made the checkouts, from whatever start it chose.
    pub laid_out_by_project: bool,
    /// A repository's worktree starts from the commit just fetched from its remote.
    pub repositories_started_from_origin: bool,
}

/// `VcsCreateWorktreeInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFolderWorktree {
    pub cwd: String,
    pub ref_name: String,
    pub new_ref_name: Option<String>,
    pub base_ref_name: Option<String>,
    pub path: Option<String>,
}

/// The `worktree` of a `VcsCreateWorktreeResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub path: String,
    pub ref_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRepository {
    pub thread_id: String,
    pub repository_path: String,
    /// Defaults to the project's setting for new worktrees.
    pub start_from_origin: Option<bool>,
}

/// What `inspect` decides about one checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Why the checkout is kept.
    pub keep: Option<String>,
    pub force: bool,
}

pub type InspectCheckout<'a> =
    dyn Fn(TaskFolderCheckout) -> BoxFuture<'a, Verdict> + Send + Sync + 'a;

/// The input of `remove`, without the folder.
pub struct RemoveTaskFolder<'a> {
    pub force: bool,
    /// Drops the record, shrinking it to what was kept. Otherwise the record stays, so the folder
    /// can be restored when its thread resumes.
    pub forget: bool,
    /// Anything but permitted leaves the project's teardown command out.
    pub project_commands: ProjectCommandsNow,
    pub delete_branch: Option<&'a str>,
    /// May keep a checkout, or allow forcing it. Without it every checkout is removed with `force`.
    pub inspect: Option<&'a InspectCheckout<'a>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFolderRemoval {
    pub removed: Vec<String>,
    pub kept: Vec<Kept>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameTaskFolderBranch {
    pub root: String,
    pub old_branch: String,
    pub new_branch: String,
    pub exact_name: bool,
}

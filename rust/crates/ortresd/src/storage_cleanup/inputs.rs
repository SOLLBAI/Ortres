//! What storage cleanup takes from the rest of the server, each method named after the TypeScript
//! one it stands for. Git calls go through here too, so that one place runs them.

use futures::future::BoxFuture;
use ortres_shared::server_settings::ServerSettings;
use serde_json::Value;

use super::{BranchPullRequest, CleanupError};
use crate::git_execute::{GitResult, GitRun};
use crate::workspace::task_folders::{RemoveTaskFolder, TaskFolderRemoval};
use crate::workspace::workspace_folders::TaskFolder;

pub type Answer<'a, T> = BoxFuture<'a, Result<T, CleanupError>>;

/// A project as `listShells` (`id`) and `list` (`projectId`) name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupProject {
    pub id: String,
    pub workspace_root: String,
}

/// Node's lease on a workspace, held until it is dropped.
pub trait CleanupLease: Send + Sync {
    /// Whether Node confirmed it recently enough to delete under it.
    fn is_held(&self) -> bool;
}

/// Nothing is deleted under a lease Node may have given to someone else.
pub fn held(lease: &dyn CleanupLease) -> Result<(), CleanupError> {
    if lease.is_held() {
        return Ok(());
    }
    Err(CleanupError::Failed(
        "The workspace lease was lost".to_owned(),
    ))
}

pub trait StorageCleanupInputs: Send + Sync {
    /// `withWorkspaceLease` of Node, which turn starts, rewinds and terminals there take.
    fn workspace_lease<'a>(&'a self, path: &'a str) -> Answer<'a, Box<dyn CleanupLease>>;
    /// `cleanDeletedThreadHarnessState` and `purgeDeletedThreadContent`: the owner of
    /// the threads writes those tables.
    fn clean_thread_records(&self) -> Answer<'_, ()>;
    /// `getSettings`.
    fn get_settings(&self) -> Answer<'_, ServerSettings>;
    /// `ProjectStore.listShells`.
    fn list_shells(&self) -> Answer<'_, Vec<CleanupProject>>;
    /// `ProjectStore.list({ includeDeleted: true })`.
    fn list_projects(&self) -> Answer<'_, Vec<CleanupProject>>;
    /// `getShellSnapshot`: the active threads and then the archived ones, encoded.
    fn get_shell_snapshot(&self) -> Answer<'_, Vec<Value>>;
    /// `getThreadWorktreePaths({ includeArchived: true })`: (thread id, worktree path).
    fn get_thread_worktree_paths(&self) -> Answer<'_, Vec<(String, String)>>;
    /// `getThreadShell`.
    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>>;
    /// `ProviderSessionManagerV2.isLive`.
    fn is_live<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, bool>;
    /// `GitManager.branchPullRequest` with `refresh` and `includeHeadRepository`.
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> Answer<'a, Option<BranchPullRequest>>;
    /// `GitManager.invalidateStatus`.
    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;
    /// `GitWorkflowService.currentBranch`: `None` for a detached HEAD.
    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>>;
    /// `WorktreeBranchSync.reconcile`.
    fn reconcile_branch<'a>(&'a self, cwd: &'a str, ref_name: Option<&'a str>) -> Answer<'a, ()>;
    /// `TaskFolders.find`.
    fn find_task_folder<'a>(&'a self, target: &'a str) -> Answer<'a, Option<TaskFolder>>;
    /// `TaskFolders.remove`.
    fn remove_task_folder<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval>;

    /// `GitVcsDriver.execute`.
    fn execute<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, GitResult>;
    /// `GitVcsDriver.resolveCommit`: the commit's id.
    fn resolve_commit<'a>(&'a self, cwd: &'a str, revision: &'a str) -> Answer<'a, String>;
    /// `GitVcsDriver.resolvePrimaryRemoteName`.
    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String>;
    /// `GitVcsDriver.resolveDefaultBranchName`.
    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>>;
    /// `GitVcsDriver.fetchRemoteTrackingBranch`.
    fn fetch_remote_tracking_branch<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
        remote_branch: &'a str,
    ) -> Answer<'a, ()>;
    /// `GitVcsDriver.listWorktreePaths`.
    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>>;
    /// `removeLinkedWorktree`, run by `cleanupGit`.
    /// Nothing more is removed or pruned once `lease` is no longer held.
    fn remove_linked_worktree<'a>(
        &'a self,
        repository: &'a str,
        worktree_path: &'a str,
        force: bool,
        lease: &'a dyn CleanupLease,
    ) -> Answer<'a, ()>;

    /// The only trace in the thread of why its packages are gone: setup runs again for a recreated
    /// worktree, but not here, where it could overwrite the local files the worktree was kept for.
    fn note_freed<'a>(&'a self, _thread: &'a Value, _names: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

#![allow(dead_code)]

//! Port of `apps/server/src/workspace/restoreMissingWorktree.ts`: brings back the checkout of a
//! thread whose worktree is gone, without losing files that are still in its folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_fs::read_file::node_realpath;
use serde_json::Value;

use crate::git_workflow_service::GitWorkflow;
use crate::git_worktree_run::CreateWorktreeInput;
use crate::known_workspaces::is_within_root;
use crate::project::managed_project_folders::scratch_folder_root;
use crate::project::project_service::{
    Project, ProjectService, ServerSettingsService, blocking, is_managed_worktree_path,
};
use crate::workspace::workspace_folders::TaskFolder;
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::workspace_paths::path_resolve;
use crate::worktree_trash::{clean_trash_siblings, remove_tree};
use crate::worktrees_directory::{dirname, join};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRecreateError {
    pub worktree_path: String,
    pub branch: String,
    /// The Git or task folder error as JSON, or a file system error's text.
    pub cause: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRecreateNoBaseError {
    pub worktree_path: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeRestoreError {
    Recreate(WorktreeRecreateError),
    NoBase(WorktreeRecreateNoBaseError),
}

impl WorktreeRestoreError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Recreate(_) => "WorktreeRecreateError",
            Self::NoBase(_) => "WorktreeRecreateNoBaseError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Recreate(error) => format!(
                "Could not recreate the worktree for branch '{}' at {}.",
                error.branch, error.worktree_path
            ),
            Self::NoBase(error) => format!(
                "Could not recreate branch '{}' at {}: the project workspace has no commit to start it from.",
                error.branch, error.worktree_path
            ),
        }
    }
}

impl std::fmt::Display for WorktreeRestoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for WorktreeRestoreError {}

/// Why one checkout was not recreated, before the thread's worktree is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecreateCause {
    NoBase(WorktreeRecreateNoBaseError),
    Other(Value),
}

impl RecreateCause {
    /// The `mapError` of every way to recreate a worktree.
    fn at(self, worktree_path: &str, branch: &str) -> WorktreeRestoreError {
        match self {
            Self::NoBase(error) => WorktreeRestoreError::NoBase(error),
            Self::Other(cause) => WorktreeRestoreError::Recreate(WorktreeRecreateError {
                worktree_path: worktree_path.to_owned(),
                branch: branch.to_owned(),
                cause,
            }),
        }
    }
}

impl From<Value> for RecreateCause {
    fn from(cause: Value) -> Self {
        Self::Other(cause)
    }
}

impl From<std::io::Error> for RecreateCause {
    fn from(cause: std::io::Error) -> Self {
        Self::Other(Value::String(cause.to_string()))
    }
}

/// `ProjectCommands` of `TaskFolders.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCommands {
    Permitted,
    RequestNotPermitted,
    AgentBelowFullAccess,
}

/// `projectCommandsForLink`. A layout command is the project owner's own code. A link paired below
/// full access grants T3's tools only, so work it started never runs one.
pub fn project_commands_for_link(origin: Option<&Value>) -> ProjectCommands {
    match origin {
        Some(origin) if origin["access"] != "full-access" => ProjectCommands::RequestNotPermitted,
        _ => ProjectCommands::Permitted,
    }
}

/// `TaskFolderCheckout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFolderCheckout {
    pub worktree_path: String,
    /// The checkout this is a worktree of.
    pub repository_path: String,
}

pub type RecreateCheckout<'a> =
    dyn Fn(TaskFolderCheckout) -> BoxFuture<'a, Result<(), RecreateCause>> + Send + Sync + 'a;

pub struct RestoreTaskFolderInput<'a> {
    pub task_folder: TaskFolder,
    pub project_commands: ProjectCommands,
    pub branch: &'a str,
    pub recreate: &'a RecreateCheckout<'a>,
}

/// The `TaskFolders` methods a restore calls. An error of its own is the `TaskFolderError` as
/// JSON; one from `recreate` is passed on as it is.
pub trait TaskFolders: Send + Sync {
    fn find<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Result<Option<TaskFolder>, Value>>;
    fn restore<'a>(
        &'a self,
        input: RestoreTaskFolderInput<'a>,
    ) -> BoxFuture<'a, Result<(), RecreateCause>>;
}

/// `git worktree remove` skips pnpm junctions on Windows, leaving these behind without a checkout.
const LEFTOVER_WORKTREE_ENTRIES: [&str; 2] = ["node_modules", ".next"];

#[derive(Debug, Clone, PartialEq)]
pub struct RecreatedWorktree {
    pub project: Project,
    pub worktree_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeThread {
    pub id: String,
    pub project_id: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    /// `OrchestrationV2LinkOrigin`.
    pub link_origin: Option<Value>,
}

impl WorktreeThread {
    /// From a thread or its shell, as JSON.
    pub fn of_shell(thread: &Value) -> Self {
        let text = |key: &str| thread[key].as_str().map(str::to_owned);
        Self {
            id: text("id").unwrap_or_default(),
            project_id: text("projectId").unwrap_or_default(),
            worktree_path: text("worktreePath"),
            branch: text("branch"),
            link_origin: thread.get("linkOrigin").filter(|it| !it.is_null()).cloned(),
        }
    }
}

/// What `makeRestoreMissingWorktree` takes from its context.
pub struct RestoreMissingWorktreeDeps {
    pub git_workflow: Arc<dyn GitWorkflow>,
    pub projects: Arc<ProjectService>,
    pub task_folders: Arc<dyn TaskFolders>,
    pub server_settings: Arc<dyn ServerSettingsService>,
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
}

pub struct RestoreMissingWorktree {
    deps: RestoreMissingWorktreeDeps,
}

/// `makeRestoreMissingWorktree`.
pub fn make_restore_missing_worktree(deps: RestoreMissingWorktreeDeps) -> RestoreMissingWorktree {
    RestoreMissingWorktree { deps }
}

async fn exists(path: String) -> std::io::Result<bool> {
    blocking(move || Path::new(&path).try_exists()).await
}

/// `isLeftoverFolder`. Only folders holding nothing but leftovers are cleared, never user files.
fn is_leftover_folder(worktree_path: &str) -> std::io::Result<bool> {
    if Path::new(&join(worktree_path, ".git")).try_exists()? {
        return Ok(false);
    }
    let mut leftovers = true;
    for entry in std::fs::read_dir(worktree_path)? {
        let entry = entry?;
        let is_leftover = LEFTOVER_WORKTREE_ENTRIES
            .iter()
            .any(|name| entry.file_name() == *name);
        leftovers &= is_leftover && std::fs::metadata(entry.path())?.is_dir();
    }
    Ok(leftovers)
}

/// `clearLeftovers`. `git worktree add` refuses a non-empty target but accepts an empty one. Keep
/// the folder itself: Windows cannot remove a folder that is still a terminal's or provider's cwd.
/// Anything that came in since the check stays, and Git then refuses the folder.
fn clear_leftovers(worktree_path: &str) -> std::io::Result<()> {
    for name in LEFTOVER_WORKTREE_ENTRIES {
        match remove_tree(Path::new(&join(worktree_path, name))) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The folder that `recreateAside` set aside. Dropping it before `settle`, as an interrupted
/// restore does, puts the folder back.
struct SetAside {
    worktree_path: String,
    aside: PathBuf,
    settled: bool,
}

impl SetAside {
    fn take(worktree_path: &str) -> std::io::Result<Self> {
        let aside = tempfile::Builder::new()
            .prefix(".t3-replaced-")
            .tempdir_in(dirname(worktree_path))?;
        std::fs::rename(worktree_path, aside.path().join("folder"))?;
        Ok(Self {
            worktree_path: worktree_path.to_owned(),
            aside: aside.keep(),
            settled: false,
        })
    }

    /// A failed checkout goes by rename, not by deleting it: a dropped restore does this before
    /// it gives its lease up, and a checkout can be large.
    fn put_back(&self) -> std::io::Result<()> {
        match std::fs::rename(&self.worktree_path, self.aside.join("recreated")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        std::fs::rename(self.aside.join("folder"), &self.worktree_path)
    }

    /// Ends it, putting the folder back unless its worktree was recreated. Returns what may be
    /// deleted now: a folder that could not be put back is never deleted.
    fn end(&mut self, recreated: bool) -> Option<PathBuf> {
        self.settled = true;
        if !recreated && let Err(cause) = self.put_back() {
            self.warn(&cause);
            return None;
        }
        Some(self.aside.clone())
    }

    fn warn(&self, cause: &std::io::Error) {
        tracing::warn!(
            worktree_path = self.worktree_path,
            set_aside = %self.aside.join("folder").display(),
            %cause,
            "Recreating a worktree left a folder set aside"
        );
    }

    async fn settle(mut self, recreated: bool) {
        if let Some(aside) = self.end(recreated) {
            let deleted = blocking(move || remove_tree(&aside)).await;
            if let Err(cause) = deleted {
                self.warn(&cause);
            }
        }
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Some(aside) = self.end(false)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || {
                let _ = remove_tree(&aside);
            });
        }
    }
}

struct RecreateBase {
    ref_name: String,
    base_ref_name: Option<String>,
}

impl RestoreMissingWorktree {
    /// `recreateScratchFolder`. Storage cleanup prunes idle No project folders, which have no
    /// branch to restore from. An empty folder, only directly inside the No project's own root,
    /// lets the thread run again. Turn start reports a folder that is still missing.
    async fn recreate_scratch_folder(&self, thread: &WorktreeThread, folder: &str) {
        if path_resolve(&[folder]) != folder
            || !matches!(exists(folder.to_owned()).await, Ok(false))
        {
            return;
        }
        let project = self
            .deps
            .projects
            .get_by_id(&thread.project_id, false)
            .await;
        let Ok(Some(project)) = project else {
            return;
        };
        let parent = dirname(folder);
        if parent != path_resolve(&[&project.workspace_root]) {
            return;
        }
        let root = scratch_folder_root(&self.deps.base_dir);
        let thread_id = thread.id.clone();
        let folder = folder.to_owned();
        blocking(move || {
            if parent != root && !node_realpath(&root).is_ok_and(|real| real == parent) {
                return;
            }
            tracing::warn!(thread_id, folder, "recreating missing scratch folder");
            let _ = std::fs::create_dir_all(&folder);
        })
        .await;
    }

    async fn resolve_recreate_base(
        &self,
        cwd: &str,
        remote_name: Option<&str>,
    ) -> Result<Option<RecreateBase>, Value> {
        let git = &self.deps.git_workflow;
        // Recovery can follow an external checkout, before the status cache expires.
        git.invalidate_local_status(cwd).await;
        let status = git.local_status(cwd).await?;
        if let Some(current_branch) = status["refName"].as_str() {
            let ref_name = format!("refs/heads/{current_branch}");
            return Ok(Some(RecreateBase {
                base_ref_name: Some(ref_name.clone()),
                ref_name,
            }));
        }
        if let Some(remote_name) = remote_name {
            let remote_head = format!("refs/remotes/{remote_name}/HEAD");
            if git.has_commit(cwd, &remote_head).await? {
                let commit = git.resolve_remote_tracking_commit(cwd, "HEAD", remote_name);
                // Start from the commit so the thread branch does not track the default branch.
                return Ok(Some(RecreateBase {
                    ref_name: commit.await?.commit_sha,
                    base_ref_name: Some(remote_head),
                }));
            }
        }
        Ok(git.has_commit(cwd, "HEAD").await?.then(|| RecreateBase {
            ref_name: "HEAD".to_owned(),
            base_ref_name: None,
        }))
    }

    async fn recreate_missing_worktree(
        &self,
        cwd: &str,
        worktree_path: &str,
        branch: &str,
    ) -> Result<(), RecreateCause> {
        let git = &self.deps.git_workflow;
        git.prune_worktrees(cwd).await?;
        let input = CreateWorktreeInput {
            cwd,
            ref_name: branch,
            new_ref_name: None,
            base_ref_name: None,
            path: Some(worktree_path),
        };
        let local_branch_names = git.list_local_branch_names(cwd).await?;
        if local_branch_names.iter().any(|name| name == branch) {
            git.create_worktree(input).await?;
            return Ok(());
        }
        let remote_name = git.resolve_primary_remote_name(cwd).await.ok();
        // Push keeps the tracking ref current, so recovery reads it without fetching.
        if let Some(remote_name) = &remote_name {
            let pushed_ref = format!("refs/remotes/{remote_name}/{branch}");
            if git.has_commit(cwd, &pushed_ref).await? {
                git.create_worktree(CreateWorktreeInput {
                    ref_name: &pushed_ref,
                    new_ref_name: Some(branch),
                    ..input
                })
                .await?;
                return Ok(());
            }
        }
        let base = self
            .resolve_recreate_base(cwd, remote_name.as_deref())
            .await?;
        let Some(base) = base else {
            return Err(RecreateCause::NoBase(WorktreeRecreateNoBaseError {
                worktree_path: worktree_path.to_owned(),
                branch: branch.to_owned(),
            }));
        };
        git.create_worktree(CreateWorktreeInput {
            ref_name: &base.ref_name,
            new_ref_name: Some(branch),
            base_ref_name: base.base_ref_name.as_deref(),
            ..input
        })
        .await?;
        Ok(())
    }

    /// `recreateAside`. A failed removal leaves the tracked tree behind too, not just
    /// `node_modules`: locked files keep `apps`/`packages` … standing while `.git` is gone. That
    /// folder is no checkout any more, so set it aside (never delete it outright) and recreate the
    /// worktree; a failed recreate puts the folder back.
    async fn recreate_aside(
        &self,
        cwd: &str,
        worktree_path: &str,
        branch: &str,
    ) -> Result<(), RecreateCause> {
        // Not awaited: dropped in between, the restore would give its lease up with the folder
        // still away.
        let aside = SetAside::take(worktree_path)?;
        let recreated = self.recreate_missing_worktree(cwd, worktree_path, branch);
        let recreated = recreated.await;
        aside.settle(recreated.is_ok()).await;
        recreated
    }

    /// Clears a folder that holds nothing but leftovers, then recreates its worktree.
    async fn recreate_over_leftovers(
        &self,
        cwd: &str,
        worktree_path: &str,
        branch: &str,
    ) -> Result<(), RecreateCause> {
        let folder = worktree_path.to_owned();
        blocking(move || clear_leftovers(&folder)).await?;
        self.recreate_missing_worktree(cwd, worktree_path, branch)
            .await
    }

    async fn is_leftover_folder(&self, worktree_path: &str) -> bool {
        let folder = worktree_path.to_owned();
        blocking(move || is_leftover_folder(&folder).unwrap_or(false)).await
    }

    async fn restore_task_folder(
        &self,
        thread: &WorktreeThread,
        task_folder: TaskFolder,
        branch: &str,
    ) -> Result<(), RecreateCause> {
        let recreate = |checkout: TaskFolderCheckout| -> BoxFuture<'_, _> {
            Box::pin(async move {
                let TaskFolderCheckout {
                    worktree_path,
                    repository_path,
                } = checkout;
                tracing::warn!(
                    thread_id = thread.id,
                    worktree_path,
                    branch,
                    "recreating missing worktree"
                );
                let cleanup = worktree_path.clone();
                blocking(move || clean_trash_siblings(&cleanup)).await;
                if self.is_leftover_folder(&worktree_path).await {
                    self.recreate_over_leftovers(&repository_path, &worktree_path, branch)
                        .await
                } else {
                    self.recreate_missing_worktree(&repository_path, &worktree_path, branch)
                        .await
                }
            })
        };
        let input = RestoreTaskFolderInput {
            task_folder,
            project_commands: project_commands_for_link(thread.link_origin.as_ref()),
            branch,
            recreate: &recreate,
        };
        self.deps.task_folders.restore(input).await
    }

    /// `restoreMissingWorktree`. Answers the checkout when it recreated the thread's own.
    pub async fn restore(
        &self,
        thread: &WorktreeThread,
    ) -> Result<Option<RecreatedWorktree>, WorktreeRestoreError> {
        let Some(worktree_path) = thread.worktree_path.as_deref() else {
            return Ok(None);
        };
        let Some(branch) = thread.branch.as_deref() else {
            self.recreate_scratch_folder(thread, worktree_path).await;
            return Ok(None);
        };
        let deps = &self.deps;
        // A task folder can miss one repository's worktree while the thread's own folder is there.
        if let Ok(Some(task_folder)) = deps.task_folders.find(worktree_path).await {
            return match self.restore_task_folder(thread, task_folder, branch).await {
                Ok(()) => Ok(None),
                Err(cause) => Err(cause.at(worktree_path, branch)),
            };
        }
        let folder_exists = exists(worktree_path.to_owned()).await.unwrap_or(true);
        let has_git = folder_exists && exists(join(worktree_path, ".git")).await.unwrap_or(true);
        // A folder still holding a checkout is left alone: resuming there is the thread's own
        // work. Only a folder with no `.git` at a managed worktree path is a failed removal to
        // repair.
        if has_git
            || !is_managed_worktree_path(
                deps.server_settings.as_ref(),
                &deps.worktrees_dir,
                &deps.home_directory,
                worktree_path,
            )
            .await
        {
            return Ok(None);
        }
        let Ok(Some(project)) = deps.projects.get_by_id(&thread.project_id, false).await else {
            return Ok(None);
        };
        let cleanup = worktree_path.to_owned();
        blocking(move || clean_trash_siblings(&cleanup)).await;
        tracing::warn!(
            thread_id = thread.id,
            worktree_path,
            branch,
            "recreating missing worktree"
        );
        let cwd = project.workspace_root.as_str();
        // `node_modules`-only leftovers stay where they are (a process may hold the folder open);
        // anything else is set aside whole, as in a rollback, so no file is lost on failure.
        let recreated = if !folder_exists {
            self.recreate_missing_worktree(cwd, worktree_path, branch)
                .await
        } else if self.is_leftover_folder(worktree_path).await {
            self.recreate_over_leftovers(cwd, worktree_path, branch)
                .await
        } else {
            self.recreate_aside(cwd, worktree_path, branch).await
        };
        recreated.map_err(|cause| cause.at(worktree_path, branch))?;
        Ok(Some(RecreatedWorktree {
            worktree_path: worktree_path.to_owned(),
            project,
        }))
    }
}

/// Turn start restores under the same lease, so concurrent restores see each other's worktree.
pub struct ThreadWorktreeRestore {
    restore: Arc<RestoreMissingWorktree>,
    recreated: Mutex<HashMap<String, RecreatedWorktree>>,
}

/// `layerThreadWorktreeRestore`.
pub fn layer_thread_worktree_restore(
    restore: Arc<RestoreMissingWorktree>,
) -> ThreadWorktreeRestore {
    ThreadWorktreeRestore {
        restore,
        recreated: Mutex::default(),
    }
}

impl ThreadWorktreeRestore {
    pub async fn restore(&self, thread: &WorktreeThread) -> Result<(), WorktreeRestoreError> {
        let restore = self.restore.restore(thread);
        let result = match &thread.worktree_path {
            None => restore.await?,
            Some(path) => with_workspace_lease(&path_resolve(&[path]), restore).await?,
        };
        // Sends restore before dispatch, so turn start finds the checkout present and runs setup
        // from here.
        if let Some(result) = result {
            let mut recreated = self
                .recreated
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            recreated.insert(thread.id.clone(), result);
        }
        Ok(())
    }

    /// A checkout this service recreated for the thread whose setup has not run yet.
    pub fn take_recreated(&self, thread_id: &str) -> Option<RecreatedWorktree> {
        let mut recreated = self
            .recreated
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        recreated.remove(thread_id)
    }
}

/// `getThreadShell`.
pub type GetThreadShell =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Option<WorktreeThread>, Value>> + Send + Sync>;

/// `prepareTerminalLaunch`. Worktree setup uses terminals, so recovery must stay outside
/// `TerminalManager`.
pub struct PrepareTerminalLaunch {
    restore: Arc<RestoreMissingWorktree>,
    get_thread_shell: GetThreadShell,
}

/// `makePrepareTerminalLaunch`.
pub fn make_prepare_terminal_launch(
    restore: Arc<RestoreMissingWorktree>,
    get_thread_shell: GetThreadShell,
) -> PrepareTerminalLaunch {
    PrepareTerminalLaunch {
        restore,
        get_thread_shell,
    }
}

/// A launch inside its thread's worktree.
pub struct TerminalLaunchRecovery {
    restore: Arc<RestoreMissingWorktree>,
    thread: WorktreeThread,
    /// Replaces the input's `worktreePath`: the lease must cover the worktree root, even when the
    /// terminal opens in a subdirectory.
    pub worktree_path: String,
}

impl PrepareTerminalLaunch {
    /// `None` launches the input as it is, without a recovery.
    pub async fn prepare(
        &self,
        thread_id: &str,
        cwd: Option<&str>,
    ) -> Option<TerminalLaunchRecovery> {
        let thread = (self.get_thread_shell)(thread_id.to_owned()).await.ok()??;
        let worktree_path = thread.worktree_path.clone()?;
        let cwd = path_resolve(&[cwd.unwrap_or(&worktree_path)]);
        is_within_root(&cwd, &worktree_path).then(|| TerminalLaunchRecovery {
            restore: Arc::clone(&self.restore),
            thread,
            worktree_path,
        })
    }
}

impl TerminalLaunchRecovery {
    /// `recover`, for a folder that is missing: whether to look at it again. `false` keeps the
    /// launch's `TerminalCwdNotFoundError`. The caller holds the workspace lease.
    pub async fn recover(&self) -> bool {
        match self.restore.restore(&self.thread).await {
            Ok(_) => true,
            Err(cause) => {
                tracing::warn!(
                    thread_id = self.thread.id,
                    worktree_path = self.worktree_path,
                    ?cause,
                    "failed to recreate missing worktree"
                );
                false
            }
        }
    }
}

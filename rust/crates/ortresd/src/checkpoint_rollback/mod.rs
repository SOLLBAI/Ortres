#![allow(dead_code)]

//! What a checkpoint rollback uses, over this server's services: the layers that
//! `apps/server/src/orchestration-v2/CheckpointRollbackService.ts` is built from. Its
//! `RollbackCheckpoints` is [`crate::checkpoint_service::CheckpointService`].
//!
//! Nothing in the app runs a rollback yet. Before something does:
//! - Its future has to be dropped inside `spawn_blocking`. A drop waits for Git to end and removes
//!   files, and ortresd's runtime has one thread: all of it would stand still for as long. The
//!   restore of `CheckpointService` runs in a task of its own, so an interrupted one ends its Git
//!   and resets the index on that thread wherever the rollback is dropped.
//! - It has to watch [`workspace_lease::Ending::stopping`], as a creation of a task folder does. A
//!   server that stops waits a few seconds for it, and one that goes on longer would leave the
//!   folders half restored.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use ortres_orchestration::checkpoint_rollback_service::RollbackTaskFolder;
use ortres_orchestration::checkpoint_rollback_service::service::{
    RecreateCheckout, Rollback, RollbackGit, RollbackTaskFolders, RollbackWorkspace,
};
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::TaskFolders as OrchestratorTaskFolders;
use ortres_orchestration::run_execution_service::RunExecutionCause;
use serde_json::{Value, json};

use crate::git::ended_on_drop;
use crate::git_command_error::plain_error;
use crate::git_execute::GitFailure;
use crate::git_worktree_run::{CreateWorktreeInput, CreateWorktreeOptions, create_worktree};
use crate::vcs_driver_registry::{VcsDriverRegistry, VcsError};
use crate::vcs_project_config::VcsProjectConfigResolveInput;
use crate::workspace::restore_missing_worktree::{
    RecreateCause, RestoreTaskFolderInput, TaskFolderCheckout, TaskFolders,
    project_commands_for_link,
};
use crate::workspace::task_folders::TaskFolderService;
use crate::workspace::workspace_folders::TaskFolder;
use crate::workspace::workspace_lease;
use crate::worktree_checkout_cache::WorktreeCheckoutCache;

#[cfg(test)]
mod tests;

/// `projectSubmodules` of `GitManager.ts`, by the repository's folder: the `worktreeSubmodules`
/// setting of the project it belongs to.
pub type ProjectSubmodules =
    Arc<dyn Fn(String) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// The clone cache for a repository's folder, where `fastWorktreeCheckout` is on.
pub type CheckoutCacheFor =
    Arc<dyn Fn(String) -> BoxFuture<'static, Option<Arc<WorktreeCheckoutCache>>> + Send + Sync>;

/// `createWorktree` and `pruneWorktrees` of `GitWorkflowService.ts`, for a worktree of a branch
/// that exists, at a path of the caller's.
pub struct RollbackGitWorkflow {
    pub registry: Arc<VcsDriverRegistry>,
    /// The Git executable.
    pub git: String,
    pub project_submodules: ProjectSubmodules,
    pub checkout_cache: CheckoutCacheFor,
}

fn vcs_error(error: &VcsError) -> Value {
    json!({ "_tag": error.tag(), "message": error.message() })
}

impl RollbackGitWorkflow {
    /// `ensureGitCommand`.
    async fn ensure_git_command(&self, operation: &str, cwd: &str) -> Result<(), Value> {
        let input = VcsProjectConfigResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        };
        let resolved = self.registry.resolve(&input).await;
        resolved.map(|_| ()).map_err(|cause| {
            let detail = "Failed to resolve the VCS driver for this Git command.";
            let mut error = plain_error(operation, "vcs-route", cwd, detail);
            error["cause"] = vcs_error(&cause);
            error
        })
    }
}

/// The place of a worktree that is being made. Dropped before [`Self::keep`], it takes away what was
/// made there, as a folder with a `.git` counts as complete on the next resume. An interrupted
/// `git worktree add` does so itself, but not the steps after it that fill a sparse checkout: there
/// Node removes the worktree.
struct HalfMade {
    path: PathBuf,
    before: Before,
    kept: AtomicBool,
}

const RELEASE_LIMIT: Duration = Duration::from_secs(3);
const RELEASE_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    Absent,
    Empty,
    /// Anything else, which Git refuses. It is someone's, so it is never touched.
    Other,
}

impl HalfMade {
    fn at(path: PathBuf) -> Self {
        let is_empty =
            |path: &Path| std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none());
        let before = match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Before::Absent,
            Ok(entry) if entry.is_dir() && is_empty(&path) => Before::Empty,
            _ => Before::Other,
        };
        Self {
            path,
            before,
            kept: AtomicBool::new(false),
        }
    }

    fn keep(&self) {
        self.kept.store(true, Ordering::Relaxed);
    }

    /// Whether `git worktree add` is at its post-checkout hook. Git holds `locked` until the files
    /// are there. A sparse checkout has no `index` at first, and then a `config.worktree`.
    fn is_at_the_hook(&self) -> bool {
        std::fs::read_to_string(self.path.join(".git")).is_ok_and(|link| {
            let admin = link.trim_end().strip_prefix("gitdir: ");
            admin.is_some_and(|admin| {
                let has = |name: &str| self.path.join(admin).join(name).exists();
                has("index") && !has("locked") && !has("config.worktree")
            })
        })
    }

    /// An empty folder that was there is emptied, not removed: it can be the cwd of a terminal.
    /// `git worktree add` does remove it on SIGTERM, so it stays only if Git left it.
    fn take_away(&self) -> std::io::Result<()> {
        match self.before {
            Before::Other => {}
            Before::Absent => std::fs::remove_dir_all(&self.path)?,
            Before::Empty => {
                for entry in std::fs::read_dir(&self.path)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        std::fs::remove_dir_all(entry.path())?;
                    } else {
                        std::fs::remove_file(entry.path())?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Windows can still hold a file for a moment after the process that had it open was ended.
    fn take_away_when_released(&self) -> std::io::Result<()> {
        let deadline = Instant::now() + RELEASE_LIMIT;
        loop {
            match self.take_away() {
                Err(error)
                    if cfg!(windows)
                        && error.kind() != ErrorKind::NotFound
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(RELEASE_POLL);
                }
                taken => return taken,
            }
        }
    }
}

impl Drop for HalfMade {
    fn drop(&mut self) {
        if !*self.kept.get_mut()
            && !self.is_at_the_hook()
            && let Err(error) = self.take_away_when_released()
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %error, "A half-made worktree is left");
        }
    }
}

/// The error of a run that the Git functions leave to Node.
fn failed(failure: GitFailure, operation: &str, command: &str, cwd: &str) -> RunExecutionCause {
    RunExecutionCause(match failure {
        GitFailure::Error(error) => error,
        GitFailure::Deferred => {
            let detail = "Git could not be started, or the project's folder or t3.json is written in a way this server does not read.";
            plain_error(operation, command, cwd, detail)
        }
    })
}

impl RollbackGit for RollbackGitWorkflow {
    fn prune_worktrees(&self, cwd: String) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let operation = "GitWorkflowService.pruneWorktrees";
            self.ensure_git_command(operation, &cwd)
                .await
                .map_err(RunExecutionCause)?;
            let pruned = ended_on_drop(crate::git_branch_run::prune_worktrees(&self.git, &cwd));
            pruned
                .await
                .map_err(|failure| failed(failure, operation, "git worktree prune", &cwd))
        })
    }

    /// Dropping this ends Git, and takes away a checkout that is not done, before the drop returns:
    /// a rollback moves the folder that was there back right after.
    fn create_worktree(
        &self,
        cwd: String,
        ref_name: String,
        path: String,
    ) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let operation = "GitWorkflowService.createWorktree";
            self.ensure_git_command(operation, &cwd)
                .await
                .map_err(RunExecutionCause)?;
            // Before Git, so that a drop ends Git first.
            let half_made = HalfMade::at(Path::new(&cwd).join(&path));
            let submodules = (self.project_submodules)(cwd.clone()).await;
            let checkout_cache = (self.checkout_cache)(cwd.clone()).await;
            let input = CreateWorktreeInput {
                cwd: &cwd,
                ref_name: &ref_name,
                new_ref_name: None,
                base_ref_name: None,
                path: Some(&path),
            };
            let keep = || half_made.keep();
            // The folders are for a worktree without a path of its own.
            let options = CreateWorktreeOptions {
                worktrees_directory: "",
                default_worktrees_dir: "",
                home: "",
                submodules: submodules.as_deref(),
                checkout_cache: checkout_cache.as_ref(),
                // From then on someone can work in it. Submodules and the index refresh follow.
                on_checked_out: Some(&keep),
                progress: None,
                attempt: None,
            };
            let created = ended_on_drop(create_worktree(&self.git, input, options)).await;
            // What a failure leaves is Git's decision: a failed hook keeps its worktree.
            half_made.keep();
            created
                .map(|_| ())
                .map_err(|failure| failed(failure, operation, "git worktree add", &cwd))
        })
    }
}

/// The workspace lease and the restore reservation of this process.
pub struct WorkspaceLeases;

impl RollbackWorkspace for WorkspaceLeases {
    fn with_workspace_lease<'a>(&'a self, cwd: &'a str, effect: Rollback<'a>) -> Rollback<'a> {
        Box::pin(workspace_lease::with_workspace_lease(cwd, effect))
    }

    fn with_checkpoint_restore_reservation<'a>(
        &'a self,
        cwd: &'a str,
        effect: Rollback<'a>,
    ) -> Rollback<'a> {
        Box::pin(workspace_lease::with_checkpoint_restore_reservation(
            cwd, effect,
        ))
    }
}

/// An error that is not of the Git or task folder service, with the text it has.
fn thrown(cause: impl ToString) -> RunExecutionCause {
    RunExecutionCause(Value::String(cause.to_string()))
}

impl RollbackTaskFolders for TaskFolderService {
    fn find(
        &self,
        worktree_path: String,
    ) -> BoxFuture<'_, Result<Option<RollbackTaskFolder>, RunExecutionCause>> {
        Box::pin(async move {
            let found = TaskFolders::find(self, &worktree_path).await;
            let Some(folder) = found.map_err(RunExecutionCause)? else {
                return Ok(None);
            };
            Ok(Some(RollbackTaskFolder {
                project_is_worktree: folder.project_is_worktree,
                repository_worktree_paths: (folder.repositories.iter())
                    .map(|repository| repository.worktree_path.clone())
                    .collect(),
                record: serde_json::to_value(&folder).map_err(thrown)?,
            }))
        })
    }

    fn restore(
        &self,
        task_folder: RollbackTaskFolder,
        branch: String,
        link_origin: Value,
        recreate: RecreateCheckout,
    ) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let task_folder: TaskFolder =
                serde_json::from_value(task_folder.record).map_err(thrown)?;
            let link_origin = Some(link_origin).filter(|origin| !origin.is_null());
            let recreate = move |checkout: TaskFolderCheckout| {
                let recreated = recreate(checkout.repository_path, checkout.worktree_path);
                Box::pin(async move { recreated.await.map_err(|cause| cause.0.into()) })
                    as BoxFuture<'_, Result<(), RecreateCause>>
            };
            let restored = TaskFolders::restore(
                self,
                RestoreTaskFolderInput {
                    task_folder,
                    project_commands: project_commands_for_link(link_origin.as_ref()),
                    branch: &branch,
                    recreate: &recreate,
                },
            );
            restored.await.map_err(|cause| match cause {
                RecreateCause::Other(cause) => RunExecutionCause(cause),
                // Only a caller that looks for a base answers this, and a rollback does not.
                RecreateCause::NoBase(error) => thrown(format!(
                    "Branch '{}' has no commit to start {} from.",
                    error.branch, error.worktree_path
                )),
            })
        })
    }
}

impl OrchestratorTaskFolders for TaskFolderService {
    fn find_containing<'a>(
        &'a self,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        Box::pin(async move {
            let found = self.store().find_containing(worktree_path).await?;
            Ok(found.map(serde_json::to_value).transpose()?)
        })
    }
}

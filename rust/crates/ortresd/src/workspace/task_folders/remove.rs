//! Removing a task folder, and finding the one a worktree request names.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::interrupt::{Interrupt, apart, settled};
use super::layout_command::{LayoutCommand, LayoutRun};
use super::links::{holds_only_links, remove_links};
use super::types::{Kept, ProjectCommandsNow, RemoveTaskFolder, TaskFolderRemoval, Verdict};
use super::{TaskFolderService, depth, failure_detail, refusal};
use crate::git::ended_on_drop;
use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind};
use crate::project::project_service::blocking;
use crate::workspace::restore_missing_worktree::TaskFolderCheckout;
use crate::workspace::workspace_folders::{FolderFileSystem, TaskFolder};
use crate::workspace_paths::path_resolve;

const HOLDS_KEPT: &str = "holds a repository that was kept";
const HAS_FILES: &str = "has files that exist only in this folder";

/// `rm(path, { recursive: true, force: true })`.
fn remove_all(path: &str) -> io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        metadata => metadata?,
    };
    if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        super::links::unlink(path)
    }
}

/// What a removal has decided and done so far.
struct Removal<'a, 'input> {
    service: &'a TaskFolderService,
    task_folder: &'a TaskFolder,
    input: &'a RemoveTaskFolder<'input>,
    /// Repositories whose `delete_branch` is not this folder's to delete.
    keep_branch_in: &'a HashSet<String>,
    verdicts: Mutex<HashMap<String, Verdict>>,
    outcome: Mutex<TaskFolderRemoval>,
}

impl Removal<'_, '_> {
    fn outcome(&self) -> MutexGuard<'_, TaskFolderRemoval> {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn verdicts(&self) -> MutexGuard<'_, HashMap<String, Verdict>> {
        self.verdicts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn project_checkout(&self) -> TaskFolderCheckout {
        TaskFolderCheckout {
            worktree_path: self.task_folder.project_path.clone(),
            repository_path: self.task_folder.project_root.clone(),
        }
    }

    fn keep(&self, path: &str, reason: &str) {
        self.outcome().kept.push(Kept {
            path: path.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn gone(&self, path: &str) {
        self.outcome().removed.push(path.to_owned());
    }

    fn holds_kept(&self, path: &str) -> bool {
        (self.outcome().kept.iter()).any(|entry| is_within_root(&entry.path, path))
    }

    async fn verdict(&self, checkout: &TaskFolderCheckout) -> Verdict {
        let known = self.verdicts().get(&checkout.worktree_path).cloned();
        if let Some(known) = known {
            return known;
        }
        let decided = match self.input.inspect {
            None => Verdict {
                keep: None,
                force: self.input.force,
            },
            Some(inspect) => inspect(checkout.clone()).await,
        };
        let worktree = checkout.worktree_path.clone();
        self.verdicts().insert(worktree, decided.clone());
        decided
    }

    /// Whether no checkout is one to keep.
    async fn all_go(&self) -> bool {
        let mut checkouts: Vec<_> = (self.task_folder.repositories.iter())
            .map(|repository| TaskFolderCheckout {
                worktree_path: repository.worktree_path.clone(),
                repository_path: repository.repository_path.clone(),
            })
            .collect();
        if self.task_folder.project_is_worktree {
            checkouts.push(self.project_checkout());
        }
        for checkout in checkouts {
            if self.service.exists(&checkout.worktree_path)
                && self.verdict(&checkout).await.keep.is_some()
            {
                return false;
            }
        }
        true
    }

    /// The project's own teardown goes first; what it leaves is removed as usual. Only when every
    /// checkout may go: the command cannot be told which ones to keep.
    async fn tear_down(&self) {
        let kind = WorktreeLayoutCommandKind::Remove;
        let folder = self.task_folder;
        let commands = &self.input.project_commands;
        let layout = (self.service)
            .layout_command(&folder.project_id, &folder.project_root, kind, commands)
            .await;
        let text = match layout {
            None => return,
            Some(LayoutCommand::Refused(reason)) => {
                tracing::info!(
                    root = folder.root,
                    reason,
                    "The project's worktree layout remove command was left out"
                );
                return;
            }
            Some(LayoutCommand::Cleared(text)) => text,
        };
        if !self.all_go().await {
            return;
        }
        let repositories: Vec<_> = (folder.repositories.iter())
            .map(|repository| repository.repository_path.clone())
            .collect();
        let run = LayoutRun {
            operation: "remove",
            kind,
            project_commands: commands,
            task_folder: folder,
            branch: self.input.delete_branch.unwrap_or_default(),
            base_branch: None,
            repositories: &repositories,
        };
        // The wait for a turn can be long: a checkout that gained work during it is looked at
        // again, and the command stays unrun when one is now kept.
        let in_its_turn = async {
            self.verdicts().clear();
            Ok(self.all_go().await.then_some(|| {}))
        };
        let ran = (self.service).run_layout_command(&run, &text, in_its_turn);
        if let Err(error) = ran.await {
            tracing::warn!(root = folder.root, cause = ?error.cause, "{}", error.detail);
        }
        // The command took its time: what it left is looked at again before it is removed.
        self.verdicts().clear();
    }

    /// Whether the checkout is gone.
    async fn remove_one(&self, checkout: &TaskFolderCheckout) -> bool {
        let (worktree, repository) = (&checkout.worktree_path, &checkout.repository_path);
        if !self.service.exists(worktree) {
            self.service.prune(repository).await;
            return true;
        }
        let verdict = self.verdict(checkout).await;
        if let Some(reason) = verdict.keep {
            self.keep(worktree, &reason);
            return false;
        }
        let kept_branch = self.keep_branch_in.contains(repository);
        let delete_branch = self.input.delete_branch.filter(|_| !kept_branch);
        let removed = (self.service).remove_checkout(checkout, verdict.force, delete_branch);
        match removed.await {
            Ok(()) => {
                self.gone(worktree);
                true
            }
            Err(cause) => {
                self.keep(worktree, &failure_detail(&cause));
                false
            }
        }
    }

    /// Children first: a worktree nested in another must go before the one that holds it.
    async fn remove_repositories(&self) -> Result<(), TaskFolderError> {
        let mut deepest_first = self.task_folder.repositories.clone();
        deepest_first.sort_by_key(|repository| std::cmp::Reverse(depth(&repository.worktree_path)));
        let mut remaining = self.task_folder.clone();
        for repository in deepest_first {
            if self.holds_kept(&repository.worktree_path) {
                self.keep(&repository.worktree_path, HOLDS_KEPT);
                continue;
            }
            let checkout = TaskFolderCheckout {
                worktree_path: repository.worktree_path,
                repository_path: repository.repository_path,
            };
            if !self.remove_one(&checkout).await {
                continue;
            }
            (remaining.repositories).retain(|entry| entry.worktree_path != checkout.worktree_path);
            // After each one, so a crash leaves a record that matches the disk.
            if self.input.forget {
                self.service.store().put(&remaining).await?;
            }
        }
        Ok(())
    }

    /// Whether files the thread wrote beside the links may be deleted.
    fn is_forced(&self) -> bool {
        self.input.force && self.input.inspect.is_none()
    }

    async fn remove_project_folder(&self) {
        let project_path = &self.task_folder.project_path;
        let holds_kept = self.holds_kept(project_path);
        if self.task_folder.project_is_worktree {
            if !holds_kept {
                self.remove_one(&self.project_checkout()).await;
            } else if self.service.exists(project_path) {
                self.keep(project_path, HOLDS_KEPT);
            }
            return;
        }
        if holds_kept {
            return;
        }
        // A folder that stays keeps its links: restoring relinks only a folder that is gone.
        let (path, forced) = (project_path.clone(), self.is_forced());
        let gone = (self.service).on_disk(move |files| {
            let unlinked = holds_only_links(files, &path)
                .and_then(|only_links| Ok(only_links && remove_links(files, &path)?));
            unlinked.unwrap_or(false) || forced && remove_all(&path).is_ok()
        });
        if gone.await {
            self.gone(project_path);
        } else {
            self.keep(project_path, HAS_FILES);
        }
    }

    /// Whether the folder itself is gone, once nothing in it was kept.
    async fn remove_root(&self) -> bool {
        let (root, forced) = (self.task_folder.root.clone(), self.is_forced());
        let gone = (self.service).on_disk(move |files| {
            remove_links(files, &root).unwrap_or(false) || forced && remove_all(&root).is_ok()
        });
        gone.await
    }
}

impl TaskFolderService {
    /// Disk work off the runtime's thread. It runs to its end when the caller goes, and the leases
    /// around the caller stay held until then.
    pub(super) async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn FolderFileSystem) -> T + Send + 'static,
    ) -> T {
        let files = Arc::clone(&self.file_system);
        settled((self.ending).outlive(blocking(move || work(files.as_ref())))).await
    }

    pub(super) async fn prune(&self, repository: &str) {
        if let Err(cause) = self.deps.git.prune_worktrees(repository).await {
            tracing::warn!(repository, %cause, "Could not prune worktrees");
        }
    }

    pub(super) async fn remove_checkout(
        &self,
        checkout: &TaskFolderCheckout,
        force: bool,
        delete_branch: Option<&str>,
    ) -> Result<(), serde_json::Value> {
        let repository = &checkout.repository_path;
        let git = &self.deps.git;
        git.remove_worktree(repository, &checkout.worktree_path, force)
            .await?;
        if let Some(branch) = delete_branch
            && let Err(cause) = git.delete_local_branch(repository, branch).await
        {
            tracing::warn!(repository, branch, %cause, "Could not delete a removed worktree's branch");
        }
        Ok(())
    }

    /// `laid_out` is false when the folder's layout command never started: nothing to tear down.
    pub(super) async fn remove_locked(
        &self,
        task_folder: &TaskFolder,
        input: &RemoveTaskFolder<'_>,
        keep_branch_in: &HashSet<String>,
        laid_out: bool,
    ) -> Result<TaskFolderRemoval, TaskFolderError> {
        let removal = Removal {
            service: self,
            task_folder,
            input,
            keep_branch_in,
            verdicts: Mutex::default(),
            outcome: Mutex::default(),
        };
        if laid_out {
            removal.tear_down().await;
        }
        removal.remove_repositories().await?;
        removal.remove_project_folder().await;
        let root = &task_folder.root;
        let nothing_kept = removal.outcome().kept.is_empty();
        if nothing_kept {
            if !removal.remove_root().await {
                removal.keep(root, HAS_FILES);
            } else if input.forget {
                self.forget(root).await?;
            }
        }
        Ok(removal
            .outcome
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner))
    }

    async fn forget(&self, root: &str) -> Result<(), TaskFolderError> {
        #[cfg(test)]
        {
            let error = self.hooks.forget_error.lock();
            let error = error.unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(error) = error {
                return Err(error);
            }
        }
        self.store().remove(root).await?;
        Self::never_laid_out().remove(root);
        Ok(())
    }

    /// Removes repository worktrees, then the project folder, then the links and the folder.
    ///
    /// Dropping it blocks its thread until the processes it started have ended: see
    /// [`crate::git::ended_on_drop`].
    pub async fn remove(
        &self,
        root: &str,
        input: RemoveTaskFolder<'_>,
    ) -> Result<TaskFolderRemoval, TaskFolderError> {
        let Some(task_folder) = self.store().find_containing(root).await? else {
            return Ok(TaskFolderRemoval::default());
        };
        if task_folder.root != root {
            return Ok(TaskFolderRemoval::default());
        }
        self.remove_found(&task_folder, &input).await
    }

    async fn remove_found(
        &self,
        task_folder: &TaskFolder,
        input: &RemoveTaskFolder<'_>,
    ) -> Result<TaskFolderRemoval, TaskFolderError> {
        let laid_out = !Self::never_laid_out().contains(&task_folder.root);
        let keep_branch_in = HashSet::new();
        ended_on_drop(self.remove_locked(task_folder, input, &keep_branch_in, laid_out)).await
    }

    /// The task folder `target` is the root or the project folder of.
    async fn task_folder_at(&self, target: &str) -> Result<Option<TaskFolder>, TaskFolderError> {
        let found = self.store().find_containing(target).await?;
        let resolved = path_resolve(&[target]);
        Ok(found.filter(|folder| resolved == folder.root || resolved == folder.project_path))
    }

    /// Whether [`Self::remove_if_task_folder`] would remove a task folder for `path`; it writes
    /// nothing.
    pub async fn is_task_folder_path(&self, path: &str) -> Result<bool, TaskFolderError> {
        Ok(self.task_folder_at(path).await?.is_some())
    }

    /// Removes the task folder `path` is the root or the project folder of, for good. `false` when
    /// it is neither, and a failure naming what could not be removed.
    ///
    /// A dropped call ends what runs then, and the record holds what is left.
    pub async fn remove_if_task_folder(
        self: &Arc<Self>,
        path: &str,
        force: bool,
        project_commands: ProjectCommandsNow,
    ) -> Result<bool, TaskFolderError> {
        let (service, path) = (Arc::clone(self), path.to_owned());
        let remove = async move {
            let removed = service.remove_task_folder_at(&path, force, project_commands);
            removed.await
        };
        let remove = |interrupt: Interrupt| async move { interrupt.or(remove).await };
        apart(self.ending, "remove", remove).await
    }

    async fn remove_task_folder_at(
        &self,
        path: &str,
        force: bool,
        project_commands: ProjectCommandsNow,
    ) -> Result<bool, TaskFolderError> {
        let Some(task_folder) = self.task_folder_at(path).await? else {
            return Ok(false);
        };
        let input = RemoveTaskFolder {
            force,
            forget: true,
            project_commands,
            delete_branch: None,
            inspect: None,
        };
        let kept = self.remove_found(&task_folder, &input).await?.kept;
        if kept.is_empty() {
            return Ok(true);
        }
        let kept: Vec<_> = (kept.iter())
            .map(|entry| format!("{} ({})", entry.path, entry.reason))
            .collect();
        Err(refusal("remove", format!("Kept {}.", kept.join(", "))))
    }
}

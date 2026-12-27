//! What a thread changes in its task folder: one more repository, or the name of its branch.
//!
//! Both run in a task of their own, so that a dropped call still puts back what it changed. Git is
//! not cut short here: see `create.rs`.

use std::sync::Arc;

use ortres_store::shell_snapshot::get_thread_shell_by_value;
use serde_json::Value;

use super::interrupt::{Interrupt, apart};
use super::links::{occupied, open_linked_path, symlink};
use super::plan::free_branch_name;
use super::types::{AddRepository, RenameTaskFolderBranch};
use super::{TaskFolderService, fail_git, make_directory, mapped, refusal};
use crate::git_worktree_run::CreateWorktreeInput;
use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::TaskFolderError;
use crate::remove_empty_directory::remove_empty_directory;
use crate::workspace::restore_missing_worktree::TaskFolderCheckout;
use crate::workspace::workspace_folders::{TaskFolder, TaskFolderRepository};
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::workspace_paths::{path_relative, path_resolve};
use crate::worktrees_directory::dirname;

const ADD: &str = "add-repository";

fn refused(detail: impl Into<String>) -> TaskFolderError {
    refusal(ADD, detail.into())
}

/// The members of a thread this service reads.
pub(super) struct Thread {
    project_id: String,
    pub(super) worktree_path: String,
    branch: String,
}

/// A repository to add to a thread's task folder, once `workspace` is leased.
pub struct RequestedAddition {
    input: AddRepository,
    thread: Thread,
    start_from_origin: bool,
    root: String,
    /// The path that storage cleanup and file rewind lease too: the thread's worktree.
    pub workspace: String,
}

/// A worktree about to be added to a task folder.
struct Addition {
    checkout: TaskFolderCheckout,
    name: String,
    branch: String,
    /// The worktree takes the place of a link to the original.
    was_linked: bool,
}

impl TaskFolderService {
    pub(super) async fn worktree_thread(&self, thread_id: &str) -> Result<Thread, TaskFolderError> {
        let read = (self.deps.sql)
            .read(|connection| get_thread_shell_by_value(connection, thread_id))
            .await;
        // The reader is not sure what Node would read.
        let shell = read.ok_or_else(|| {
            let cause = Value::from("The stored thread is not one to rely on.");
            fail_git(ADD, "Could not read the thread", cause)
        })?;
        let member = |name: &str| Some(shell.as_ref()?[name].as_str()?.to_owned());
        let thread = member("worktreePath").zip(member("branch"));
        let Some((worktree_path, branch)) = thread else {
            return Err(refused("This thread does not work in a worktree."));
        };
        Ok(Thread {
            project_id: member("projectId").unwrap_or_default(),
            worktree_path,
            branch,
        })
    }

    async fn require_task_folder(
        &self,
        operation: &str,
        target: &str,
    ) -> Result<TaskFolder, TaskFolderError> {
        let found = self.store().find_containing(target).await?;
        found.ok_or_else(|| {
            let detail = format!("\"{target}\" is not inside a task folder.");
            refusal(operation, detail)
        })
    }

    /// Finds the task folder an addition is for. It writes nothing.
    pub async fn requested_addition(
        &self,
        input: AddRepository,
    ) -> Result<RequestedAddition, TaskFolderError> {
        let thread = self.worktree_thread(&input.thread_id).await?;
        let start_from_origin = match input.start_from_origin {
            Some(start_from_origin) => start_from_origin,
            None => self.starts_from_origin(ADD, &thread.project_id).await?,
        };
        let found = self.require_task_folder(ADD, &thread.worktree_path).await?;
        Ok(RequestedAddition {
            input,
            thread,
            start_from_origin,
            workspace: path_resolve(&[&found.project_path]),
            root: found.root,
        })
    }

    /// Gives a tracked Git folder its worktree in a thread's task folder, on the thread's branch.
    /// `node_lease` is Node's lease on the workspace. It is held until the worktree is there, or
    /// what a failure or a dropped call left is put back.
    pub async fn add_repository(
        self: &Arc<Self>,
        requested: RequestedAddition,
        node_lease: impl Send + 'static,
    ) -> Result<TaskFolder, TaskFolderError> {
        let service = Arc::clone(self);
        let add = |interrupt| async move {
            let added = service.add_repository_apart(requested, &interrupt).await;
            drop(node_lease);
            added
        };
        apart(self.ending, ADD, add).await
    }

    async fn add_repository_apart(
        &self,
        requested: RequestedAddition,
        interrupt: &Interrupt,
    ) -> Result<TaskFolder, TaskFolderError> {
        let RequestedAddition {
            input,
            thread,
            start_from_origin,
            root,
            workspace,
        } = requested;
        let add = async {
            interrupt.check()?;
            // Read again under the lease: another add may have landed.
            let task_folder = self.require_task_folder(ADD, &root).await?;
            let branch = self.checked_out_branch(&task_folder, thread.branch).await;
            let addition = (self.prepare(&task_folder, &input.repository_path, branch)).await?;
            self.check_out_addition(task_folder, &addition, start_from_origin, interrupt)
                .await
        };
        with_workspace_lease(&workspace, add).await
    }

    /// The thread's record lags a rename of its branch, so a checkout says which one it is.
    async fn checked_out_branch(&self, task_folder: &TaskFolder, recorded: String) -> String {
        let checked_out = if task_folder.project_is_worktree {
            Some(&task_folder.project_path)
        } else {
            (task_folder.repositories.first()).map(|repository| &repository.worktree_path)
        };
        let Some(checked_out) = checked_out else {
            return recorded;
        };
        let current = self.deps.git.current_branch(checked_out).await;
        current.ok().flatten().unwrap_or(recorded)
    }

    /// Makes room for the worktree, or says why there can be none.
    async fn prepare(
        &self,
        task_folder: &TaskFolder,
        requested: &str,
        branch: String,
    ) -> Result<Addition, TaskFolderError> {
        let project = self.read_project(ADD, &task_folder.project_id).await?;
        let repository_path = path_resolve(&[requested]);
        let tracked = self.tracked_folders(&project.folders).await;
        let folder = (tracked.into_iter())
            .find(|candidate| path_resolve(&[&candidate.path]) == repository_path);
        let Some(folder) = folder else {
            return Err(refused(format!(
                "\"{requested}\" is not a tracked folder of the project."
            )));
        };
        let name = folder.name;
        if !self.is_repository(&repository_path) {
            return Err(refused(format!("\"{requested}\" is not a Git repository.")));
        }
        if self.is_submodule(&repository_path) {
            return Err(refused(format!(
                "{name} is a submodule, so it comes with its repository."
            )));
        }
        if (task_folder.repositories.iter()).any(|entry| entry.repository_path == repository_path) {
            return Err(refused(format!(
                "{name} already has a worktree in this thread."
            )));
        }
        if !is_within_root(&repository_path, &task_folder.anchor) {
            return Err(refused(format!(
                "{name} lies outside the folders this thread's worktree was laid out for. Start a new worktree thread to include it."
            )));
        }
        let project_root = &task_folder.project_root;
        let worktree_path = mapped(&task_folder.root, &task_folder.anchor, &repository_path);
        let inside_linked_project = !task_folder.project_is_worktree
            && is_within_root(&repository_path, project_root)
            && repository_path != *project_root;
        let was_linked = inside_linked_project && std::fs::read_link(&worktree_path).is_ok();
        let files = self.file_system.as_ref();
        let opened = if inside_linked_project {
            let relative = path_relative(project_root, &repository_path);
            open_linked_path(files, project_root, &task_folder.project_path, &relative)
                .map_err(|cause| fail_git(ADD, "Could not prepare the folder", cause))?
        } else {
            true
        };
        if !opened || occupied(files, &worktree_path) {
            return Err(refused(format!(
                "{worktree_path} already holds files, so no worktree can go there."
            )));
        }
        Ok(Addition {
            checkout: TaskFolderCheckout {
                worktree_path,
                repository_path,
            },
            name,
            branch,
            was_linked,
        })
    }

    async fn check_out_addition(
        &self,
        mut task_folder: TaskFolder,
        addition: &Addition,
        start_from_origin: bool,
        interrupt: &Interrupt,
    ) -> Result<TaskFolder, TaskFolderError> {
        let Addition {
            checkout,
            name,
            branch,
            ..
        } = addition;
        let repository = &checkout.repository_path;
        let listing = self.deps.git.list_local_branch_names(repository).await;
        let existing = match listing {
            Ok(names) => names.contains(branch),
            Err(cause) => {
                addition.relink();
                return Err(fail_git(ADD, "Could not list branches", cause));
            }
        };
        let made = self.make_worktree(checkout, branch, existing, start_from_origin);
        if let Err(cause) = made.await {
            addition.relink();
            let prefix = format!("Could not create the {name} worktree");
            return Err(fail_git(ADD, &prefix, cause));
        }
        task_folder.repositories.push(TaskFolderRepository {
            repository_path: repository.clone(),
            worktree_path: checkout.worktree_path.clone(),
            name: name.clone(),
        });
        let recorded = match interrupt.check() {
            Ok(()) => self.store().put(&task_folder).await,
            cancelled => cancelled,
        };
        if let Err(error) = recorded {
            let delete_branch = (!existing).then_some(branch.as_str());
            if let Err(cause) = self.remove_checkout(checkout, true, delete_branch).await {
                tracing::warn!(repository, %cause, "Could not remove an unrecorded worktree");
            }
            addition.relink();
            return Err(error);
        }
        Ok(task_folder)
    }

    async fn make_worktree(
        &self,
        checkout: &TaskFolderCheckout,
        branch: &str,
        existing: bool,
        start_from_origin: bool,
    ) -> Result<(), Value> {
        let repository = &checkout.repository_path;
        make_directory(&dirname(&checkout.worktree_path))?;
        let start;
        let mut input = CreateWorktreeInput {
            cwd: repository,
            // The thread's branch is already there, so it is checked out, not started again.
            ref_name: branch,
            new_ref_name: None,
            base_ref_name: None,
            path: Some(&checkout.worktree_path),
        };
        if !existing {
            start = (self.repository_start(repository, start_from_origin, None)).await?;
            input.ref_name = &start.ref_name;
            input.new_ref_name = Some(branch);
            input.base_ref_name = Some(&start.base_ref_name);
        }
        self.deps.git.create_worktree(input).await.map(|_| ())
    }

    /// Renames the branch in every checkout to one name free in all of them, and answers it.
    pub async fn rename_branch(
        self: &Arc<Self>,
        input: RenameTaskFolderBranch,
    ) -> Result<String, TaskFolderError> {
        let service = Arc::clone(self);
        let rename = |interrupt| async move { service.rename_apart(input, &interrupt).await };
        apart(self.ending, "create", rename).await
    }

    async fn rename_apart(
        &self,
        input: RenameTaskFolderBranch,
        interrupt: &Interrupt,
    ) -> Result<String, TaskFolderError> {
        let task_folder = self.require_task_folder("create", &input.root).await?;
        let cwds: Vec<_> = (task_folder
            .project_is_worktree
            .then_some(task_folder.project_path))
        .into_iter()
        .chain((task_folder.repositories.into_iter()).map(|entry| entry.worktree_path))
        .collect();
        if cwds.is_empty() || input.old_branch == input.new_branch {
            return Ok(input.old_branch);
        }
        let failed = |cause| fail_git("create", "Could not rename the branch", cause);
        let branch = if input.exact_name {
            input.new_branch
        } else {
            let mut names = self.branch_names(&cwds).await.map_err(failed)?;
            for listed in &mut names {
                listed.retain(|existing| *existing != input.old_branch);
            }
            free_branch_name("create", &input.new_branch, &names)?
        };
        let git = &self.deps.git;
        for (renamed, cwd) in cwds.iter().enumerate() {
            let answer = match interrupt.check() {
                Ok(()) => git
                    .rename_branch(cwd, &input.old_branch, &branch)
                    .await
                    .map_err(failed),
                cancelled => cancelled,
            };
            let Err(error) = answer else {
                continue;
            };
            // One name everywhere or the old one everywhere.
            for cwd in &cwds[..renamed] {
                let back = git.rename_branch(cwd, &branch, &input.old_branch).await;
                if let Err(cause) = back {
                    tracing::warn!(cwd, %cause, "Could not put a branch's old name back");
                }
            }
            return Err(error);
        }
        Ok(branch)
    }
}

impl Addition {
    /// The link the worktree took the place of comes back when the worktree does not stay.
    fn relink(&self) {
        if !self.was_linked {
            return;
        }
        let worktree = &self.checkout.worktree_path;
        // Git may or may not have left an empty folder where the link was.
        let _maybe_absent = remove_empty_directory(worktree);
        if let Err(cause) = symlink(&self.checkout.repository_path, worktree) {
            tracing::warn!(worktree, %cause, "Could not put a folder's link back");
        }
    }
}

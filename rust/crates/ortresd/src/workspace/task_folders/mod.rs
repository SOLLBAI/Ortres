#![allow(dead_code)]

//! `apps/server/src/workspace/TaskFolders.ts`: the folder that holds one thread's worktrees of a
//! project's repositories. Its `layoutCommands` are answered by [`crate::task_folder`].
//!
//! The steps of a restore that change files run on the caller's thread, not on the blocking pool:
//! a pool thread would go on after a dropped restore gave its lease up.
//!
//! Dropping a restore, and so `restore_missing_worktree`, blocks its thread until Git and the
//! project's layout command have ended: see [`crate::git::ended_on_drop`].

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::t3_project_file::parse_t3_project_file;
use ortres_store::project_store::{
    ProjectRow, ProjectStoreV2Error, find_active_project_by_workspace_root, get_project,
};
use serde_json::{Map, Value};

use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind};
use crate::nested_defect::{defect, file_system_defect};
use crate::project::project_service::defect::store_defect;
use crate::project::project_service::{ServerSettingsService, blocking};
use crate::workspace::restore_missing_worktree::{
    RecreateCause, RecreateCheckout, RestoreTaskFolderInput, TaskFolderCheckout, TaskFolders,
};
use crate::workspace::workspace_folders::{
    FolderFileSystem, HostFolderFileSystem, ProjectFolders, TaskFolder, TaskFolderRepository,
    project_folders,
};
use crate::workspace_paths::{path_relative, path_resolve};
use crate::worktrees_directory::{dirname, join};

mod change;
mod create;
mod interrupt;
mod layout_command;
mod links;
mod plan;
mod remove;
pub mod rpc;
#[cfg(test)]
mod service_tests;
pub mod store;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;
mod types;

pub use layout_command::project_commands_for_agent;
pub use types::*;

use layout_command::{LayoutCommand, LayoutRun};
use links::link_folder;
use store::TaskFolderStore;

const T3_PROJECT_FILE_NAME: &str = "t3.json";
/// Each worktree is a checkout: enough at once to finish four repositories together, few enough to
/// leave Git's server-wide process slots to running threads.
const REPOSITORY_CONCURRENCY: usize = 4;

/// What the service takes from its context.
pub struct TaskFolderServiceDeps {
    pub sql: SqlClient,
    pub store: TaskFolderStore,
    pub git: Arc<dyn TaskFolderGit>,
    pub server_settings: Arc<dyn ServerSettingsService>,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// `ManagedPolicy.deniedBy(managedPolicy, "worktreeLayoutCommands")`.
    pub layout_commands_off_by: Option<String>,
    /// `managedRuntimeModeDenial(managedPolicy.summary, "full-access")`, set when the
    /// administrator's limit leaves no thread in Full access.
    pub full_access_off: Option<String>,
}

/// What a test runs in between, or makes fail.
#[cfg(test)]
#[derive(Default)]
pub struct Hooks {
    /// After each read of an approval.
    pub on_approval_read: Mutex<Option<crate::test_git_workflow::Hook>>,
    /// Before a layout command starts.
    pub on_layout_command: Mutex<Option<crate::test_git_workflow::Hook>>,
    /// What dropping a record fails with.
    pub forget_error: Mutex<Option<TaskFolderError>>,
}

#[cfg(test)]
async fn run_hook(hook: &Mutex<Option<crate::test_git_workflow::Hook>>) {
    let hook = (hook.lock().unwrap_or_else(PoisonError::into_inner)).clone();
    if let Some(hook) = hook {
        hook().await;
    }
}

pub struct TaskFolderService {
    deps: TaskFolderServiceDeps,
    file_system: Arc<dyn FolderFileSystem>,
    /// One at a time per project: the commands share the project folder, and its workspace files.
    layout_locks: KeyedLock<String>,
    /// Folders whose creation ended before the project's layout command started, while their
    /// record is still there: a later removal has nothing of the project's to tear down either.
    never_laid_out: Mutex<HashSet<String>>,
    #[cfg(test)]
    pub hooks: Hooks,
}

/// The members of a project's row this service reads.
struct StoredProject {
    project_id: String,
    title: String,
    folders: ProjectFolders,
}

impl From<ProjectRow> for StoredProject {
    fn from(row: ProjectRow) -> Self {
        Self {
            project_id: row.project_id,
            title: row.title,
            folders: ProjectFolders {
                workspace_root: row.workspace_root,
                // The store decoded the column as this list.
                tracked_folders: serde_json::from_value(row.tracked_folders).unwrap_or_default(),
            },
        }
    }
}

/// An error of this service's own, without a cause.
fn refusal(operation: &str, detail: String) -> TaskFolderError {
    TaskFolderError {
        operation: operation.to_owned(),
        detail,
        cause: None,
    }
}

/// `failureDetail`, for an error as JSON.
fn failure_detail(cause: &Value) -> String {
    match cause["detail"].as_str() {
        Some(detail) => detail.to_owned(),
        None => (defect(cause)["message"].as_str().unwrap_or_default()).to_owned(),
    }
}

/// `fail`, for an error as JSON.
fn fail_git(operation: &str, prefix: &str, cause: Value) -> TaskFolderError {
    TaskFolderError {
        operation: operation.to_owned(),
        detail: format!("{prefix}: {}", failure_detail(&cause)),
        cause: Some(defect(&cause)),
    }
}

/// `fail`, for a file system error that does not say which path it is about.
fn fail(operation: &str, prefix: &str, cause: impl ToString) -> TaskFolderError {
    fail_git(operation, prefix, Value::String(cause.to_string()))
}

fn restore_failed(cause: io::Error) -> TaskFolderError {
    fail("create", "Could not restore the worktrees", cause)
}

/// `fileSystem.makeDirectory(path, { recursive: true })`.
fn make_directory(path: &str) -> Result<(), Value> {
    std::fs::create_dir_all(path).map_err(|cause| file_system_defect("makeDirectory", path, &cause))
}

/// Where the task folder at `root` holds what is at `source`.
fn mapped(root: &str, anchor: &str, source: &str) -> String {
    match path_relative(anchor, source).as_str() {
        "" => root.to_owned(),
        relative => join(root, relative),
    }
}

fn project_not_read(operation: &str, cause: &ProjectStoreV2Error) -> TaskFolderError {
    fail_git(operation, "Could not read the project", store_defect(cause))
}

impl From<TaskFolderError> for RecreateCause {
    fn from(error: TaskFolderError) -> Self {
        Self::Other(error.to_json())
    }
}

fn depth(target: &str) -> usize {
    Path::new(&path_resolve(&[target])).components().count()
}

impl TaskFolderService {
    pub fn new(deps: TaskFolderServiceDeps) -> Self {
        Self {
            deps,
            file_system: Arc::new(HostFolderFileSystem),
            layout_locks: keyed_lock::make(),
            never_laid_out: Mutex::default(),
            #[cfg(test)]
            hooks: Hooks::default(),
        }
    }

    fn never_laid_out(&self) -> MutexGuard<'_, HashSet<String>> {
        (self.never_laid_out.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    pub fn store(&self) -> &TaskFolderStore {
        &self.deps.store
    }

    fn exists(&self, target: &str) -> bool {
        self.file_system.exists(target)
    }

    fn is_repository(&self, folder: &str) -> bool {
        self.exists(&join(folder, ".git"))
    }

    fn read(&self, folder: &str, name: &str) -> String {
        let path = join(folder, name);
        self.file_system.read_file_string(&path).unwrap_or_default()
    }

    fn real(&self, target: &str) -> String {
        let real = self.file_system.real_path(target);
        real.unwrap_or_else(|_| target.to_owned())
    }

    /// `projectFile`.
    fn project_file(&self, project_root: &str) -> Option<Map<String, Value>> {
        let path = join(project_root, T3_PROJECT_FILE_NAME);
        parse_t3_project_file(&self.file_system.read_file_string(&path).ok()?)
    }

    /// Whether the project lays its own thread folder out.
    fn has_worktree_layout(&self, project_root: &str) -> bool {
        let file = self.project_file(project_root);
        file.is_some_and(|file| file.get("worktreeLayout").is_some_and(|it| !it.is_null()))
    }

    /// The layout command of a restore, which goes on without the command when it fails.
    async fn restore_layout(
        &self,
        text: &str,
        input: &RestoreTaskFolderInput<'_>,
        repositories: &[TaskFolderRepository],
    ) {
        let repositories: Vec<_> = (repositories.iter())
            .map(|repository| repository.repository_path.clone())
            .collect();
        let run = LayoutRun {
            operation: "create",
            kind: WorktreeLayoutCommandKind::Create,
            project_commands: &input.project_commands.into(),
            task_folder: &input.task_folder,
            branch: input.branch,
            base_branch: None,
            repositories: &repositories,
        };
        let ran = self.run_layout_command(&run, text, async { Ok(Some(|| {})) });
        if let Err(error) = ran.await {
            let root = &input.task_folder.root;
            tracing::warn!(root, cause = ?error.cause, "{}", error.detail);
        }
    }

    /// `gitDirPointer`: where a folder's `.git` file points, or `None` when `.git` is a directory
    /// or absent.
    fn git_dir_pointer(&self, folder: &str) -> Option<String> {
        let pointer = self.read(folder, ".git");
        let git_dir = pointer
            .lines()
            .find_map(|line| line.strip_prefix("gitdir:"));
        let git_dir = git_dir?.trim();
        (!git_dir.is_empty()).then(|| path_resolve(&[folder, git_dir]))
    }

    /// `commonGitDir`. A repository that is itself a linked worktree registers worktrees under the
    /// Git dir it shares.
    fn common_git_dir(&self, repository_path: &str) -> String {
        let Some(git_dir) = self.git_dir_pointer(repository_path) else {
            return join(repository_path, ".git");
        };
        match self.read(&git_dir, "commondir").trim() {
            "" => git_dir,
            common => path_resolve(&[&git_dir, common]),
        }
    }

    /// `linkedGitDir`: the checkout's own Git directory when it is a worktree linked to its
    /// repository.
    fn linked_git_dir(&self, checkout: &TaskFolderCheckout) -> Option<String> {
        let git_dir = self.git_dir_pointer(&checkout.worktree_path)?;
        let common = self.real(&self.common_git_dir(&checkout.repository_path));
        if !is_within_root(&self.real(&git_dir), &join(&common, "worktrees")) {
            return None;
        }
        // Git registers one path per worktree: a copy of the checkout elsewhere points here too.
        let registered = self.read(&git_dir, "gitdir");
        let registered = registered.trim();
        let is_registered = !registered.is_empty()
            && self.real(&dirname(registered)) == self.real(&checkout.worktree_path);
        is_registered.then_some(git_dir)
    }

    /// What a layout command leaves must be a checkout this service can later remove, restore and
    /// rename: a worktree linked to the repository, on the thread's branch. `None` when it is.
    fn unadoptable(&self, checkout: &TaskFolderCheckout, branch: &str) -> Option<String> {
        let TaskFolderCheckout {
            worktree_path,
            repository_path,
        } = checkout;
        let Some(git_dir) = self.linked_git_dir(checkout) else {
            return Some(format!(
                "{worktree_path} is not a Git worktree of {repository_path}"
            ));
        };
        let on_branch = self.read(&git_dir, "HEAD").trim() == format!("ref: refs/heads/{branch}");
        (!on_branch).then(|| format!("{worktree_path} is not on the branch {branch}"))
    }

    async fn read_project(
        &self,
        operation: &str,
        project_id: &str,
    ) -> Result<StoredProject, TaskFolderError> {
        let read = (self.deps.sql)
            .read(|connection| get_project(connection, project_id, false))
            .await;
        match read {
            Ok(Some(row)) => Ok(row.into()),
            Ok(None) => Err(refusal(
                operation,
                format!("Project {project_id} was not found."),
            )),
            Err(cause) => Err(project_not_read(operation, &cause)),
        }
    }

    /// `projects.findActiveByWorkspaceRoot`, for `plan`.
    async fn find_active_by_workspace_root(
        &self,
        workspace_root: &str,
    ) -> Result<Option<StoredProject>, TaskFolderError> {
        let read = (self.deps.sql)
            .read(|connection| find_active_project_by_workspace_root(connection, workspace_root))
            .await;
        let row = read.map_err(|cause| project_not_read("plan", &cause))?;
        Ok(row.map(StoredProject::from))
    }

    /// `trackedFolders`: read from disk each time.
    async fn tracked_folders(&self, project: &ProjectFolders) -> Vec<ProjectTrackedFolder> {
        let file_system = Arc::clone(&self.file_system);
        let home = self.deps.home_directory.clone();
        let project = project.clone();
        blocking(move || project_folders(file_system.as_ref(), &home, &project)).await
    }

    /// Whether a package manager replaced an excluded dependency's worktree with its own clone.
    fn is_cloned(
        &self,
        task_folder: &TaskFolder,
        ignored: &[String],
        repository: &TaskFolderRepository,
    ) -> bool {
        let dot_git = join(&repository.worktree_path, ".git");
        (ignored.iter()).any(|root| is_within_root(&repository.repository_path, root))
            && is_within_root(&repository.repository_path, &task_folder.project_root)
            && is_within_root(&repository.worktree_path, &task_folder.project_path)
            && std::fs::symlink_metadata(dot_git).is_ok_and(|entry| entry.is_dir())
    }

    /// The repositories to restore. The thread resumes without a cloned one instead of refusing
    /// the clone, unless the project tracks it by hand.
    async fn repositories_to_restore(
        &self,
        task_folder: &TaskFolder,
    ) -> Result<Vec<TaskFolderRepository>, TaskFolderError> {
        let file = self.project_file(&task_folder.project_root);
        let ignored: Vec<_> = (file.as_ref())
            .and_then(|file| file.get("ignoreRepositories")?.as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|entry| path_resolve(&[&task_folder.project_root, entry]))
            .collect();
        let is_cloned =
            |repository: &TaskFolderRepository| self.is_cloned(task_folder, &ignored, repository);
        if !task_folder.repositories.iter().any(is_cloned) {
            return Ok(task_folder.repositories.clone());
        }
        let project = self.read_project("create", &task_folder.project_id).await?;
        let explicit: HashSet<_> = (project.folders.tracked_folders.iter())
            .filter(|folder| folder.discovered != Some(true))
            .map(|folder| path_resolve(&[&folder.path]))
            .collect();
        let repositories: Vec<_> = (task_folder.repositories.iter())
            .filter(|repository| {
                !is_cloned(repository)
                    || explicit.contains(&path_resolve(&[&repository.repository_path]))
            })
            .cloned()
            .collect();
        if repositories.len() < task_folder.repositories.len() {
            let kept = TaskFolder {
                repositories: repositories.clone(),
                ..task_folder.clone()
            };
            self.deps.store.put(&kept).await?;
        }
        Ok(repositories)
    }

    async fn recreate_missing(
        &self,
        checkout: TaskFolderCheckout,
        recreate: &RecreateCheckout<'_>,
    ) -> Result<(), RecreateCause> {
        if self.is_repository(&checkout.worktree_path) {
            // Another checkout in its place is not the thread's: resuming there would work on it.
            if self.linked_git_dir(&checkout).is_some() {
                return Ok(());
            }
            let TaskFolderCheckout {
                worktree_path,
                repository_path,
            } = checkout;
            return Err(refusal(
                "create",
                format!(
                    "{worktree_path} holds a checkout that is not a worktree of {repository_path}. Move it away to restore the thread's worktree."
                ),
            )
            .into());
        }
        std::fs::create_dir_all(dirname(&checkout.worktree_path)).map_err(restore_failed)?;
        recreate(checkout).await
    }

    /// The project folder of a task folder whose project is not a repository.
    async fn relink_project_folder(
        &self,
        task_folder: &TaskFolder,
        repositories: &[TaskFolderRepository],
    ) -> Result<(), TaskFolderError> {
        let project = self.read_project("create", &task_folder.project_id).await?;
        let tracked = self.tracked_folders(&project.folders).await;
        // A recorded repository the project no longer tracks still gets its worktree, never a link.
        let tracked: Vec<_> = (tracked.iter())
            .map(|folder| path_resolve(&[&folder.path]))
            .filter(|folder| self.is_repository(folder))
            .chain(
                repositories
                    .iter()
                    .map(|entry| entry.repository_path.clone()),
            )
            .collect();
        link_folder(
            self.file_system.as_ref(),
            &task_folder.project_root,
            &task_folder.project_path,
            &tracked,
            None,
        )
        .map_err(restore_failed)
    }

    async fn restore(&self, input: RestoreTaskFolderInput<'_>) -> Result<(), RecreateCause> {
        let task_folder = &input.task_folder;
        let mut repositories = self.repositories_to_restore(task_folder).await?;
        let present = self.exists(&task_folder.project_path)
            && (repositories.iter()).all(|repository| self.exists(&repository.worktree_path));
        // A project that lays its own folder out rebuilds it; whatever is still missing after that
        // comes back as a plain checkout below.
        if !present {
            let commands = input.project_commands.into();
            let layout = self.layout_command(
                &task_folder.project_id,
                &task_folder.project_root,
                WorktreeLayoutCommandKind::Create,
                &commands,
            );
            match layout.await {
                None => {}
                Some(LayoutCommand::Refused(reason)) => tracing::info!(
                    root = task_folder.root,
                    reason,
                    "Restoring plain checkouts in place of the project's worktree layout"
                ),
                Some(LayoutCommand::Cleared(text)) => {
                    std::fs::create_dir_all(&task_folder.root).map_err(restore_failed)?;
                    self.restore_layout(&text, &input, &repositories).await;
                }
            }
        }
        if task_folder.project_is_worktree {
            let project = TaskFolderCheckout {
                worktree_path: task_folder.project_path.clone(),
                repository_path: task_folder.project_root.clone(),
            };
            self.recreate_missing(project, input.recreate).await?;
        } else if !self.exists(&task_folder.project_path) {
            self.relink_project_folder(task_folder, &repositories)
                .await?;
        }
        repositories.sort_by_key(|repository| depth(&repository.worktree_path));
        for repository in repositories {
            let checkout = TaskFolderCheckout {
                worktree_path: repository.worktree_path,
                repository_path: repository.repository_path,
            };
            self.recreate_missing(checkout, input.recreate).await?;
        }
        Ok(())
    }
}

impl TaskFolders for TaskFolderService {
    fn find<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Result<Option<TaskFolder>, Value>> {
        Box::pin(async move {
            let found = self.deps.store.find_containing(target).await;
            found.map_err(|error| error.to_json())
        })
    }

    fn restore<'a>(
        &'a self,
        input: RestoreTaskFolderInput<'a>,
    ) -> BoxFuture<'a, Result<(), RecreateCause>> {
        Box::pin(self.restore(input))
    }
}

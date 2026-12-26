#![allow(dead_code)]

//! `find` and `restore` of `apps/server/src/workspace/TaskFolders.ts`. The rest of the service has
//! no Rust version yet.
//!
//! The steps of a restore that change files run on the caller's thread, not on the blocking pool:
//! a pool thread would go on after a dropped restore gave its lease up.
//!
//! Dropping a restore, and so `restore_missing_worktree`, blocks its thread until Git and the
//! project's layout command have ended: see [`crate::git::ended_on_drop`].

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::host_process::is_windows;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::t3_project_file::parse_t3_project_file;
use ortres_shared::windows_system::windows_system32_path;
use serde_json::{Map, Value};

use crate::git::{Collect, collect, ended_on_drop};
use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind, is_approved};
use crate::project::project_service::blocking;
use crate::workspace::restore_missing_worktree::{
    ProjectCommands, RecreateCause, RecreateCheckout, RestoreTaskFolderInput, TaskFolderCheckout,
    TaskFolders,
};
use crate::workspace::workspace_folders::{
    FolderFileSystem, GetProjectFn, HostFolderFileSystem, ProjectFolders, TaskFolder,
    TaskFolderRepository, project_folders,
};
use crate::workspace_paths::path_resolve;
use crate::worktrees_directory::{dirname, join};

pub mod store;
#[cfg(test)]
mod tests;

use store::TaskFolderStore;

const T3_PROJECT_FILE_NAME: &str = "t3.json";
const LAYOUT_COMMAND_TIMEOUT: Duration = Duration::from_millis(600_000);
/// `DEFAULT_MAX_OUTPUT_BYTES` of `VcsProcess.ts`.
const LAYOUT_COMMAND_MAX_OUTPUT: usize = 1_000_000;

/// What the service takes from its context.
pub struct TaskFolderServiceDeps {
    pub sql: SqlClient,
    pub store: TaskFolderStore,
    /// `ProjectStoreV2.get`.
    pub get_project: GetProjectFn,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// `ManagedPolicy.deniedBy(managedPolicy, "worktreeLayoutCommands")`.
    pub layout_commands_off_by: Option<String>,
}

pub struct TaskFolderService {
    deps: TaskFolderServiceDeps,
    file_system: Arc<dyn FolderFileSystem>,
    /// One at a time per project: the commands share the project folder, and its workspace files.
    layout_locks: KeyedLock<String>,
}

/// What `layoutCommand` answers: the text that may run, or why it stays unrun, worded to end a
/// sentence about the command.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LayoutCommand {
    Cleared(String),
    Refused(String),
}

/// `fail`, for a file system error.
fn fail(operation: &str, prefix: &str, cause: impl ToString) -> TaskFolderError {
    let cause = cause.to_string();
    TaskFolderError {
        operation: operation.to_owned(),
        detail: format!("{prefix}: {cause}"),
        cause: Some(Value::String(cause)),
    }
}

fn restore_failed(cause: std::io::Error) -> TaskFolderError {
    fail("create", "Could not restore the worktrees", cause)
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
        }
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

    /// `layoutCommand` for `create`: the project's command as its file holds it now. The text
    /// checked is the text run, so a file that changes in between changes nothing.
    async fn layout_command(
        &self,
        task_folder: &TaskFolder,
        project_commands: ProjectCommands,
    ) -> Option<LayoutCommand> {
        let kind = WorktreeLayoutCommandKind::Create;
        let file = self.project_file(&task_folder.project_root)?;
        let text = file.get("worktreeLayout")?.get(kind.as_str())?.as_str()?;
        let refuse = |refusal: &str| Some(LayoutCommand::Refused(refusal.to_owned()));
        if project_commands == ProjectCommands::RequestNotPermitted {
            return refuse("which this request is not permitted to run.");
        }
        if let Some(organization) = &self.deps.layout_commands_off_by {
            return refuse(&format!(
                "and {organization}'s policy does not allow project worktree layout commands."
            ));
        }
        let approved = self
            .deps
            .sql
            .read(|connection| is_approved(connection, &task_folder.project_id, kind, text))
            .await
            // An approval that cannot be read is not one.
            .unwrap_or_else(|error| {
                tracing::warn!(cause = ?error.cause, "{}", error.detail);
                false
            });
        if !approved {
            return refuse(
                "which nobody has approved as it is written now. Review and approve it in the web or desktop app, under Worktree layout in the project's settings or when starting a worktree thread there.",
            );
        }
        Some(LayoutCommand::Cleared(text.to_owned()))
    }

    /// `runLayoutCommand` of a restore, which goes on without the command when it fails.
    async fn run_layout_command(
        &self,
        text: &str,
        input: &RestoreTaskFolderInput<'_>,
        repositories: &[TaskFolderRepository],
    ) {
        let task_folder = &input.task_folder;
        let run = async {
            // The wait for a turn can be long: who asked, the file and the approval are read again
            // once it comes, and only the text that passes then is run.
            let now = self.layout_command(task_folder, input.project_commands);
            match now.await {
                Some(LayoutCommand::Cleared(now)) if now == text => {}
                Some(LayoutCommand::Refused(refusal)) => return Err(refusal),
                _ => {
                    return Err(
                        "which changed while this request waited for its turn. Try again."
                            .to_owned(),
                    );
                }
            }
            let (command, args) = if is_windows() {
                let variable = |name: &str| std::env::var(name).ok();
                let command = windows_system32_path(&variable, "cmd.exe");
                (command, vec!["/d", "/s", "/c", text])
            } else {
                ("sh".to_owned(), vec!["-c", text])
            };
            let repositories: Vec<_> = (repositories.iter())
                .map(|repository| repository.repository_path.as_str())
                .collect();
            let repositories = repositories.join("\n");
            let env: [(&str, &str); 6] = [
                ("T3_PROJECT_ROOT", task_folder.project_root.as_str()),
                ("T3_WORKTREE_ROOT", &task_folder.root),
                ("T3_WORKTREE_PROJECT_PATH", &task_folder.project_path),
                ("T3_WORKTREE_BRANCH", input.branch),
                ("T3_WORKTREE_BASE", ""),
                ("T3_WORKTREE_REPOSITORIES", &repositories),
            ];
            // It runs in the environment Git gets, as `VcsProcess` runs both.
            let collected = ended_on_drop(collect(
                &command,
                &args,
                &task_folder.project_root,
                &env,
                None,
                Some(LAYOUT_COMMAND_TIMEOUT),
                LAYOUT_COMMAND_MAX_OUTPUT,
                true,
            ));
            match collected.await {
                Collect::Done(done) if done.code == Some(0) => Ok(()),
                Collect::Done(done) => Err(format!("which exited with code {:?}", done.code)),
                Collect::TimedOut => Err("which timed out".to_owned()),
                _ => Err("which could not be run".to_owned()),
            }
        };
        let ran = self
            .layout_locks
            .with_lock(task_folder.project_root.clone(), run)
            .await;
        if let Err(reason) = ran {
            tracing::warn!(
                root = task_folder.root,
                reason,
                "The project's worktree layout command failed"
            );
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

    /// `linkedGitDir`, as whether there is one: the checkout is a worktree linked to its repository.
    fn is_linked(&self, checkout: &TaskFolderCheckout) -> bool {
        let Some(git_dir) = self.git_dir_pointer(&checkout.worktree_path) else {
            return false;
        };
        let common = self.real(&self.common_git_dir(&checkout.repository_path));
        if !is_within_root(&self.real(&git_dir), &join(&common, "worktrees")) {
            return false;
        }
        // Git registers one path per worktree: a copy of the checkout elsewhere points here too.
        let registered = self.read(&git_dir, "gitdir");
        let registered = registered.trim();
        !registered.is_empty()
            && self.real(&dirname(registered)) == self.real(&checkout.worktree_path)
    }

    async fn read_project(&self, project_id: &str) -> Result<ProjectFolders, TaskFolderError> {
        let project = (self.deps.get_project)(project_id.to_owned())
            .await
            .map_err(|cause| fail("create", "Could not read the project", cause))?;
        project.ok_or_else(|| TaskFolderError {
            operation: "create".to_owned(),
            detail: format!("Project {project_id} was not found."),
            cause: None,
        })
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
        let project = self.read_project(&task_folder.project_id).await?;
        let explicit: HashSet<_> = (project.tracked_folders.iter())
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

    /// `linkFolder`. Stands in for a folder that is not a repository: every entry links to the
    /// original, so nothing is copied, except the folders that lead to a tracked repository, which
    /// are real so a worktree can sit in them.
    fn link_folder(
        &self,
        source: &str,
        target: &str,
        tracked_repositories: &[String],
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(target)?;
        for name in self.file_system.read_directory(source)? {
            let entry = join(source, &name);
            let link = join(target, &name);
            if name == ".git" || tracked_repositories.contains(&entry) || self.exists(&link) {
                continue;
            }
            if (tracked_repositories.iter()).any(|repository| is_within_root(repository, &entry)) {
                self.link_folder(&entry, &link, tracked_repositories)?;
            } else {
                symlink(&entry, &link)?;
            }
        }
        Ok(())
    }

    async fn recreate_missing(
        &self,
        checkout: TaskFolderCheckout,
        recreate: &RecreateCheckout<'_>,
    ) -> Result<(), RecreateCause> {
        if self.is_repository(&checkout.worktree_path) {
            // Another checkout in its place is not the thread's: resuming there would work on it.
            if self.is_linked(&checkout) {
                return Ok(());
            }
            let TaskFolderCheckout {
                worktree_path,
                repository_path,
            } = checkout;
            return Err(TaskFolderError {
                operation: "create".to_owned(),
                detail: format!(
                    "{worktree_path} holds a checkout that is not a worktree of {repository_path}. Move it away to restore the thread's worktree."
                ),
                cause: None,
            }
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
        let project = self.read_project(&task_folder.project_id).await?;
        let file_system = Arc::clone(&self.file_system);
        let home = self.deps.home_directory.clone();
        let tracked =
            blocking(move || project_folders(file_system.as_ref(), &home, &project)).await;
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
        self.link_folder(
            &task_folder.project_root,
            &task_folder.project_path,
            &tracked,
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
            let layout = self.layout_command(task_folder, input.project_commands);
            match layout.await {
                None => {}
                Some(LayoutCommand::Refused(reason)) => tracing::info!(
                    root = task_folder.root,
                    reason,
                    "Restoring plain checkouts in place of the project's worktree layout"
                ),
                Some(LayoutCommand::Cleared(text)) => {
                    std::fs::create_dir_all(&task_folder.root).map_err(restore_failed)?;
                    self.run_layout_command(&text, &input, &repositories).await;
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

/// `fileSystem.symlink`.
#[cfg(unix)]
fn symlink(target: &str, link: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// `fileSystem.symlink`. Node tells Windows what kind of link to make by what it points at.
#[cfg(windows)]
fn symlink(target: &str, link: &str) -> std::io::Result<()> {
    if std::fs::metadata(target).is_ok_and(|entry| entry.is_dir()) {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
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

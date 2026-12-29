//! Creating a task folder. A failure, or a caller that goes away, removes what the call created.
//!
//! The work runs in a task of its own, so that the rollback of a dropped creation reaches its end.
//! `git worktree add` is never cut short: a checkout stopped halfway is registered in its
//! repository without being known here, so nothing would remove it. A caller that is gone is
//! noticed between the steps, while the project's layout command runs, and while it waits its turn.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::stream::{self, StreamExt, TryStreamExt};
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;
use ortres_shared::branch_names::{
    flatten_temporary_worktree_branch_name, is_temporary_worktree_branch,
};
use serde_json::Value;

use super::interrupt::{Interrupt, apart};
use super::layout_command::{LayoutCommand, LayoutRun, layout_refused_detail};
use super::links::{link_folder, occupied};
use super::plan::{collides, free_branch_name};
use super::types::{
    BranchStart, CreateTaskFolder, CreatedTaskFolder, CreatedWorktree, ProjectCommandsNow,
    ProjectFolderWorktree, RemoveTaskFolder, RepositoryProgress,
};
use super::{REPOSITORY_CONCURRENCY, TaskFolderService, fail_git, make_directory, mapped, refusal};
use crate::git_worktree_run::CreateWorktreeInput;
use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind};
use crate::workspace::restore_missing_worktree::TaskFolderCheckout;
use crate::workspace::workspace_folders::{TaskFolder, TaskFolderRepository};
use crate::worktrees_directory::{basename, dirname};

const COULD_NOT_CREATE: &str = "Could not create the worktrees";
const COULD_NOT_LIST: &str = "Could not list branches";

/// What this attempt did, for the record and for a rollback.
#[derive(Default)]
struct Attempt {
    created: Vec<TaskFolderRepository>,
    /// A layout command may check out a branch that was already there; a rollback leaves it.
    had_branch: HashSet<String>,
    layout_started: bool,
    /// Where this attempt may make the branch: none of them had it when listed.
    branch_missing_in: HashSet<String>,
    /// Where this attempt made the branch: a checkout that fails halfway leaves it behind. Only a
    /// checkout it ran counts, and not one Git refused because another creation made it first.
    branch_made_in: Vec<String>,
    finished: usize,
    /// Whatever the project put at a skipped path also stands for the repositories inside it.
    skipped: Vec<String>,
    started_from_origin: bool,
}

struct Creation {
    service: Arc<TaskFolderService>,
    input: CreateTaskFolder,
    interrupt: Interrupt,
    branch: String,
    /// The folder as it is recorded before any checkout.
    empty: TaskFolder,
    checked_out_from: Vec<String>,
    attempt: Mutex<Attempt>,
}

fn strings<'a>(values: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    values.into_iter().cloned().collect()
}

impl TaskFolderService {
    pub(super) async fn branch_names(&self, cwds: &[String]) -> Result<Vec<Vec<String>>, Value> {
        let listings: Vec<_> = (cwds.iter())
            .map(|cwd| self.deps.git.list_local_branch_names(cwd))
            .collect();
        stream::iter(listings)
            .buffered(REPOSITORY_CONCURRENCY)
            .try_collect()
            .await
    }

    /// Creates the folder and every worktree on one branch name, which is `branch` unless a
    /// selected repository already has it.
    pub async fn create(
        self: &Arc<Self>,
        input: CreateTaskFolder,
    ) -> Result<CreatedTaskFolder, TaskFolderError> {
        let service = Arc::clone(self);
        let create = |interrupt| service.create_apart(input, interrupt);
        apart(self.ending, "create", create).await
    }

    async fn create_apart(
        self: Arc<Self>,
        input: CreateTaskFolder,
        interrupt: Interrupt,
    ) -> Result<CreatedTaskFolder, TaskFolderError> {
        let creation = Arc::new(self.claim(input, interrupt).await?);
        let created = creation.run().await;
        if created.is_err() {
            creation.roll_back().await;
        }
        created
    }

    /// Settles the branch name and makes the folder.
    async fn claim(
        self: Arc<Self>,
        input: CreateTaskFolder,
        interrupt: Interrupt,
    ) -> Result<Creation, TaskFolderError> {
        let plan = &input.plan;
        let list_failed = |cause| fail_git("create", COULD_NOT_LIST, cause);
        let paths = strings(plan.repositories.iter().map(|repository| &repository.path));
        let mut names = self.branch_names(&paths).await.map_err(list_failed)?;
        let project_names = if plan.project_is_repository {
            let listing = self.deps.git.list_local_branch_names(&plan.project_root);
            listing.await.map_err(list_failed)?
        } else {
            Vec::new()
        };
        let mut branch_missing_in: HashSet<String> = HashSet::new();
        names.push(project_names);
        let project_names = &names[names.len() - 1];
        // A temporary name nests under its prefix, which a repository may hold as a branch.
        let nests = |existing: &String| {
            let rest = input.branch.strip_prefix(existing.as_str());
            rest.is_some_and(|rest| rest.starts_with('/'))
        };
        let requested =
            if is_temporary_worktree_branch(&input.branch) && names.iter().flatten().any(nests) {
                flatten_temporary_worktree_branch_name(&input.branch)
            } else {
                input.branch.clone()
            };
        // A name the project folder already has is Git's to refuse, as for a single worktree.
        let branch = if (project_names.iter()).any(|existing| collides(existing, &requested)) {
            requested
        } else {
            free_branch_name("create", &requested, &names)?
        };
        let checked_out_from: Vec<_> = (plan.project_is_repository.then_some(&plan.project_root))
            .into_iter()
            .chain(&plan.tracked_repositories)
            .cloned()
            .collect();
        let project = plan.project_is_repository.then_some(&plan.project_root);
        for (path, names) in paths.iter().chain(project).zip(&names) {
            if !names.contains(&branch) {
                branch_missing_in.insert(path.clone());
            }
        }
        interrupt.check()?;
        let root = self.allocate_root(plan, &branch).await?;
        let empty = TaskFolder {
            project_id: plan.project_id.clone(),
            project_root: plan.project_root.clone(),
            anchor: plan.anchor.clone(),
            project_path: mapped(&root, &plan.anchor, &plan.project_root),
            project_is_worktree: plan.project_is_repository,
            repositories: Vec::new(),
            root,
        };
        Ok(Creation {
            service: self,
            input,
            interrupt,
            branch,
            empty,
            checked_out_from,
            attempt: Mutex::new(Attempt {
                branch_missing_in,
                ..Attempt::default()
            }),
        })
    }

    /// The worktree an existing thread asks for in its project folder: a task folder with the
    /// default repositories when the project there tracks Git folders. `None` otherwise, and for a
    /// request that names its path or checks out an existing branch, which stay a single worktree.
    pub async fn create_for_project_folder(
        self: &Arc<Self>,
        input: &ProjectFolderWorktree,
        project_commands: ProjectCommandsNow,
    ) -> Result<Option<CreatedWorktree>, TaskFolderError> {
        let Some((plan, branch)) = self.plan_for_project_folder(input).await? else {
            return Ok(None);
        };
        let start_from_origin = self.starts_from_origin("create", &plan.project_id).await?;
        let base = input.base_ref_name.as_ref().unwrap_or(&input.ref_name);
        let created = self.create(CreateTaskFolder {
            plan,
            branch,
            project_start: BranchStart {
                ref_name: input.ref_name.clone(),
                base_ref_name: base.clone(),
            },
            base_branch: Some(base.clone()),
            start_from_origin,
            project_commands,
            project_progress: None,
            on_claimed: None,
            on_repository: None,
        });
        let created = created.await?;
        Ok(Some(CreatedWorktree {
            path: created.task_folder.project_path,
            ref_name: created.branch,
        }))
    }
}

impl Creation {
    fn attempt(&self) -> MutexGuard<'_, Attempt> {
        self.attempt.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> TaskFolder {
        TaskFolder {
            repositories: self.attempt().created.clone(),
            ..self.empty.clone()
        }
    }

    fn created(&self, task_folder: TaskFolder, laid_out_by_project: bool) -> CreatedTaskFolder {
        CreatedTaskFolder {
            task_folder,
            branch: self.branch.clone(),
            laid_out_by_project,
            repositories_started_from_origin: self.attempt().started_from_origin,
        }
    }

    async fn run(self: &Arc<Self>) -> Result<CreatedTaskFolder, TaskFolderError> {
        // Recorded before any checkout, so an interrupted creation is still found and removed.
        self.service.store().put(&self.empty).await?;
        if let Some(on_claimed) = &self.input.on_claimed {
            let claimed = on_claimed(self.empty.clone(), self.branch.clone());
            let claimed = async move {
                claimed.await;
                Ok(())
            };
            self.interrupt.or(claimed).await?;
        }
        let kind = WorktreeLayoutCommandKind::Create;
        let (plan, commands) = (&self.input.plan, &self.input.project_commands);
        let layout =
            (self.service).layout_command(&plan.project_id, &plan.project_root, kind, commands);
        let created = match layout.await {
            None => self.check_out().await?,
            Some(LayoutCommand::Cleared(text)) => self.lay_out(text).await?,
            Some(LayoutCommand::Refused(reason)) => {
                return Err(refusal("create", layout_refused_detail(&reason)));
            }
        };
        self.service.store().put(&created.task_folder).await?;
        self.interrupt.check()?;
        Ok(created)
    }

    async fn run_layout_command(self: Arc<Self>, text: String) -> Result<(), TaskFolderError> {
        let plan = &self.input.plan;
        let repositories = strings(plan.repositories.iter().map(|repository| &repository.path));
        let run = LayoutRun {
            operation: "create",
            kind: WorktreeLayoutCommandKind::Create,
            project_commands: &self.input.project_commands,
            task_folder: &self.empty,
            branch: &self.branch,
            base_branch: self.input.base_branch.as_deref(),
            repositories: &repositories,
        };
        // Listed only now: a branch that appeared during the wait is not this attempt's to delete.
        // Noted only once the command is cleared: one refused after its wait made nothing to roll
        // back.
        let creation = self.as_ref();
        let in_its_turn = async {
            let before = (creation.service).branch_names(&creation.checked_out_from);
            let list_failed = |cause| fail_git("create", COULD_NOT_LIST, cause);
            let before = before.await.map_err(list_failed)?;
            Ok(Some(move || {
                let mut attempt = creation.attempt();
                for (repository, names) in creation.checked_out_from.iter().zip(before) {
                    if names.contains(&creation.branch) {
                        attempt.had_branch.insert(repository.clone());
                    } else {
                        attempt.branch_made_in.push(repository.clone());
                    }
                }
                attempt.layout_started = true;
            }))
        };
        (self.service)
            .run_layout_command(&run, &text, in_its_turn)
            .await
    }

    async fn lay_out(self: &Arc<Self>, text: String) -> Result<CreatedTaskFolder, TaskFolderError> {
        let command = Arc::clone(self).run_layout_command(text);
        let ran = self.interrupt.or(command).await;
        let (service, plan, empty) = (&self.service, &self.input.plan, &self.empty);
        // Whatever the command checked out where a repository belongs is the thread's. Adopted even
        // when the command failed, so the rollback removes it instead of leaking it.
        let mut refused = Vec::new();
        for repository in &plan.tracked_repositories {
            let checkout = TaskFolderCheckout {
                worktree_path: mapped(&empty.root, &empty.anchor, repository),
                repository_path: repository.clone(),
            };
            if !service.is_repository(&checkout.worktree_path) {
                continue;
            }
            match service.unadoptable(&checkout, &self.branch) {
                Some(reason) => refused.push(reason),
                None => self.attempt().created.push(TaskFolderRepository {
                    name: basename(repository).to_owned(),
                    repository_path: checkout.repository_path,
                    worktree_path: checkout.worktree_path,
                }),
            }
        }
        ran?;
        if !service.exists(&empty.project_path) {
            let detail = format!(
                "The project's worktree layout command left no folder at {}.",
                empty.project_path
            );
            return Err(refusal("create", detail));
        }
        let project_is_worktree =
            plan.project_is_repository && service.is_repository(&empty.project_path);
        if project_is_worktree {
            let checkout = TaskFolderCheckout {
                worktree_path: empty.project_path.clone(),
                repository_path: plan.project_root.clone(),
            };
            refused.extend(service.unadoptable(&checkout, &self.branch));
        }
        if !refused.is_empty() {
            let detail = format!(
                "The project's worktree layout command must make each checkout with git worktree add on the thread's branch: {}.",
                refused.join("; ")
            );
            return Err(refusal("create", detail));
        }
        let task_folder = TaskFolder {
            project_is_worktree,
            ..self.current()
        };
        Ok(self.created(task_folder, true))
    }

    /// Notes a checkout that ran, with the error it failed with.
    fn record_branch(&self, cwd: &str, error: Option<&Value>) {
        let refused = error.is_some_and(|error| {
            error["_tag"] == "GitCommandError"
                && error["operation"] == "GitVcsDriver.createWorktree.createBranch"
        });
        let mut attempt = self.attempt();
        if !refused && attempt.branch_missing_in.contains(cwd) {
            attempt.branch_made_in.push(cwd.to_owned());
        }
    }

    async fn check_out_branch(
        &self,
        cwd: &str,
        start: &BranchStart,
        path: &str,
        progress: Option<&dyn CreateWorktreeProgress>,
    ) -> Result<(), Value> {
        let input = CreateWorktreeInput {
            cwd,
            ref_name: &start.ref_name,
            new_ref_name: Some(&self.branch),
            base_ref_name: Some(&start.base_ref_name),
            path: Some(path),
        };
        let git = &self.service.deps.git;
        let created = git.create_worktree_reporting(input, progress, None);
        let created = created.await;
        self.record_branch(cwd, created.as_ref().err());
        created.map(|_| ())
    }

    async fn check_out(&self) -> Result<CreatedTaskFolder, TaskFolderError> {
        let (plan, project_path) = (&self.input.plan, &self.empty.project_path);
        let failed = |cause| fail_git("create", COULD_NOT_CREATE, cause);
        if plan.project_is_repository {
            make_directory(&dirname(project_path)).map_err(failed)?;
            let start = &self.input.project_start;
            let project = self.check_out_branch(
                &plan.project_root,
                start,
                project_path,
                self.input.project_progress.as_deref(),
            );
            project.await.map_err(failed)?;
        } else {
            let (source, target) = (plan.project_root.clone(), project_path.clone());
            let tracked = plan.tracked_repositories.clone();
            let linked = (self.service)
                .on_disk(move |files| link_folder(files, &source, &target, &tracked, None))
                .await;
            linked.map_err(failed)?;
        }
        // A repository inside another waits for the one that holds it.
        let mut levels: BTreeMap<usize, Vec<&ProjectTrackedFolder>> = BTreeMap::new();
        for repository in &plan.repositories {
            let holding = (plan.repositories.iter())
                .filter(|other| {
                    other.path != repository.path && is_within_root(&repository.path, &other.path)
                })
                .count();
            levels.entry(holding).or_default().push(repository);
        }
        for level in levels.into_values() {
            self.interrupt.check()?;
            // Every checkout runs to its end, also when another one fails.
            let checkouts: Vec<_> = (level.into_iter())
                .map(|repository| self.check_out_repository(repository))
                .collect();
            let exits: Vec<_> = stream::iter(checkouts)
                .buffered(REPOSITORY_CONCURRENCY)
                .collect()
                .await;
            exits.into_iter().collect::<Result<(), _>>()?;
        }
        Ok(self.created(self.current(), false))
    }

    async fn check_out_repository(
        &self,
        repository: &ProjectTrackedFolder,
    ) -> Result<(), TaskFolderError> {
        let is_skipped =
            (self.attempt().skipped.iter()).any(|outer| is_within_root(&repository.path, outer));
        let created = if is_skipped {
            None
        } else {
            let prefix = format!("Could not create the {} worktree", repository.name);
            let created = self.create_repository_worktree(repository).await;
            created.map_err(|cause| fail_git("create", &prefix, cause))?
        };
        let done = {
            let mut attempt = self.attempt();
            attempt.finished += 1;
            match created {
                None => attempt.skipped.push(repository.path.clone()),
                Some((created, from_origin)) => {
                    attempt.created.push(created);
                    attempt.started_from_origin |= from_origin;
                }
            }
            attempt.finished
        };
        if let Some(on_repository) = &self.input.on_repository {
            let progress = RepositoryProgress {
                name: repository.name.clone(),
                done,
                total: self.input.plan.repositories.len(),
            };
            on_repository(progress).await;
        }
        Ok(())
    }

    /// The repository's worktree, and whether it starts from the commit just fetched from its
    /// remote. `None` when something already stands in its place.
    async fn create_repository_worktree(
        &self,
        repository: &ProjectTrackedFolder,
    ) -> Result<Option<(TaskFolderRepository, bool)>, Value> {
        let (service, input) = (&self.service, &self.input);
        let worktree_path = mapped(&self.empty.root, &self.empty.anchor, &repository.path);
        // The project's own checkout (a post-checkout hook, say) already provided this repository.
        // A link counts even to an empty folder: Git would write the worktree through it.
        if std::fs::read_link(&worktree_path).is_ok()
            || occupied(service.file_system.as_ref(), &worktree_path)
        {
            return Ok(None);
        }
        make_directory(&dirname(&worktree_path))?;
        let base_branch = input.base_branch.as_deref();
        let start = service
            .repository_start(&repository.path, input.start_from_origin, base_branch)
            .await?;
        self.check_out_branch(&repository.path, &start, &worktree_path, None)
            .await?;
        let created = TaskFolderRepository {
            repository_path: repository.path.clone(),
            worktree_path,
            name: repository.name.clone(),
        };
        Ok(Some((created, start.ref_name != start.base_ref_name)))
    }

    /// Removes what this attempt created. The record is written first: a checkout the rollback
    /// cannot remove must still be known afterwards.
    async fn roll_back(&self) {
        let service = &self.service;
        let current = self.current();
        let root = &current.root;
        let (layout_started, had_branch, branch_made_in) = {
            let mut attempt = self.attempt();
            (
                attempt.layout_started,
                std::mem::take(&mut attempt.had_branch),
                std::mem::take(&mut attempt.branch_made_in),
            )
        };
        // So is whether the layout command started, for whoever removes what stays recorded.
        if !layout_started {
            TaskFolderService::never_laid_out().insert(root.clone());
        }
        if let Err(error) = service.store().put(&current).await {
            tracing::warn!(root, cause = ?error.cause, "{}", error.detail);
        }
        let input = RemoveTaskFolder {
            force: true,
            forget: true,
            project_commands: self.input.project_commands.clone(),
            delete_branch: Some(&self.branch),
            inspect: None,
        };
        let removed = service.remove_locked(&current, &input, &had_branch, layout_started);
        match removed.await {
            Ok(removal) if removal.kept.is_empty() => {}
            Ok(removal) => tracing::warn!(
                root,
                kept = ?removal.kept,
                "A failed task folder was not fully removed"
            ),
            Err(error) => tracing::warn!(root, cause = ?error.cause, "{}", error.detail),
        }
        // A checkout the layout command made and this service refused was deleted as files.
        let prunes: Vec<_> = (self.checked_out_from.iter())
            .map(|repository| service.prune(repository))
            .collect();
        let pruned = stream::iter(prunes).buffered(REPOSITORY_CONCURRENCY);
        pruned.collect::<Vec<()>>().await;
        // Only now that no checkout is registered on it; most went with their checkout.
        let deletes: Vec<_> = (branch_made_in.iter())
            .map(|repository| {
                service
                    .deps
                    .git
                    .delete_local_branch(repository, &self.branch)
            })
            .collect();
        let deleted = stream::iter(deletes).buffered(REPOSITORY_CONCURRENCY);
        let _already_gone = deleted.collect::<Vec<_>>().await;
    }
}

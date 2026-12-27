//! The worktree, or the task folder, that a preparation makes for its thread.

use std::sync::{Arc, Mutex, PoisonError};

use futures::TryFutureExt;
use ortres_shared::branch_names::{
    flatten_temporary_worktree_branch_name, is_temporary_worktree_branch,
};
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_start};
use serde_json::json;

use super::errors::{Failing, ThreadLaunchFailure, ThreadLaunchOperation, WorktreeBaseError};
use super::inputs::{
    CreateTaskFolder, CreateWorktreeError, CreateWorktreeInput, CreateWorktreeProgress,
    CreatedWorktree, LaunchGit, ProjectCommandsNow,
};
use super::prepare::{Created, Preparation, lock};
use super::worktree_base::{commit_ref, repository_paths, worktree_fallback_base};
use super::{ThreadLaunch, ThreadLaunchWorkspaceStrategy};
use crate::provider_session_manager::ProviderSessionClock;
use crate::provider_session_manager::fibers::{Interrupt, Stopped};
use crate::worktree_setup_tracker::{
    WorktreeSetupStageId, WorktreeSetupStagePatch, WorktreeSetupStageStatus, WorktreeSetupTracker,
};

type Stage<T> = Result<T, Stopped<ThreadLaunchFailure>>;

const PROVISION: ThreadLaunchOperation = ThreadLaunchOperation::ProvisionWorktree;

/// Where the new branch starts, and what the worktree records as its base.
struct Start {
    ref_name: String,
    base_ref_name: String,
}

/// `^\s*Submodule path '(.+)': `. Paths may contain quotes; git closes the path with `': `.
fn submodule_path(line: &str) -> Option<&str> {
    let rest = js_trim_start(line).strip_prefix("Submodule path '")?;
    let (path, _) = rest.rsplit_once("': ")?;
    (!path.is_empty()).then_some(path)
}

/// `line.trim().replace(/\s+/g, " ")`.
fn one_spaced(line: &str) -> String {
    let words = js_trim(line).split(is_js_space);
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// Writes how the worktree comes along into the thread's setup card, and notes what a cancel has to
/// take back.
struct WorktreeProgress {
    tracker: WorktreeSetupTracker,
    thread_id: String,
    branch: String,
    created: Arc<Mutex<Created>>,
    clock: Arc<dyn ProviderSessionClock>,
    is_git_clone_progress_line: fn(&str) -> bool,
    submodule_progress_reported_at: Mutex<Option<i64>>,
}

impl WorktreeProgress {
    fn detail(&self, stage: WorktreeSetupStageId, detail: String) {
        let patch = WorktreeSetupStagePatch {
            detail: Some(Some(detail)),
            ..WorktreeSetupStagePatch::default()
        };
        self.tracker.stage(&self.thread_id, stage, patch);
    }

    fn status(
        &self,
        stage: WorktreeSetupStageId,
        status: WorktreeSetupStageStatus,
        detail: Option<&str>,
    ) {
        self.tracker
            .stage_status(&self.thread_id, stage, status, detail.map(Some));
    }
}

impl CreateWorktreeProgress for WorktreeProgress {
    fn on_worktree_claimed(&self, path: &str) {
        let mut created = lock(&self.created);
        created.worktree_path = Some(path.to_owned());
        // A task folder has already claimed the name its repositories share.
        created.branch.get_or_insert_with(|| self.branch.clone());
    }

    fn on_checkout_progress(&self, percent: i64) {
        let patch = WorktreeSetupStagePatch {
            percent: Some(Some(percent)),
            ..WorktreeSetupStagePatch::default()
        };
        self.tracker
            .stage(&self.thread_id, WorktreeSetupStageId::Checkout, patch);
    }

    fn on_submodules_started(&self) {
        self.status(
            WorktreeSetupStageId::Checkout,
            WorktreeSetupStageStatus::Done,
            None,
        );
        self.status(
            WorktreeSetupStageId::Submodules,
            WorktreeSetupStageStatus::Running,
            None,
        );
    }

    fn on_submodules_disabled(&self, source: &str) {
        self.status(
            WorktreeSetupStageId::Submodules,
            WorktreeSetupStageStatus::Skipped,
            Some(&format!("disabled in {source}")),
        );
    }

    fn on_submodule_line(&self, line: &str) {
        if let Some(path) = submodule_path(line) {
            self.detail(WorktreeSetupStageId::Submodules, path.to_owned());
            return;
        }
        if !(self.is_git_clone_progress_line)(line) {
            return;
        }
        // Git redraws on every percent; hold the websocket to one update a second.
        let now = self.clock.now();
        let reported_at = self.submodule_progress_reported_at.lock();
        let mut reported_at = reported_at.unwrap_or_else(PoisonError::into_inner);
        if reported_at.is_some_and(|reported_at| now - reported_at < 1000) {
            return;
        }
        *reported_at = Some(now);
        drop(reported_at);
        self.detail(WorktreeSetupStageId::Submodules, one_spaced(line));
    }

    fn on_submodules_finished(&self, ok: bool, detail: Option<&str>) {
        let (status, detail) = if ok {
            (WorktreeSetupStageStatus::Done, None)
        } else {
            let detail = detail.unwrap_or("submodule checkout failed");
            (WorktreeSetupStageStatus::Warning, Some(detail))
        };
        self.status(WorktreeSetupStageId::Submodules, status, detail);
    }

    fn on_task_folder_claimed(&self, root: &str, project_path: &str, branch: &str) {
        *lock(&self.created) = Created {
            worktree_path: Some(project_path.to_owned()),
            branch: Some(branch.to_owned()),
            task_folder: Some(root.to_owned()),
        };
    }

    fn on_repository(&self, name: &str, done: usize, total: usize) {
        self.detail(
            WorktreeSetupStageId::Checkout,
            format!("{name} ({done} of {total})"),
        );
    }
}

/// A temporary branch name, flattened when a branch exists that one of its folders is named after.
async fn free_temporary_branch(
    git: &dyn LaunchGit,
    cwd: &str,
    branch: String,
    generated: bool,
    failing: Failing<'_>,
    interrupt: &Interrupt,
) -> Stage<String> {
    let folders = branch.match_indices('/').map(|(end, _)| end);
    for end in folders {
        let folder = format!("refs/heads/{}", &branch[..end]);
        let taken = git.has_commit(cwd, &folder);
        let taken = taken.map_err(|cause| failing.during(PROVISION, cause));
        if interrupt.attempt(taken).await? {
            return Ok(if generated {
                branch.replace('/', "-")
            } else {
                flatten_temporary_worktree_branch_name(&branch)
            });
        }
    }
    Ok(branch)
}

impl ThreadLaunch {
    /// Fetches what the strategy's base names, and falls back to another base when that is gone.
    async fn worktree_start(
        &self,
        preparation: &Preparation,
        base_ref: &str,
        start_from_origin: bool,
        project_is_repository: bool,
        interrupt: &Interrupt,
    ) -> Stage<Start> {
        let git = self.services.git.as_ref();
        let tracker = &self.services.setup_tracker;
        let thread_id = preparation.thread_id.as_str();
        let cwd = preparation.project.workspace_root.as_str();
        let failing = preparation.failing();
        let mut start = Start {
            ref_name: base_ref.to_owned(),
            base_ref_name: base_ref.to_owned(),
        };
        let remote = if start_from_origin && project_is_repository {
            let remote = git.resolve_worktree_base_remote(cwd, base_ref);
            let remote = remote.map_err(|cause| failing.during(PROVISION, cause));
            interrupt.attempt(remote).await?
        } else {
            None
        };
        let fetching = if remote.is_some() {
            WorktreeSetupStageStatus::Running
        } else {
            WorktreeSetupStageStatus::Skipped
        };
        tracker.stage_status(thread_id, WorktreeSetupStageId::Fetch, fetching, None);
        let mut fetched_base = false;
        if let Some(remote) = &remote {
            let base = git.fetch_worktree_base_commit(cwd, base_ref, remote);
            let base = base.map_err(|cause| failing.during(PROVISION, cause));
            if let Some(base) = interrupt.attempt(base).await? {
                start = Start {
                    ref_name: base.commit_sha,
                    base_ref_name: format!("refs/remotes/{}", base.remote_ref_name),
                };
                fetched_base = true;
            }
            tracker.stage_status(
                thread_id,
                WorktreeSetupStageId::Fetch,
                WorktreeSetupStageStatus::Done,
                None,
            );
        }
        // `:/text` bases are commit searches, not refs; `has_commit` treats the appended
        // `^{commit}` as part of the pattern (same guard as `check_worktree_base`).
        let recorded_base_resolves =
            !project_is_repository || fetched_base || start.ref_name.starts_with(':') || {
                let resolves = git.has_commit(cwd, commit_ref(&start.ref_name));
                let resolves = resolves.map_err(|cause| failing.during(PROVISION, cause));
                interrupt.attempt(resolves).await?
            };
        if recorded_base_resolves {
            return Ok(start);
        }
        let remote_name = match remote {
            Some(remote) => Some(remote.remote_name),
            None => {
                let primary = git.resolve_primary_remote_name(cwd);
                let primary = interrupt.run::<_, ThreadLaunchFailure>(primary);
                primary.await?.ok()
            }
        };
        let fallback = worktree_fallback_base(git, cwd, remote_name.as_deref());
        if let Ok(Some(fallback)) = interrupt.run::<_, ThreadLaunchFailure>(fallback).await? {
            tracker.update(thread_id, |mut snapshot| {
                snapshot.base_ref = Some(fallback.base_ref_name.clone());
                snapshot
            });
            start = Start {
                ref_name: fallback.start_ref,
                base_ref_name: fallback.base_ref_name,
            };
        }
        Ok(start)
    }

    /// Makes the worktree of a `worktree` strategy on `branch`, whose name may be flattened first.
    pub(super) async fn provision_worktree(
        &self,
        preparation: &Preparation,
        branch: String,
        generated_temporary_branch: bool,
        project_commands_now: &ProjectCommandsNow,
        interrupt: &Interrupt,
    ) -> Stage<CreatedWorktree> {
        let strategy = &preparation.input.workspace_strategy;
        let ThreadLaunchWorkspaceStrategy::Worktree {
            base_ref,
            start_from_origin,
            ..
        } = strategy
        else {
            let not_asked_for = "The launch asks for no worktree.";
            return Err(preparation
                .failing()
                .during(PROVISION, not_asked_for)
                .into());
        };
        let start_from_origin = *start_from_origin == Some(true);
        let services = &self.services;
        let git = services.git.as_ref();
        let tracker = &services.setup_tracker;
        let project = &preparation.project;
        let thread_id = preparation.thread_id.as_str();
        let failing = preparation.failing();

        let repositories = repository_paths(strategy);
        let plan = services
            .task_folders
            .plan(&project.id, repositories.as_deref());
        let plan = plan.map_err(|cause| failing.during(PROVISION, cause));
        let plan = interrupt.attempt(plan).await?;
        // A plain project folder has no branch of its own to fetch or start from.
        let project_is_repository = plan
            .as_ref()
            .is_none_or(|plan| plan.project_is_repository());
        if let Some(run_id) = &preparation.run_id {
            let progress = json!({
                "type": "prepared-run.progress",
                "commandId": format!("{}:progress:worktree", preparation.input.command_id),
                "threadId": thread_id,
                "runId": run_id,
                "phase": "worktree",
            });
            self.dispatch_step(
                &progress,
                ThreadLaunchOperation::UpdateThread,
                failing,
                interrupt,
            )
            .await?;
        }
        let start = self.worktree_start(
            preparation,
            base_ref,
            start_from_origin,
            project_is_repository,
            interrupt,
        );
        let start = start.await?;
        let branch = if project_is_repository
            && (generated_temporary_branch || is_temporary_worktree_branch(&branch))
        {
            let cwd = &project.workspace_root;
            let free = free_temporary_branch(
                git,
                cwd,
                branch,
                generated_temporary_branch,
                failing,
                interrupt,
            );
            free.await?
        } else {
            branch
        };
        tracker.stage_status(
            thread_id,
            WorktreeSetupStageId::Checkout,
            WorktreeSetupStageStatus::Running,
            None,
        );
        let progress = Arc::new(WorktreeProgress {
            tracker: tracker.clone(),
            thread_id: thread_id.to_owned(),
            branch: branch.clone(),
            created: Arc::clone(&preparation.created),
            clock: Arc::clone(&services.clock),
            is_git_clone_progress_line: services.is_git_clone_progress_line,
            submodule_progress_reported_at: Mutex::default(),
        });
        let worktree = match plan {
            None => {
                let created = git.create_worktree(
                    CreateWorktreeInput {
                        cwd: project.workspace_root.clone(),
                        ref_name: start.ref_name,
                        new_ref_name: branch,
                        base_ref_name: start.base_ref_name,
                    },
                    progress,
                );
                let created = created.map_err(|error| match error {
                    CreateWorktreeError::Other(cause) => failing.during(PROVISION, cause),
                    CreateWorktreeError::RefNotFound(cause) => failing.during(
                        PROVISION,
                        WorktreeBaseError::BaseRef {
                            project_id: project.id.clone(),
                            project_title: project.title.clone(),
                            workspace_root: project.workspace_root.clone(),
                            base_ref: base_ref.clone(),
                            cause: Some(cause),
                        },
                    ),
                });
                interrupt.attempt(created).await?
            }
            Some(plan) => {
                let created = plan.create(CreateTaskFolder {
                    branch,
                    start_ref_name: start.ref_name,
                    start_base_ref_name: start.base_ref_name,
                    base_branch: base_ref.clone(),
                    start_from_origin,
                    project_commands: Arc::clone(project_commands_now),
                    progress,
                });
                let created = created.map_err(|cause| failing.during(PROVISION, cause));
                interrupt.attempt(created).await?
            }
        };
        {
            let mut created = lock(&preparation.created);
            created.worktree_path = Some(worktree.path.clone());
            created.branch = Some(worktree.ref_name.clone());
        }
        tracker.update(thread_id, |mut snapshot| {
            snapshot.worktree_path = Some(worktree.path.clone());
            snapshot.branch = Some(worktree.ref_name.clone());
            for stage in &mut snapshot.stages {
                if stage.id == WorktreeSetupStageId::Submodules
                    && stage.status == WorktreeSetupStageStatus::Pending
                {
                    stage.status = WorktreeSetupStageStatus::Skipped;
                    stage.detail = Some("none".to_owned());
                }
            }
            snapshot
        });
        tracker.stage_status(
            thread_id,
            WorktreeSetupStageId::Checkout,
            WorktreeSetupStageStatus::Done,
            None,
        );
        Ok(worktree)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_the_submodule_that_git_checked_out() {
        for (line, path) in [
            (
                "Submodule path 'libs/ui': checked out 'abc'",
                Some("libs/ui"),
            ),
            (
                "  Submodule path 'it's here': checked out 'abc'",
                Some("it's here"),
            ),
            ("Submodule path '': checked out 'abc'", None),
            ("Submodule 'libs/ui' (../ui) registered", None),
        ] {
            assert_eq!(submodule_path(line), path, "{line}");
        }
    }

    #[test]
    fn puts_one_space_between_the_words_of_a_line() {
        assert_eq!(
            one_spaced("  Receiving objects:  42%\t(10/20)\r"),
            "Receiving objects: 42% (10/20)"
        );
    }
}

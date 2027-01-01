//! `prepareInBackground`: the workspace of a thread, from the fetch to the release of its first
//! run, and what is taken back when that fails or is cancelled.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use futures::{FutureExt, TryFutureExt};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::branch_names::{
    BranchNamingMode, BranchNamingOptions, build_temporary_worktree_branch_name,
    format_generated_branch_name, is_temporary_worktree_branch,
};
use serde_json::{Value, json};

use super::branch_name::{BranchRename, is_static};
use super::errors::{Failing, ThreadLaunchFailure, ThreadLaunchOperation};
use super::inputs::{LaunchProject, ProjectCommandsNow, RemoveTaskFolder};
use super::setup_script::AsyncSetup;
use super::{PreparationInput, ThreadLaunch, ThreadLaunchWorkspaceStrategy};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::provider_session_manager::fibers::{Alive, Fiber, Interrupt, OwnedFiber, Stopped};
use crate::thread_management_service::ThreadManagementFailure;
use crate::worktree_setup_tracker::{
    SetupFiber, WorktreeSetupPhase, WorktreeSetupStageId, WorktreeSetupStageStatus,
};

type Prepared<T> = Result<T, Stopped<ThreadLaunchFailure>>;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A panic of `work` as the defect that Node's `Effect.onError` and `Effect.catchCause` see.
pub(super) async fn caught<T>(work: impl Future<Output = Prepared<T>>) -> Prepared<T> {
    let done = AssertUnwindSafe(work).catch_unwind().await;
    done.unwrap_or_else(|panic| {
        let message = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
        let message = message.or_else(|| panic.downcast_ref::<String>().cloned());
        let message = message.unwrap_or_else(|| "The preparation panicked.".to_owned());
        let defect = ThreadManagementFailure::Defect(WriteCause::from(message).into());
        Err(Stopped::Failed(defect.into()))
    })
}

/// What this preparation made, as far as it is known.
#[derive(Debug, Clone, Default)]
pub(super) struct Created {
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    /// The root of the task folder that the worktree is in.
    pub task_folder: Option<String>,
}

pub(super) struct Preparation {
    pub input: PreparationInput,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub project: LaunchProject,
    /// Whether the thread has a setup card.
    pub tracked: bool,
    pub created: Arc<Mutex<Created>>,
}

impl PreparationInput {
    pub(super) fn failing<'a>(&'a self, thread_id: &'a str) -> Failing<'a> {
        Failing {
            command_id: &self.command_id,
            project_id: &self.project_id,
            thread_id: Some(thread_id),
        }
    }
}

impl Preparation {
    pub fn failing(&self) -> Failing<'_> {
        self.input.failing(&self.thread_id)
    }
}

/// How far a preparation came, for its clean-up.
#[derive(Default)]
struct Progress {
    setup_terminal_id: Option<String>,
    /// Its script may still run when the clean-up closes the terminal.
    async_setup: Option<AsyncSetup>,
    workspace_recorded: bool,
    run_released: bool,
    /// Stopped before a worktree is forgotten; a completed rename records it again.
    branch_rename: Option<OwnedFiber>,
    branch_name: Option<Fiber>,
}

impl Progress {
    async fn stop_branch_name(&self) {
        if let Some(branch_name) = &self.branch_name {
            branch_name.interrupt().await;
        }
    }
}

impl SetupFiber for OwnedFiber {
    fn interrupt(&self) -> BoxFuture<'_, ()> {
        Box::pin(Self::interrupt(self))
    }
}

impl ThreadLaunch {
    /// Sends one command of a preparation.
    pub(super) async fn dispatch_step(
        &self,
        command: &Value,
        operation: ThreadLaunchOperation,
        failing: Failing<'_>,
        interrupt: &Interrupt,
    ) -> Prepared<OrchestratorV2DispatchResult> {
        let dispatched = self.services.threads.dispatch(command);
        let dispatched = dispatched.map_err(|error| failing.rejected(operation, error));
        interrupt.attempt(dispatched).await
    }

    /// `launchBranch`: a project-folder launch that names no branch records the folder's checkout,
    /// as the composer does.
    pub(super) async fn launch_branch(
        &self,
        strategy: &ThreadLaunchWorkspaceStrategy,
        workspace_root: &str,
    ) -> Option<String> {
        if let ThreadLaunchWorkspaceStrategy::Root { branch: None } = strategy {
            let current = self.services.git.current_branch(workspace_root).await;
            return current.ok().flatten();
        }
        strategy.branch().map(str::to_owned)
    }

    /// Shows the thread's setup card. Its cancel interrupts `fiber`.
    fn begin_setup_card(&self, input: &PreparationInput, thread_id: &str, fiber: OwnedFiber) {
        use WorktreeSetupStageId::{Agent, Checkout, Fetch, SetupScript, Submodules};
        let (base_ref, stages): (_, &[_]) =
            match (&input.workspace_strategy, &input.reused_worktree_base) {
                (ThreadLaunchWorkspaceStrategy::Worktree { base_ref, .. }, _) => {
                    (base_ref, &[Fetch, Checkout, Submodules, SetupScript, Agent])
                }
                (_, Some(base_ref)) => (base_ref, &[SetupScript, Agent]),
                (_, None) => return,
            };
        self.services.setup_tracker.begin(
            thread_id,
            input.workspace_strategy.branch(),
            Some(base_ref),
            stages,
            Some(Arc::new(fiber)),
        );
    }

    /// `prepareInBackground`. `fiber` is this preparation, which ends when `_alive` is dropped. On
    /// an interrupt it stops at its next step, and answers once it has cleaned up.
    pub(super) async fn prepare_in_background(
        self: &Arc<Self>,
        input: PreparationInput,
        thread_id: &str,
        run_id: Option<&str>,
        (fiber, interrupt, _alive): (OwnedFiber, Interrupt, Alive),
    ) -> Prepared<()> {
        let failing = input.failing(thread_id);
        let resolving = ThreadLaunchOperation::ResolveProject;
        let project = self.services.projects.get_by_id(&input.project_id);
        let project = project.map_err(|cause| failing.during(resolving, cause));
        let Some(project) = interrupt.attempt(project).await? else {
            return Err(failing
                .during(resolving, "Project no longer exists.")
                .into());
        };
        self.begin_setup_card(&input, thread_id, fiber);
        let is_worktree = matches!(
            input.workspace_strategy,
            ThreadLaunchWorkspaceStrategy::Worktree { .. }
        );
        let project_commands_now = self.project_commands_now(&input, thread_id);
        let preparation = Preparation {
            tracked: is_worktree || input.reused_worktree_base.is_some(),
            thread_id: thread_id.to_owned(),
            run_id: run_id.map(str::to_owned),
            created: Arc::default(),
            project,
            input,
        };
        let mut progress = Progress::default();
        let steps = self.prepare_steps(
            &preparation,
            &mut progress,
            &project_commands_now,
            &interrupt,
        );
        let prepared = caught(steps).await;
        if let Err(failure) = &prepared {
            self.take_back(&preparation, &progress, project_commands_now, failure)
                .await;
        }
        prepared
    }

    /// The temporary name of a worktree's branch, which the first message replaces.
    async fn temporary_branch(&self, project_id: &str, interrupt: &Interrupt) -> Prepared<String> {
        let branch = build_temporary_worktree_branch_name(&random_uuid_v4());
        let naming = interrupt
            .run::<_, ThreadLaunchFailure>(self.project_branch_naming(project_id))
            .await?;
        let Some(naming) = naming.filter(is_static) else {
            return Ok(branch);
        };
        let token = branch.rsplit('/').next().unwrap_or(&branch);
        let naming = BranchNamingOptions {
            mode: BranchNamingMode::Static,
            prefix: naming.prefix,
            instructions: String::new(),
        };
        Ok(format_generated_branch_name(token, Some(&naming)))
    }

    async fn prepare_steps(
        self: &Arc<Self>,
        preparation: &Preparation,
        progress: &mut Progress,
        project_commands_now: &ProjectCommandsNow,
        interrupt: &Interrupt,
    ) -> Prepared<()> {
        let services = &self.services;
        let tracker = &services.setup_tracker;
        let Preparation {
            input,
            thread_id,
            run_id,
            project,
            ..
        } = preparation;
        let command_id = &input.command_id;
        let failing = preparation.failing();
        let strategy = &input.workspace_strategy;
        let is_worktree = matches!(strategy, ThreadLaunchWorkspaceStrategy::Worktree { .. });
        let reused = input.reused_worktree_base.is_some();
        let message = input.initial_message.as_ref().filter(|_| !reused);

        let generated_temporary_branch = is_worktree && strategy.branch().is_none();
        let mut branch = if generated_temporary_branch {
            Some(self.temporary_branch(&input.project_id, interrupt).await?)
        } else {
            let launch_branch = self.launch_branch(strategy, &project.workspace_root);
            interrupt
                .run::<_, ThreadLaunchFailure>(launch_branch)
                .await?
        };
        let mut worktree_path = match strategy {
            ThreadLaunchWorkspaceStrategy::ExistingWorktree { worktree_path, .. } => {
                Some(worktree_path.clone())
            }
            _ => None,
        };
        let is_temporary = |branch: &Option<String>| {
            branch.as_ref().is_some_and(|branch| {
                generated_temporary_branch || is_temporary_worktree_branch(branch)
            })
        };
        let mut branch_name = None;
        if let Some(message) = message
            && (is_worktree || worktree_path.is_some())
            && is_temporary(&branch)
        {
            let cwd = worktree_path.as_ref().unwrap_or(&project.workspace_root);
            let writer = self.fork_branch_name(&input.project_id, cwd, message);
            progress.branch_name = Some(writer.fiber);
            branch_name = Some(writer.name);
        }
        if is_worktree {
            let worktree = self.provision_worktree(
                preparation,
                branch.unwrap_or_default(),
                generated_temporary_branch,
                project_commands_now,
                interrupt,
            );
            let worktree = worktree.await?;
            worktree_path = Some(worktree.path);
            branch = Some(worktree.ref_name);
        }

        // Do not rewrite reused worktrees; that could undo the original branch rename.
        if !reused {
            let workspace = json!({
                "type": "thread.metadata.update",
                "commandId": format!("{command_id}:workspace"),
                "threadId": thread_id,
                "branch": branch,
                "worktreePath": worktree_path,
            });
            let operation = ThreadLaunchOperation::UpdateThread;
            self.dispatch_step(&workspace, operation, failing, interrupt)
                .await?;
        }
        progress.workspace_recorded = true;

        let renames = is_temporary(&branch);
        match (&worktree_path, branch, message) {
            (Some(worktree_path), Some(old_branch), Some(message)) if renames => {
                let name = match branch_name {
                    Some(name) => name,
                    // Git chose a temporary name for a branch that the launch named.
                    None => {
                        let writer =
                            self.fork_branch_name(&input.project_id, worktree_path, message);
                        progress.branch_name = Some(writer.fiber);
                        writer.name
                    }
                };
                let rename = BranchRename {
                    command_id: command_id.clone(),
                    thread_id: thread_id.clone(),
                    run_id: run_id.clone(),
                    old_branch,
                    worktree_path: worktree_path.clone(),
                    created: Arc::clone(&preparation.created),
                };
                progress.branch_rename = Some(self.fork_branch_rename(rename, name));
            }
            _ => progress.stop_branch_name().await,
        }

        if let (Some(run_id), Some(_)) = (run_id, &worktree_path) {
            let setup = json!({
                "type": "prepared-run.progress",
                "commandId": format!("{command_id}:progress:setup"),
                "threadId": thread_id,
                "runId": run_id,
                "phase": "setup",
            });
            let operation = ThreadLaunchOperation::UpdateThread;
            self.dispatch_step(&setup, operation, failing, interrupt)
                .await?;
        }
        // The setup script and the agent must see the branch name the thread will show.
        if let Some(rename) = &progress.branch_rename {
            interrupt
                .run::<_, ThreadLaunchFailure>(rename.join())
                .await?;
        }
        if interrupt.is_requested() {
            return Err(Stopped::Interrupted);
        }
        progress.async_setup = self
            .run_setup_script(
                preparation,
                worktree_path.as_deref(),
                project_commands_now,
                &mut progress.setup_terminal_id,
                interrupt,
            )
            .await?;
        if interrupt.is_requested() {
            return Err(Stopped::Interrupted);
        }
        tracker.mark_uncancellable(thread_id);
        let agent = WorktreeSetupStageId::Agent;
        tracker.stage_status(thread_id, agent, WorktreeSetupStageStatus::Running, None);
        if let Some(run_id) = run_id {
            let release = json!({
                "type": "prepared-run.release",
                "commandId": format!("{command_id}:release"),
                "threadId": thread_id,
                "runId": run_id,
            });
            // Not interruptible: once the run is released, a cancel must leave it its worktree.
            let released = services.threads.dispatch(&release).await;
            released.map_err(|error| failing.rejected(ThreadLaunchOperation::ReleaseRun, error))?;
            progress.run_released = true;
        }
        tracker.stage_status(thread_id, agent, WorktreeSetupStageStatus::Done, None);
        let async_setup_ended = async {
            if let Some(async_setup) = &progress.async_setup {
                async_setup.join().await;
            }
        };
        interrupt
            .run::<_, ThreadLaunchFailure>(async_setup_ended)
            .await?;
        tracker.finish(thread_id, WorktreeSetupPhase::Done, None);
        Ok(())
    }

    /// The `Effect.onError` of a preparation. Nothing interrupts it.
    async fn take_back(
        &self,
        preparation: &Preparation,
        progress: &Progress,
        project_commands_now: ProjectCommandsNow,
        failure: &Stopped<ThreadLaunchFailure>,
    ) {
        let services = &self.services;
        let thread_id = preparation.thread_id.as_str();
        let cancelled = matches!(failure, Stopped::Interrupted);
        // Not yet handed to a rename, so nothing will use the name.
        if progress.branch_rename.is_none() {
            progress.stop_branch_name().await;
        }
        self.finish_setup_card(thread_id, failure);
        if let Some(terminal_id) = progress.setup_terminal_id.as_ref().filter(|_| cancelled) {
            let _ = services.terminals.close(thread_id, terminal_id).await;
        }
        let unused = (cancelled && !progress.run_released) || !progress.workspace_recorded;
        if !preparation.tracked || !unused || lock(&preparation.created).worktree_path.is_none() {
            return;
        }
        if let Some(rename) = &progress.branch_rename {
            rename.interrupt().await;
        }
        progress.stop_branch_name().await;
        let created = lock(&preparation.created).clone();
        let Some(path) = created.worktree_path else {
            return;
        };
        let removed = match &created.task_folder {
            None => {
                let cwd = &preparation.project.workspace_root;
                self.remove_worktree(cwd, &path, created.branch.as_deref())
                    .await
            }
            Some(root) => {
                let removal = RemoveTaskFolder {
                    root,
                    project_commands: project_commands_now,
                    delete_branch: created.branch.as_deref(),
                };
                match services.task_folders.remove(removal).await {
                    Ok(kept) if kept.is_empty() => Ok(()),
                    Ok(kept) => Err(format!("Kept {}.", kept.join(", ")).into()),
                    Err(cause) => Err(cause),
                }
            }
        };
        let command_id = &preparation.input.command_id;
        // Forget worktrees only after removal succeeds; failed removals must not reuse partially
        // written checkouts.
        if let Err(cause) = removed {
            tracing::warn!(
                command_id,
                thread_id,
                path,
                %cause,
                "Failed to remove an abandoned thread worktree"
            );
            return;
        }
        let forget = json!({
            "type": "thread.metadata.update",
            "commandId": format!("{command_id}:cancel-workspace"),
            "threadId": thread_id,
            "worktreePath": null,
            "branch": null,
        });
        let _ = services.threads.dispatch(&forget).await;
    }

    async fn remove_worktree(
        &self,
        cwd: &str,
        path: &str,
        branch: Option<&str>,
    ) -> Result<(), WriteCause> {
        let git = &self.services.git;
        git.remove_worktree(cwd, path).await?;
        if let Some(branch) = branch
            && let Err(cause) = git.delete_local_branch(cwd, branch).await
        {
            tracing::warn!(branch, %cause, "Failed to delete an abandoned worktree's branch");
        }
        Ok(())
    }
}

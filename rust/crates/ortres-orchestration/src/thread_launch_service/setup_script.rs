//! The project's setup script, which a preparation runs in the new workspace.

use std::sync::Arc;

use futures::TryFutureExt;
use futures::future::BoxFuture;
use serde_json::Value;

use super::ThreadLaunch;
use super::errors::{ThreadLaunchFailure, ThreadLaunchOperation, failure_detail};
use super::inputs::{OnOutputLine, ProjectCommands, ProjectCommandsNow, RunSetupScript};
use super::prepare::Preparation;
use super::{AskedByAgent, PreparationInput};
use crate::dispatch_mode_limit::{DispatchModesImpl, ProviderInteractionMode, RuntimeMode};
use crate::orchestrator::mode_limit::modes;
use crate::orchestrator::prelude::text;
use crate::provider_session_manager::fibers::{Fiber, Interrupt, Stopped};
use crate::worktree_setup_tracker::{
    WorktreeSetupSnapshotSetupScript, WorktreeSetupStageId, WorktreeSetupStageStatus,
};

const SETUP: WorktreeSetupStageId = WorktreeSetupStageId::SetupScript;

/// The wait for an async setup script, which ends with the preparation that started it.
pub(super) struct AsyncSetup(Fiber);

impl Drop for AsyncSetup {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl AsyncSetup {
    pub async fn join(&self) {
        self.0.join().await;
    }
}

/// An exit code as the setup card and the failure name it.
fn exit_text(exit_code: Option<i64>) -> String {
    exit_code.map_or_else(|| "no exit code".to_owned(), |code| code.to_string())
}

/// The modes that the thread which asked runs in. They let the project's code run, so a mode that
/// cannot be read counts as the least.
fn asker_modes(shell: Option<&Value>) -> DispatchModesImpl {
    let known = |shell: &&Value| {
        matches!(
            text(shell, "runtimeMode"),
            Some("approval-required" | "auto-accept-edits" | "auto" | "full-access")
        ) && matches!(text(shell, "interactionMode"), Some("default" | "plan"))
    };
    shell.filter(known).map_or(
        DispatchModesImpl {
            runtime_mode: RuntimeMode::ApprovalRequired,
            interaction_mode: ProviderInteractionMode::Default,
        },
        modes,
    )
}

impl ThreadLaunch {
    /// `projectCommandsFor`: whether the project's own code may run for this preparation. An agent
    /// has it run only from a thread in Full access: the thread it asked from, or the one being
    /// prepared when it named none, whose modes whoever asked could not set above their own.
    async fn project_commands_for(
        &self,
        link_origin: Option<&Value>,
        asked_by_agent: Option<&AskedByAgent>,
        thread_id: &str,
    ) -> ProjectCommands {
        let services = &self.services;
        let Some(asked) = asked_by_agent else {
            return services.task_folders.project_commands_for_link(link_origin);
        };
        let asker = asked.thread_id.as_deref().unwrap_or(thread_id);
        let shell = services.threads.get_thread_shell(asker).await;
        let live = shell
            .ok()
            .flatten()
            .filter(|shell| shell.get("deletedAt").is_none_or(Value::is_null));
        services.task_folders.project_commands_for_agent(
            link_origin,
            &asker_modes(live.as_ref()),
            services.max_runtime_mode,
        )
    }

    pub(super) fn project_commands_now(
        self: &Arc<Self>,
        input: &PreparationInput,
        thread_id: &str,
    ) -> ProjectCommandsNow {
        let launch = Arc::clone(self);
        let link_origin = input.link_origin.clone();
        let asked_by_agent = input.asked_by_agent.clone();
        let thread_id = thread_id.to_owned();
        Arc::new(move || {
            let launch = Arc::clone(&launch);
            let (link_origin, asked_by_agent) = (link_origin.clone(), asked_by_agent.clone());
            let thread_id = thread_id.clone();
            Box::pin(async move {
                let asked_by_agent = asked_by_agent.as_ref();
                launch
                    .project_commands_for(link_origin.as_ref(), asked_by_agent, &thread_id)
                    .await
            })
        })
    }

    /// Runs the setup script, and waits for its end unless it is async. `terminal_id` tells a
    /// cancel which terminal to close.
    pub(super) async fn run_setup_script(
        self: &Arc<Self>,
        preparation: &Preparation,
        worktree_path: Option<&str>,
        project_commands_now: &ProjectCommandsNow,
        terminal_id: &mut Option<String>,
        interrupt: &Interrupt,
    ) -> Result<Option<AsyncSetup>, Stopped<ThreadLaunchFailure>> {
        let services = &self.services;
        let tracker = &services.setup_tracker;
        let thread_id = preparation.thread_id.as_str();
        let failing = preparation.failing();
        tracker.stage_status(thread_id, SETUP, WorktreeSetupStageStatus::Running, None);
        // The saved setup script is the project's code too.
        let permitted_in = match worktree_path {
            None => None,
            Some(path) => {
                let commands = interrupt.run::<_, ThreadLaunchFailure>(project_commands_now());
                (commands.await? != ProjectCommands::AgentBelowFullAccess).then_some(path)
            }
        };
        let started = match permitted_in {
            None => None,
            Some(worktree_path) => {
                let on_output_line = preparation.tracked.then(|| {
                    let (tracker, thread_id) = (tracker.clone(), thread_id.to_owned());
                    Arc::new(move |line: &str| tracker.append_tail(&thread_id, SETUP, line))
                        as OnOutputLine
                });
                let started = services.setup_scripts.run_for_thread(RunSetupScript {
                    thread_id: thread_id.to_owned(),
                    project: preparation.project.clone(),
                    worktree_path: worktree_path.to_owned(),
                    on_output_line,
                });
                let started = started
                    .map_err(|cause| failing.during(ThreadLaunchOperation::RunSetupScript, cause));
                interrupt.attempt(started).await?
            }
        };
        let Some(setup) = started else {
            tracker.stage_status(thread_id, SETUP, WorktreeSetupStageStatus::Skipped, None);
            return Ok(None);
        };
        *terminal_id = Some(setup.terminal_id.clone());
        tracker.update(thread_id, |mut snapshot| {
            snapshot.setup_script = Some(WorktreeSetupSnapshotSetupScript {
                name: setup.script_name,
                command: setup.script_command,
                terminal_id: setup.terminal_id,
            });
            snapshot
        });
        let Some(completion) = setup.completion else {
            tracker.stage_status(thread_id, SETUP, WorktreeSetupStageStatus::Done, None);
            return Ok(None);
        };
        if setup.r#async {
            // Record the result when the script ends, not after the agent starts.
            let launch = Arc::clone(self);
            let thread_id = thread_id.to_owned();
            let waiter = self.waiters.fork(async move {
                launch.record_completion(&thread_id, completion).await;
            });
            return Ok(Some(AsyncSetup(waiter)));
        }
        let exit_code =
            interrupt.run::<_, ThreadLaunchFailure>(self.record_completion(thread_id, completion));
        let exit_code = exit_code.await?;
        if exit_code == Some(0) {
            return Ok(None);
        }
        let failure = format!("Setup script exited with {}.", exit_text(exit_code));
        Err(failing
            .during(ThreadLaunchOperation::RunSetupScript, failure)
            .into())
    }

    async fn record_completion(
        &self,
        thread_id: &str,
        completion: BoxFuture<'static, Option<i64>>,
    ) -> Option<i64> {
        let exit_code = completion.await;
        let status = if exit_code == Some(0) {
            WorktreeSetupStageStatus::Done
        } else {
            WorktreeSetupStageStatus::Failed
        };
        let detail = format!("exited with {}", exit_text(exit_code));
        self.services
            .setup_tracker
            .stage_status(thread_id, SETUP, status, Some(Some(&detail)));
        exit_code
    }

    /// Writes into the thread's setup card how its preparation ended.
    pub(super) fn finish_setup_card(
        &self,
        thread_id: &str,
        failure: &Stopped<ThreadLaunchFailure>,
    ) {
        use crate::worktree_setup_tracker::WorktreeSetupPhase::{Cancelled, Failed};
        let tracker = &self.services.setup_tracker;
        match failure {
            Stopped::Interrupted => tracker.finish(thread_id, Cancelled, None),
            Stopped::Failed(error) => {
                tracker.finish(thread_id, Failed, Some(&failure_detail(error)))
            }
        };
    }
}

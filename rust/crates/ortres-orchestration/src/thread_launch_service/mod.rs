#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadLaunchService.ts`: creates a thread with its
//! first message, and gives it a workspace in the background before its first run starts.
//!
//! The run waits in `preparing` until its preparation ends. A preparation ends with
//! `prepared-run.release`, or with `prepared-run.fail` after it took back a worktree that nobody
//! has worked in. It runs on a task of its own that nothing aborts: a cancel or the end of the
//! service interrupts it at its next step, and it then cleans up.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch_mode_limit::{DispatchModeLimitValue, ProviderInteractionMode, RuntimeMode};
use crate::event_sink::sql_context::SqlEventSink;
use crate::orchestrator::mode_limit::{dispatch_mode_limit, with_dispatch_mode_limit};
use crate::orchestrator::{OrchestratorIds, OrchestratorV2DispatchResult};
use crate::provider_session_manager::ProviderSessionClock;
use crate::provider_session_manager::fibers::{FiberScope, Interrupt, OwnedFiber, OwnedWork};
use crate::run_execution_service::RunExecutionServerSettings;
use crate::thread_management_service::{ThreadCommandReceipts, ThreadManagementFailure};
use crate::worktree_setup_tracker::WorktreeSetupTracker;

mod branch_name;
mod errors;
mod inputs;
mod intake;
mod launch;
mod prepare;
mod prepare_run;
mod provision;
mod schedule;
mod setup_script;
mod wire;
mod worktree_base;

#[cfg(test)]
mod tests;

pub use errors::{
    ThreadLaunchError, ThreadLaunchFailure, ThreadLaunchOperation, WorktreeBaseError,
};
pub use inputs::*;

/// `ThreadLaunchWorkspaceStrategy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ThreadLaunchWorkspaceStrategy {
    Root {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    ExistingWorktree {
        worktree_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    Worktree {
        base_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_from_origin: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repositories: Option<Vec<WorktreeRepository>>,
    },
}

/// A tracked Git folder of the project that gets a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRepository {
    pub path: String,
}

impl ThreadLaunchWorkspaceStrategy {
    fn branch(&self) -> Option<&str> {
        match self {
            Self::Root { branch }
            | Self::ExistingWorktree { branch, .. }
            | Self::Worktree { branch, .. } => branch.as_deref(),
        }
    }
}

/// `ThreadLaunchInitialMessage`. The records in it are contract JSON.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadLaunchInitialMessage {
    pub message_id: Option<String>,
    pub scheduled_task_id: Option<String>,
    pub sender_thread_id: Option<String>,
    pub text: String,
    pub attachments: Vec<Value>,
    pub context: Option<Value>,
    /// Asks the first run for a result as data matching this JSON Schema.
    pub output_schema: Option<Value>,
}

/// `ThreadLaunchInput`. The records in it are contract JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadLaunchInput {
    pub command_id: String,
    pub thread_id: Option<String>,
    pub reuse_existing_thread: bool,
    pub project_id: String,
    pub title: String,
    pub generate_title: bool,
    /// The caller chose `title`, so a first message keeps it.
    pub title_renamed: bool,
    pub model_selection: Value,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub workspace_strategy: ThreadLaunchWorkspaceStrategy,
    pub agent_profile_id: Option<String>,
    pub initial_message: Option<ThreadLaunchInitialMessage>,
    pub imported_native_thread: Option<Value>,
    pub created_by: String,
    pub creation_source: String,
    /// The linked environment this launch is for, if one asked for it.
    pub link_origin: Option<Value>,
    /// The parent there, when that environment's agent delegated this as a task.
    pub delegated_from: Option<Value>,
    /// The workflow run this thread is an agent step of.
    pub workflow_run: Option<Value>,
}

/// `askedByAgent`: an agent asked for this run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AskedByAgent {
    /// The thread it asked from, if it has one.
    thread_id: Option<String>,
}

/// `PreparationInput`.
#[derive(Debug, Clone, PartialEq)]
struct PreparationInput {
    command_id: String,
    project_id: String,
    workspace_strategy: ThreadLaunchWorkspaceStrategy,
    initial_message: Option<ThreadLaunchInitialMessage>,
    link_origin: Option<Value>,
    /// `reusedWorktree.baseRef`: a retry prepares the worktree of the first try.
    reused_worktree_base: Option<String>,
    asked_by_agent: Option<AskedByAgent>,
}

/// `ThreadLaunchPreparationInput`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchPreparationInput {
    pub command_id: String,
    pub thread_id: String,
    pub run_id: String,
}

/// `ThreadLaunchResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadLaunchResult {
    pub thread_id: String,
    pub projection: Value,
    /// The launch's last write (the initial message, else the thread claim) was accepted before
    /// this call.
    pub resumed: bool,
    pub sequence: Option<i64>,
}

/// What `checkWorktreeBase` takes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckWorktreeBaseInput {
    pub project_id: String,
    pub workspace_strategy: ThreadLaunchWorkspaceStrategy,
    /// Skips the check when this launch was already accepted, so its retry replays.
    pub command_id: Option<String>,
}

/// What `make` closes over.
pub struct ThreadLaunchServices {
    pub threads: Arc<dyn LaunchThreads>,
    pub projects: Arc<dyn LaunchProjects>,
    pub clone_tracker: Arc<dyn LaunchClones>,
    pub setup_tracker: WorktreeSetupTracker,
    pub terminals: Arc<dyn LaunchTerminals>,
    pub git: Arc<dyn LaunchGit>,
    pub checkpoint_store: Arc<dyn LaunchCheckpointStore>,
    pub setup_scripts: Arc<dyn LaunchSetupScripts>,
    pub provider_registry: Arc<dyn LaunchProviders>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    /// `serverSettings.managedPolicy.limits.maxRuntimeMode`: the administrator's limit, fixed for
    /// the server's life as it is where turns start.
    pub max_runtime_mode: Option<RuntimeMode>,
    pub text_generation: Arc<dyn LaunchTextGeneration>,
    pub receipts: Arc<dyn ThreadCommandReceipts>,
    pub ids: Arc<dyn OrchestratorIds>,
    pub event_sink: Arc<SqlEventSink>,
    pub managed_folders: Arc<dyn LaunchManagedFolders>,
    pub task_folders: Arc<dyn LaunchTaskFolders>,
    pub clock: Arc<dyn ProviderSessionClock>,
    /// Whether `parseGitCloneProgressLine` of `git/gitCloneProgress.ts` reads the line.
    pub is_git_clone_progress_line: fn(&str) -> bool,
}

/// What the work in `preparationScope` holds, which keeps no reference to the service itself.
struct ThreadLaunch {
    services: ThreadLaunchServices,
    /// The preparations and branch renames of `preparationScope`, which clean up after themselves.
    work: OwnedWork,
    /// Its branch name and setup script waiters, which have nothing to clean up.
    waiters: FiberScope,
    scheduled_launches: Mutex<HashSet<String>>,
}

/// `ThreadLaunchService`.
pub struct ThreadLaunchService {
    launch: Arc<ThreadLaunch>,
}

/// `make`.
pub fn layer(services: ThreadLaunchServices) -> ThreadLaunchService {
    ThreadLaunchService {
        launch: Arc::new(ThreadLaunch {
            services,
            work: OwnedWork::new(),
            waiters: FiberScope::new(),
            scheduled_launches: Mutex::default(),
        }),
    }
}

impl ThreadLaunchService {
    /// `launch`. A caller that goes away does not stop it: the message commits a preparing run that
    /// only this call schedules.
    pub async fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> Result<ThreadLaunchResult, ThreadLaunchFailure> {
        let launch = Arc::clone(&self.launch);
        let limit = dispatch_mode_limit();
        let launched = self.launch.work.run(move |interrupt| {
            limited(limit, async move { launch.launch(input, &interrupt).await })
        });
        launched.await
    }

    /// `checkWorktreeBase`: checks a new worktree's base ref and branch name before creation, for
    /// early errors. A launch otherwise accepts these and reports them inside the thread.
    pub async fn check_worktree_base(
        &self,
        input: &CheckWorktreeBaseInput,
    ) -> Result<(), WorktreeBaseError> {
        self.launch.check_worktree_base(input).await
    }

    /// `isNonGitProject`: true only when the project's folder is known not to be a Git repository.
    pub async fn is_non_git_project(&self, project_id: &str) -> bool {
        self.launch.is_non_git_project(project_id).await
    }

    /// `retryPreparation`. As with [`Self::launch`], a caller that goes away does not stop it.
    pub async fn retry_preparation(
        &self,
        input: ThreadLaunchPreparationInput,
    ) -> Result<OrchestratorV2DispatchResult, ThreadManagementFailure> {
        let launch = Arc::clone(&self.launch);
        let limit = dispatch_mode_limit();
        let retried = self
            .launch
            .work
            .run(move |_| limited(limit, async move { launch.retry_preparation(&input).await }));
        retried.await
    }

    /// `prepareRun`. As with [`Self::launch`], a caller that goes away does not stop it.
    pub async fn prepare_run(&self, input: ThreadLaunchPreparationInput) {
        let launch = Arc::clone(&self.launch);
        let limit = dispatch_mode_limit();
        let prepared = self
            .launch
            .work
            .run(move |_| limited(limit, async move { launch.prepare_run(&input).await }));
        prepared.await;
    }

    /// Closes `preparationScope`: interrupts the preparations and waits for their clean-up,
    /// without a time limit. Await it before the orchestrator, the event sink and the database go,
    /// which the clean-up still writes to.
    pub async fn close(&self) {
        self.launch.work.interrupt_all();
        self.launch.work.settled().await;
        self.launch.waiters.close().await;
    }
}

impl Drop for ThreadLaunchService {
    fn drop(&mut self) {
        self.launch.work.interrupt_all();
        self.launch.waiters.abandon();
    }
}

/// Runs `work` under the caller's `DispatchModeLimit`, which a task does not inherit.
async fn limited<T>(limit: Option<DispatchModeLimitValue>, work: impl Future<Output = T>) -> T {
    match limit {
        Some(limit) => with_dispatch_mode_limit(limit, work).await,
        None => work.await,
    }
}

/// `reservePreparation`: only one preparation of a command runs. Dropping it is
/// `releasePreparation`.
struct Reservation {
    launch: Arc<ThreadLaunch>,
    command_id: String,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let scheduled = self.launch.scheduled_launches.lock();
        let mut scheduled = scheduled.unwrap_or_else(PoisonError::into_inner);
        scheduled.remove(&self.command_id);
    }
}

impl ThreadLaunch {
    /// `reservePreparation`.
    fn reserve_preparation(self: &Arc<Self>, command_id: &str) -> Option<Reservation> {
        let scheduled = self.scheduled_launches.lock();
        let mut scheduled = scheduled.unwrap_or_else(PoisonError::into_inner);
        scheduled
            .insert(command_id.to_owned())
            .then(|| Reservation {
                launch: Arc::clone(self),
                command_id: command_id.to_owned(),
            })
    }

    /// `Effect.forkIn(preparationScope)` of work that cleans up, under the caller's limit.
    fn fork<F>(&self, work: impl FnOnce(Interrupt) -> F + Send + 'static) -> OwnedFiber
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let limit = dispatch_mode_limit();
        self.work.fork(|interrupt| limited(limit, work(interrupt)))
    }
}

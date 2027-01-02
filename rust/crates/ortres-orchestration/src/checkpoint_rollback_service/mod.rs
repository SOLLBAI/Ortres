#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/CheckpointRollbackService.ts`. This module holds the
//! order of a rollback's steps and every reason it is refused for before anything changes;
//! [`service`] holds the steps and the workspace lease and restore reservation around them.

use std::future::Future;

use ortres_store::control_reads::rollback_context::CheckpointRollbackContext;
use serde_json::Value;

use crate::checkpoint_restore_safety::{
    RestoreSafetyStores, SHARED_WORKSPACE_RESTORE_MESSAGE, is_checkpoint_restore_isolated,
};

pub const ROLLBACK_FAILED_MESSAGE: &str = "The provider could not roll back this conversation. Try again; if it keeps failing, check the provider and server logs.";

/// `CheckpointRollbackExecutionError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackFailureReason {
    RollbackTargetInvalid,
    ActiveProviderChanged,
    ProviderTurnUnavailable,
    UnexpectedFailure,
    SharedWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRollbackExecutionError<Cause> {
    pub reason: RollbackFailureReason,
    pub thread_id: String,
    pub provider_thread_id: String,
    pub checkpoint_id: String,
    pub cause: Option<Cause>,
}

impl<Cause> CheckpointRollbackExecutionError<Cause> {
    pub fn message(&self) -> String {
        let Self {
            thread_id,
            provider_thread_id,
            checkpoint_id,
            ..
        } = self;
        match self.reason {
            RollbackFailureReason::RollbackTargetInvalid => format!(
                "Rollback target {checkpoint_id} for provider thread {provider_thread_id} on thread {thread_id} is incomplete or invalid."
            ),
            RollbackFailureReason::ActiveProviderChanged => format!(
                "Active provider changed before rollback target {checkpoint_id} could execute on thread {thread_id}."
            ),
            RollbackFailureReason::ProviderTurnUnavailable => format!(
                "Provider turn for rollback target {checkpoint_id} is unavailable on provider thread {provider_thread_id}."
            ),
            RollbackFailureReason::SharedWorkspace => SHARED_WORKSPACE_RESTORE_MESSAGE.to_owned(),
            RollbackFailureReason::UnexpectedFailure => ROLLBACK_FAILED_MESSAGE.to_owned(),
        }
    }
}

/// Why a step stopped the rollback: a refusal of its own, or a failure of a service it called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError<Cause> {
    Refused(RollbackFailureReason),
    Failed(Cause),
}

impl<Cause> From<Cause> for StepError<Cause> {
    fn from(cause: Cause) -> Self {
        Self::Failed(cause)
    }
}

/// The input of `CheckpointRollbackServiceV2Shape.execute`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackInput {
    pub thread_id: String,
    pub provider_thread_id: String,
    pub checkpoint_id: String,
    pub scope_id: String,
    /// Only `Some(false)` keeps the files as they are.
    pub restore_files: Option<bool>,
    /// The rewind command: names the request when repositories are reported as left unrestored.
    pub request_id: Option<String>,
}

/// `OrchestrationV2AppThread` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackThread {
    pub deleted_at: Option<String>,
    pub worktree_path: Option<String>,
    pub active_provider_thread_id: Option<String>,
    /// `modelSelection.instanceId`.
    pub model_instance_id: String,
}

/// `OrchestrationV2ProviderThread` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackProviderThread {
    pub id: String,
    pub provider_session_id: Option<String>,
    pub provider_instance_id: String,
}

/// `OrchestrationV2Checkpoint` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackCheckpoint {
    pub id: String,
    pub scope_id: String,
    pub status: String,
    pub reference: String,
    pub ordinal_within_scope: i64,
    pub app_run_ordinal: Option<i64>,
    /// The stored record.
    pub record: Value,
}

/// `OrchestrationV2CheckpointScope` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackScope {
    pub id: String,
    pub cwd: String,
    pub repository_path: Option<String>,
    /// The stored record.
    pub record: Value,
}

/// `ProjectionCheckpointRollbackContext` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackContext {
    pub thread: RollbackThread,
    pub provider_thread: Option<RollbackProviderThread>,
    pub checkpoint: Option<RollbackCheckpoint>,
    pub scope: Option<RollbackScope>,
    /// Ids of `runsToRollback`.
    pub runs_to_rollback: Vec<String>,
    /// Everything the context was read from.
    pub records: CheckpointRollbackContext,
}

/// `TaskFolder` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackTaskFolder {
    pub project_is_worktree: bool,
    /// `repositories[].worktreePath`.
    pub repository_worktree_paths: Vec<String>,
    /// The folder as `taskFolders.find` answered it.
    pub record: Value,
}

/// The folder T3 allocated for a thread: a task folder's project checkout sits below its root.
pub fn managed_restore_root(worktree_path: &str, task_folder: Option<&Value>) -> String {
    let Some(folder) = task_folder else {
        return worktree_path.to_owned();
    };
    if folder["projectPath"].as_str() != Some(worktree_path) {
        return worktree_path.to_owned();
    }
    folder["root"].as_str().unwrap_or(worktree_path).to_owned()
}

/// One entry of `checkpoints.restore`'s `targets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreTarget {
    pub scope: RollbackScope,
    pub checkpoint: RollbackCheckpoint,
}

/// The repositories of the thread's task folder, and those of them a file restore changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryRestore {
    pub scopes: Vec<RollbackScope>,
    pub targets: Vec<RestoreTarget>,
    /// Changed by a discarded run, with no snapshot of how they were before: left as they are.
    pub unrestorable: Vec<RollbackScope>,
}

/// What [`execute`] needs done, in the order it asks for it.
pub trait RollbackSteps: RestoreSafetyStores + Sync {
    /// `ProviderAdapterV2RollbackTarget`.
    type Target: Send + Sync;
    /// The session `sessions.open` returns.
    type Session: Send + Sync;
    /// The provider thread as the provider left it.
    type Snapshot: Send + Sync;

    fn get_checkpoint_rollback_context(
        &self,
        input: &RollbackInput,
    ) -> impl Future<Output = Result<RollbackContext, Self::Error>> + Send;
    /// `taskFolders.find`.
    fn find_task_folder(
        &self,
        worktree_path: &str,
    ) -> impl Future<Output = Result<Option<RollbackTaskFolder>, Self::Error>> + Send;
    /// Whether [`managed_restore_root`] lives under T3's managed worktrees directory.
    fn is_managed_restore_worktree(
        &self,
        worktree_path: &str,
        task_folder: Option<&RollbackTaskFolder>,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
    /// Refuses with `ProviderTurnUnavailable` when the target's provider turn is gone.
    fn rollback_target(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> impl Future<Output = Result<Self::Target, StepError<Self::Error>>> + Send;
    /// Recreates a checkout storage cleanup removed. Refuses with `SharedWorkspace` before it
    /// replaces a leftover folder that is not isolated.
    fn recreate_worktree(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        task_folder: Option<&RollbackTaskFolder>,
    ) -> impl Future<Output = Result<(), StepError<Self::Error>>> + Send;
    /// Called only for a file restore in a task folder. Fails when the repositories cannot be read.
    fn repository_restore(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> impl Future<Output = Result<RepositoryRestore, Self::Error>> + Send;
    /// `runtimePolicy.resolve`, then `sessions.open`.
    fn open_session(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> impl Future<Output = Result<Self::Session, Self::Error>> + Send;
    /// `session.rollbackThread`.
    fn rollback_thread(
        &self,
        session: &Self::Session,
        context: &RollbackContext,
        target: &Self::Target,
    ) -> impl Future<Output = Result<Self::Snapshot, Self::Error>> + Send;
    /// `checkpoints.restore`: changes all of the targets' folders or none.
    fn restore(
        &self,
        targets: &[RestoreTarget],
        scopes: &[RollbackScope],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    /// Deletes stale refs and repository snapshots, then writes the rollback's events under the
    /// thread's lock. `snapshot` is `None` when no run was rolled back, so the provider thread
    /// stays as the context has it.
    fn record_rollback(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        snapshot: Option<Self::Snapshot>,
        unrestorable: &[RollbackScope],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Rolls a thread back to a checkpoint. Nothing changes before every refusal has been ruled out,
/// except that a removed checkout is recreated.
pub async fn execute<S: RollbackSteps>(
    input: &RollbackInput,
    steps: &S,
) -> Result<(), CheckpointRollbackExecutionError<S::Error>> {
    run(input, steps).await.map_err(|error| {
        let (reason, cause) = match error {
            StepError::Refused(reason) => (reason, None),
            StepError::Failed(cause) => (RollbackFailureReason::UnexpectedFailure, Some(cause)),
        };
        CheckpointRollbackExecutionError {
            reason,
            thread_id: input.thread_id.clone(),
            provider_thread_id: input.provider_thread_id.clone(),
            checkpoint_id: input.checkpoint_id.clone(),
            cause,
        }
    })
}

async fn run<S: RollbackSteps>(
    input: &RollbackInput,
    steps: &S,
) -> Result<(), StepError<S::Error>> {
    let context = steps.get_checkpoint_rollback_context(input).await?;
    if context.thread.deleted_at.is_some() {
        return Ok(());
    }
    let restore_files = input.restore_files != Some(false);
    let worktree_path = context.thread.worktree_path.as_deref();
    let task_folder = match worktree_path {
        Some(worktree_path) => steps.find_task_folder(worktree_path).await?,
        None => None,
    };
    // A linked project folder is not a repository: it has no snapshot, by design.
    let linked_project_folder = task_folder
        .as_ref()
        .is_some_and(|folder| !folder.project_is_worktree);
    let invalid_target = StepError::Refused(RollbackFailureReason::RollbackTargetInvalid);
    let (Some(provider_thread), Some(checkpoint), Some(scope)) = (
        &context.provider_thread,
        &context.checkpoint,
        &context.scope,
    ) else {
        return Err(invalid_target);
    };
    // Missing or failed snapshots support conversation rewind; missing ones also restoring a task
    // folder's repositories.
    let usable = match checkpoint.status.as_str() {
        "ready" => true,
        "error" => !restore_files,
        "missing" => !restore_files || linked_project_folder,
        _ => false,
    };
    // A repository's checkpoints follow the thread's; they are not a place to rewind to.
    if provider_thread.provider_session_id.is_none()
        || scope.repository_path.is_some()
        || checkpoint.scope_id != scope.id
        || !usable
    {
        return Err(invalid_target);
    }
    if context.thread.active_provider_thread_id.as_ref() != Some(&provider_thread.id)
        || provider_thread.provider_instance_id != context.thread.model_instance_id
    {
        return Err(StepError::Refused(
            RollbackFailureReason::ActiveProviderChanged,
        ));
    }

    let target = steps.rollback_target(input, &context).await?;
    steps
        .recreate_worktree(input, &context, task_folder.as_ref())
        .await?;
    if restore_files {
        let repository_worktree_paths = task_folder
            .as_ref()
            .map_or(&[][..], |folder| &folder.repository_worktree_paths);
        let managed_worktree = match worktree_path {
            Some(worktree_path) => {
                steps
                    .is_managed_restore_worktree(worktree_path, task_folder.as_ref())
                    .await?
            }
            None => false,
        };
        let isolated = is_checkpoint_restore_isolated(
            &input.thread_id,
            worktree_path,
            &scope.cwd,
            repository_worktree_paths,
            managed_worktree,
            steps,
        )
        .await?;
        if !isolated {
            return Err(StepError::Refused(RollbackFailureReason::SharedWorkspace));
        }
    }

    // Before the provider conversation changes: a rewind with nothing to restore is refused.
    let repositories = if restore_files && task_folder.is_some() {
        steps.repository_restore(input, &context).await?
    } else {
        RepositoryRestore::default()
    };
    let mut restore_targets = Vec::new();
    if checkpoint.status == "ready" {
        restore_targets.push(RestoreTarget {
            scope: scope.clone(),
            checkpoint: checkpoint.clone(),
        });
    }
    restore_targets.extend(repositories.targets);
    if restore_files && restore_targets.is_empty() {
        return Err(invalid_target);
    }

    let session = steps.open_session(input, &context).await?;
    let snapshot = if context.runs_to_rollback.is_empty() {
        None
    } else {
        Some(steps.rollback_thread(&session, &context, &target).await?)
    };
    if restore_files {
        let mut scopes = vec![scope.clone()];
        scopes.extend(repositories.scopes);
        steps.restore(&restore_targets, &scopes).await?;
    }
    steps
        .record_rollback(input, &context, snapshot, &repositories.unrestorable)
        .await?;
    Ok(())
}

pub mod service;

#[cfg(test)]
mod tests;

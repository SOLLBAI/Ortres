//! The layer of `CheckpointRollbackService.ts`: [`RollbackSteps`] over the server's services, the
//! workspace lease and restore reservation around them, and `rollbackFailureClientMessage`.

// `ProviderAdapterV2Error` is part of the adapter contract and is over the limit.
#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_provider::provider_options::ModelSelection;
use ortres_store::checkpoint_context::{ContextCheckpoint, get_checkpoint_context};
use ortres_store::control_reads::rollback_context::{
    CheckpointRollbackTarget, get_checkpoint_rollback_context,
};
use ortres_store::control_reads::single_records::{get_run_message, get_thread};
use ortres_store::project_store::{ProjectStoreV2Error, get_project};
use ortres_store::thread_records::records::{
    ProjectionProviderControlTarget, get_provider_control_context,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{
    CheckpointRollbackExecutionError, ROLLBACK_FAILED_MESSAGE, RepositoryRestore, RestoreTarget,
    RollbackCheckpoint, RollbackContext, RollbackFailureReason, RollbackInput,
    RollbackProviderThread, RollbackScope, RollbackSteps, RollbackTaskFolder, RollbackThread,
    StepError, execute, managed_restore_root,
};
use crate::checkpoint_restore_safety::{
    CheckpointContext, ProviderSession, RestoreIsolationPaths, RestoreSafetyStores, ShellSnapshot,
    ThreadRecords, ThreadRecordsFilter, is_checkpoint_restore_isolated, resolve_path,
};
use crate::checkpoint_restore_stores::RestoreSafetyStoreError;
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::provider_session_manager::{
    OpenProviderSessionInput, ProviderSessionManagerV2Error, ProviderSessionManagerV2Shape,
};
use crate::run_execution_service::RunExecutionCause;
use crate::runtime_policy::{
    RuntimePolicyResolveInput, RuntimePolicyThread, RuntimePolicyV2, RuntimePolicyV2Error,
};
use crate::sql_client::SqlClient;
use crate::thread_command_executor::ThreadCommandExecutor;

/// `GIT_INDEX_LOCKED_DETAIL` of `vcs/VcsProcess.ts`.
pub const GIT_INDEX_LOCKED_DETAIL: &str =
    "Git's index is locked. Wait for other Git operations to finish, then try again.";

// The two contract helpers below are also in `orchestrator/helpers/contracts.rs`, which is private
// to the orchestrator.

/// `latestProviderTurnForAttempt`.
fn latest_provider_turn_for_attempt<'a>(
    provider_turns: &'a [Value],
    attempt_id: &str,
) -> Option<&'a Value> {
    (provider_turns.iter())
        .filter(|turn| turn["runAttemptId"] == attempt_id)
        .reduce(|latest, turn| {
            if turn["ordinal"].as_i64() > latest["ordinal"].as_i64() {
                turn
            } else {
                latest
            }
        })
}

/// `repositoryRewindCheckpoint`.
fn repository_rewind_checkpoint(checkpoints: &[Value], target_ordinal: i64) -> Option<&Value> {
    let ordinal = |checkpoint: &Value| checkpoint["ordinalWithinScope"].as_i64().unwrap_or(0);
    let has_run = |checkpoint: &Value| !checkpoint["runId"].is_null();
    let first = (checkpoints.iter())
        .filter(|checkpoint| {
            checkpoint["status"] == "ready" && ordinal(checkpoint) >= target_ordinal
        })
        .min_by_key(|checkpoint| ordinal(checkpoint))?;
    // A later run's own checkpoint holds that run's changes, not the state before them.
    if ordinal(first) != target_ordinal && has_run(first) {
        return None;
    }
    // A run whose snapshot failed in between may have changed the repository unrecorded.
    let end = ordinal(first);
    let unrecorded = checkpoints.iter().any(|checkpoint| {
        has_run(checkpoint)
            && (checkpoint["status"] == "error" || checkpoint["status"] == "missing")
            && ordinal(checkpoint) > target_ordinal
            && ordinal(checkpoint) < end
    });
    (!unrecorded).then_some(first)
}

/// The `cause` of a `CheckpointRollbackExecutionError`.
#[derive(Debug)]
pub enum RollbackCause {
    Store(RestoreSafetyStoreError),
    Policy(RuntimePolicyV2Error),
    Session(ProviderSessionManagerV2Error),
    Adapter(ProviderAdapterV2Error),
    /// `CheckpointRestoreError`, as its fields.
    Restore(RunExecutionCause),
    /// A failure of an input of this service.
    Service(RunExecutionCause),
    Write(EventSinkWriteError),
}

impl fmt::Display for RollbackCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => error.fmt(formatter),
            Self::Policy(error) => error.fmt(formatter),
            Self::Session(error) => error.fmt(formatter),
            Self::Adapter(error) => error.fmt(formatter),
            Self::Restore(cause) | Self::Service(cause) => cause.0.fmt(formatter),
            Self::Write(error) => formatter.write_str(&error.message()),
        }
    }
}

impl std::error::Error for RollbackCause {}

impl From<RestoreSafetyStoreError> for RollbackCause {
    fn from(error: RestoreSafetyStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<io::Error> for RollbackCause {
    fn from(error: io::Error) -> Self {
        Self::Store(error.into())
    }
}

/// The message clients see when a rollback fails. Only a held Git index lock and a mode above the
/// ceiling get their own explanation; other reasons carry internal ids or raw Git output.
pub fn rollback_failure_client_message(
    error: &CheckpointRollbackExecutionError<RollbackCause>,
) -> String {
    match &error.cause {
        Some(RollbackCause::Policy(policy @ RuntimePolicyV2Error::AboveCeiling { .. })) => {
            policy.to_string()
        }
        Some(RollbackCause::Restore(restore))
            if restore.0["cause"]["_tag"] == "VcsProcessExitError"
                && restore.0["cause"]["detail"] == GIT_INDEX_LOCKED_DETAIL =>
        {
            GIT_INDEX_LOCKED_DETAIL.to_owned()
        }
        _ => ROLLBACK_FAILED_MESSAGE.to_owned(),
    }
}

type Called<'a, T> = BoxFuture<'a, Result<T, RunExecutionCause>>;

/// The members of `CheckpointServiceV2` a rollback uses. Records are in their stored form.
pub trait RollbackCheckpoints: Send + Sync {
    /// `repositoryScopesIfReadable`: `None` when the repositories cannot be read.
    fn repository_scopes_if_readable(
        &self,
        root_scope: Value,
        project_id: String,
        worktree_path: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<Value>>>;

    /// `restore` of each `(scope, checkpoint)`. Fails with `CheckpointRestoreError`'s fields.
    fn restore(&self, targets: Vec<(Value, Value)>, scopes: Vec<Value>) -> Called<'_, ()>;

    fn delete_stale_refs(&self, scope: Value, checkpoints: Vec<Value>) -> Called<'_, ()>;

    fn discard_repository_snapshots(
        &self,
        root_scope: Value,
        thread: Value,
        ordinals: Vec<i64>,
    ) -> BoxFuture<'_, ()>;
}

/// The members of `GitWorkflowService` a rollback uses.
pub trait RollbackGit: Send + Sync {
    fn prune_worktrees(&self, cwd: String) -> Called<'_, ()>;
    /// Dropping the future must kill and reap the Git child first: the rollback then puts the
    /// folder it set aside back where the checkout was being written.
    fn create_worktree(&self, cwd: String, ref_name: String, path: String) -> Called<'_, ()>;
}

/// `pruneWorktrees`, then `createWorktree` of `branch` at `worktree_path`.
pub async fn recreate_checkout(
    git: &dyn RollbackGit,
    repository_path: String,
    worktree_path: String,
    branch: String,
) -> Result<(), RunExecutionCause> {
    git.prune_worktrees(repository_path.clone()).await?;
    git.create_worktree(repository_path, branch, worktree_path)
        .await
}

/// Recreates one checkout of a task folder, given its repository's path and its own.
pub type RecreateCheckout =
    Arc<dyn Fn(String, String) -> Called<'static, ()> + Send + Sync + 'static>;

/// The members of `TaskFolders` a rollback uses.
pub trait RollbackTaskFolders: Send + Sync {
    fn find(&self, worktree_path: String) -> Called<'_, Option<RollbackTaskFolder>>;

    /// `restore`, with `projectCommandsForLink(link_origin)`.
    fn restore(
        &self,
        task_folder: RollbackTaskFolder,
        branch: String,
        link_origin: Value,
        recreate: RecreateCheckout,
    ) -> Called<'_, ()>;
}

pub type Rollback<'a> = BoxFuture<'a, Result<(), CheckpointRollbackExecutionError<RollbackCause>>>;

/// `workspace/workspaceLease.ts`.
pub trait RollbackWorkspace: Send + Sync {
    fn with_workspace_lease<'a>(&'a self, cwd: &'a str, effect: Rollback<'a>) -> Rollback<'a>;

    fn with_checkpoint_restore_reservation<'a>(
        &'a self,
        cwd: &'a str,
        effect: Rollback<'a>,
    ) -> Rollback<'a>;
}

/// The members of `EventSinkV2` a rollback uses.
pub trait RollbackEvents: Send + Sync {
    fn write(&self, events: Vec<Value>) -> BoxFuture<'_, Result<(), EventSinkWriteError>>;
}

impl RollbackEvents for SqlEventSink {
    fn write(&self, events: Vec<Value>) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async move {
            let input = WriteWithEffectsInput {
                events,
                ..WriteWithEffectsInput::default()
            };
            SqlEventSink::write(self, input).await.map(|_| ())
        })
    }
}

pub type IsManagedWorktreePath = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>;

pub type AllocateEventId = Arc<dyn Fn(&str) -> Result<String, RunExecutionCause> + Send + Sync>;

/// What the layer is built from.
pub struct RollbackServices {
    pub sql: SqlClient,
    pub events: Arc<dyn RollbackEvents>,
    pub sessions: Arc<dyn ProviderSessionManagerV2Shape>,
    pub runtime_policy: Arc<dyn RuntimePolicyV2>,
    pub checkpoints: Arc<dyn RollbackCheckpoints>,
    pub git: Arc<dyn RollbackGit>,
    pub task_folders: Arc<dyn RollbackTaskFolders>,
    pub workspace: Arc<dyn RollbackWorkspace>,
    /// `makeIsManagedWorktreePath`.
    pub is_managed_worktree_path: IsManagedWorktreePath,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    /// `idAllocator.allocate.event`, for an event of the thread.
    pub allocate_event: AllocateEventId,
    /// `DateTime.now`, as the events store it.
    pub now: Arc<dyn Fn() -> String + Send + Sync>,
}

/// `CheckpointRollbackServiceV2`.
pub struct CheckpointRollbackServiceV2 {
    services: RollbackServices,
}

/// `layer`.
pub fn layer(services: RollbackServices) -> CheckpointRollbackServiceV2 {
    CheckpointRollbackServiceV2 { services }
}

impl CheckpointRollbackServiceV2 {
    /// Rolls back under the lease of the thread's worktree, and for a file restore also under a
    /// reservation of it, so no turn starts in a folder that is being rewritten.
    pub async fn execute(
        &self,
        input: &RollbackInput,
    ) -> Result<(), CheckpointRollbackExecutionError<RollbackCause>> {
        let services = &self.services;
        let thread = services
            .sql
            .read(|connection| get_thread(connection, &input.thread_id))
            .await
            .map_err(|error| failed(input, RestoreSafetyStoreError::from(error).into()))?;
        let Some(worktree_path) = thread["worktreePath"].as_str() else {
            return execute(input, services).await;
        };
        // Storage cleanup removes worktrees under the same lease.
        let worktree_path = resolve_path(worktree_path)
            .map_err(|error| failed(input, error.into()))?
            .to_string_lossy()
            .into_owned();
        let rollback = services
            .workspace
            .with_workspace_lease(&worktree_path, Box::pin(execute(input, services)));
        // Conversation-only rewinds touch no files; reserving for them would stall turn starts on
        // the slow provider rollback for nothing.
        if input.restore_files == Some(false) {
            return rollback.await;
        }
        services
            .workspace
            .with_checkpoint_restore_reservation(&worktree_path, rollback)
            .await
    }
}

fn failed(
    input: &RollbackInput,
    cause: RollbackCause,
) -> CheckpointRollbackExecutionError<RollbackCause> {
    CheckpointRollbackExecutionError {
        reason: RollbackFailureReason::UnexpectedFailure,
        thread_id: input.thread_id.clone(),
        provider_thread_id: input.provider_thread_id.clone(),
        checkpoint_id: input.checkpoint_id.clone(),
        cause: Some(cause),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, RollbackCause> {
    serde_json::from_value(value.clone())
        .map_err(|error| RollbackCause::Service(RunExecutionCause(error.to_string().into())))
}

fn scope_of(record: Value) -> RollbackScope {
    RollbackScope {
        id: text(&record["id"]),
        cwd: text(&record["cwd"]),
        repository_path: optional(&record["repositoryPath"]),
        record,
    }
}

fn checkpoint_of(record: Value) -> RollbackCheckpoint {
    RollbackCheckpoint {
        id: text(&record["id"]),
        scope_id: text(&record["scopeId"]),
        status: text(&record["status"]),
        reference: text(&record["ref"]),
        ordinal_within_scope: record["ordinalWithinScope"].as_i64().unwrap_or_default(),
        app_run_ordinal: record["appRunOrdinal"].as_i64(),
        record,
    }
}

/// A checkpoint of `getCheckpointContext` under the names of the contract.
fn recorded_checkpoint(checkpoint: ContextCheckpoint) -> Value {
    json!({
        "scopeId": checkpoint.scope_id,
        "runId": checkpoint.run_id,
        "ordinalWithinScope": checkpoint.ordinal_within_scope,
        "appRunOrdinal": checkpoint.app_run_ordinal,
        "status": checkpoint.status,
        "ref": checkpoint.checkpoint_ref,
    })
}

/// `repository.label ?? path.basename(repository.cwd)`.
fn repository_name(scope: &RollbackScope) -> String {
    match scope.record["label"].as_str() {
        Some(label) => label.to_owned(),
        None => Path::new(&scope.cwd)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
}

/// A leftover worktree folder moved out of the way. Set aside, not removed: a checkout that fails,
/// or is interrupted, puts the folder and its files back.
struct SetAside {
    worktree_path: PathBuf,
    aside: PathBuf,
    /// The new checkout is in place, so the folder set aside goes.
    recreated: bool,
    settled: bool,
}

impl SetAside {
    fn open(worktree_path: &str) -> io::Result<Self> {
        let worktree_path = PathBuf::from(worktree_path);
        let parent = worktree_path.parent().unwrap_or(Path::new("."));
        let aside = parent.join(format!(".t3-replaced-{}", random_uuid_v4()));
        std::fs::create_dir(&aside)?;
        if let Err(error) = std::fs::rename(&worktree_path, aside.join("folder")) {
            let _ = std::fs::remove_dir(&aside);
            return Err(error);
        }
        Ok(Self {
            worktree_path,
            aside,
            recreated: false,
            settled: false,
        })
    }

    fn put_back(&self) -> io::Result<()> {
        match std::fs::remove_dir_all(&self.worktree_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        std::fs::rename(self.aside.join("folder"), &self.worktree_path)?;
        std::fs::remove_dir_all(&self.aside)
    }

    fn settle(&mut self) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        let settled = if self.recreated {
            std::fs::remove_dir_all(&self.aside)
        } else {
            self.put_back()
        };
        if let Err(cause) = settled {
            tracing::warn!(
                worktree_path = %self.worktree_path.display(),
                set_aside = %self.aside.join("folder").display(),
                %cause,
                "Edit from here left a worktree folder set aside"
            );
        }
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        self.settle();
    }
}

impl RestoreSafetyStores for RollbackServices {
    type Error = RollbackCause;

    async fn get_shell_snapshot(&self) -> Result<ShellSnapshot, RollbackCause> {
        Ok(self.sql.get_shell_snapshot().await?)
    }

    async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[&str],
        filter: ThreadRecordsFilter<'_>,
    ) -> Result<ThreadRecords, RollbackCause> {
        Ok(self
            .sql
            .get_thread_records(thread_id, fields, filter)
            .await?)
    }

    async fn get_checkpoint_context(
        &self,
        thread_id: &str,
    ) -> Result<CheckpointContext, RollbackCause> {
        Ok(RestoreSafetyStores::get_checkpoint_context(&self.sql, thread_id).await?)
    }

    async fn get_provider_sessions(
        &self,
        thread_id: &str,
    ) -> Result<Vec<ProviderSession>, RollbackCause> {
        Ok(self.sql.get_provider_sessions(thread_id).await?)
    }

    async fn get_project_workspace_root(
        &self,
        project_id: &str,
    ) -> Result<Option<String>, RollbackCause> {
        Ok(self.sql.get_project_workspace_root(project_id).await?)
    }

    async fn get_restore_isolation_paths(
        &self,
    ) -> Result<Option<Vec<RestoreIsolationPaths>>, RollbackCause> {
        Ok(RestoreSafetyStores::get_restore_isolation_paths(&self.sql).await?)
    }
}

impl RollbackServices {
    async fn project_root(&self, project_id: &str) -> Result<Option<String>, RollbackCause> {
        let project: Result<_, ProjectStoreV2Error> = self
            .sql
            .read(|connection| get_project(connection, project_id, false))
            .await;
        let project = project.map_err(RestoreSafetyStoreError::Project)?;
        Ok(project.map(|project| project.workspace_root))
    }

    async fn worktree_isolated(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> Result<bool, RollbackCause> {
        let Some(scope) = &context.scope else {
            return Ok(false);
        };
        let worktree_path = context.thread.worktree_path.as_deref();
        let managed_worktree = match worktree_path {
            Some(worktree_path) => {
                (self.is_managed_worktree_path)(worktree_path.to_owned()).await?
            }
            None => false,
        };
        is_checkpoint_restore_isolated(
            &input.thread_id,
            worktree_path,
            &scope.cwd,
            &[],
            managed_worktree,
            self,
        )
        .await
    }

    async fn recreate(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        task_folder: Option<&RollbackTaskFolder>,
    ) -> Result<(), StepError<RollbackCause>> {
        let thread = &context.records.thread;
        let (Some(worktree_path), Some(branch)) = (
            context.thread.worktree_path.as_deref(),
            thread["branch"].as_str(),
        ) else {
            return Ok(());
        };
        if let Some(task_folder) = task_folder {
            // Cleanup can remove any of the folder's checkouts; the linked project folder has none.
            let git = Arc::clone(&self.git);
            let ref_name = branch.to_owned();
            let recreate: RecreateCheckout = Arc::new(move |repository_path, worktree_path| {
                let git = Arc::clone(&git);
                let branch = ref_name.clone();
                Box::pin(async move {
                    recreate_checkout(git.as_ref(), repository_path, worktree_path, branch).await
                })
            });
            self.task_folders
                .restore(
                    task_folder.clone(),
                    branch.to_owned(),
                    thread["linkOrigin"].clone(),
                    recreate,
                )
                .await
                .map_err(RollbackCause::Service)?;
            return Ok(());
        }
        // Recreated only where the server would have made it, as turn start does. A failed removal
        // can leave the folder without its checkout; only a file restore replaces it.
        let restore_files = input.restore_files != Some(false);
        let folder = worktree_path.to_owned();
        let (exists, leftover) = blocking(move || {
            let exists = std::fs::exists(&folder)?;
            let leftover =
                restore_files && exists && !std::fs::exists(Path::new(&folder).join(".git"))?;
            Ok((exists, leftover))
        })
        .await
        .map_err(RollbackCause::from)?;
        if (exists && !leftover) || !(self.is_managed_worktree_path)(worktree_path.to_owned()).await
        {
            return Ok(());
        }
        let Some(root) = self.project_root(&text(&thread["projectId"])).await? else {
            return Ok(());
        };
        let recreate = recreate_checkout(
            self.git.as_ref(),
            root,
            worktree_path.to_owned(),
            branch.to_owned(),
        );
        if !leftover {
            recreate.await.map_err(RollbackCause::Service)?;
            return Ok(());
        }
        if !self.worktree_isolated(input, context).await? {
            return Err(StepError::Refused(RollbackFailureReason::SharedWorkspace));
        }
        // Not on the blocking pool: an interrupt there would leave the folder moved with no one to
        // put it back. Both calls are renames.
        let mut aside = SetAside::open(worktree_path).map_err(RollbackCause::from)?;
        let recreated = recreate.await;
        if recreated.is_ok() {
            // Set here: a runtime that shuts down drops the closure without running it.
            aside.recreated = true;
            // The folder can be large, and removing it changes nothing in the worktree.
            let _ = tokio::task::spawn_blocking(move || aside.settle()).await;
        } else {
            // Not on the blocking pool: an interrupt would free the lease and the reservation
            // while the folders are still moving.
            aside.settle();
        }
        recreated.map_err(RollbackCause::Service)?;
        Ok(())
    }

    async fn write_events(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        snapshot: Option<Value>,
        unrestorable: &[RollbackScope],
    ) -> Result<(), RollbackCause> {
        let records = &context.records;
        let thread_id = input.thread_id.as_str();
        let now = (self.now)();
        let mut events = Vec::new();
        // First, so a client that sees the runs rolled back already knows what was left.
        if let Some(request_id) = &input.request_id
            && !unrestorable.is_empty()
        {
            let mut thread = self
                .sql
                .read(|connection| get_thread(connection, thread_id))
                .await
                .map_err(RestoreSafetyStoreError::from)?;
            let instance = thread["providerInstanceId"].clone();
            thread["rollbackUnrestored"] = json!({
                "requestId": request_id,
                "repositories": unrestorable.iter().map(repository_name).collect::<Vec<_>>(),
            });
            thread["updatedAt"] = json!(now);
            events.push(json!({
                "type": "thread.metadata-updated",
                "threadId": thread_id,
                "providerInstanceId": instance,
                "occurredAt": now,
                "payload": thread,
            }));
        }
        let Some(recorded) = &records.provider_thread else {
            return Ok(());
        };
        let target_ordinal = context
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.app_run_ordinal)
            .unwrap_or(0);
        let mut provider_thread = snapshot.unwrap_or_else(|| recorded.clone());
        provider_thread["lastRunOrdinal"] = if target_ordinal == 0 {
            Value::Null
        } else {
            json!(target_ordinal)
        };
        provider_thread["updatedAt"] = json!(now);
        let instance = &recorded["providerInstanceId"];
        events.push(json!({
            "type": "provider-thread.updated",
            "threadId": thread_id,
            "driver": recorded["driver"],
            "providerInstanceId": instance,
            "occurredAt": now,
            "payload": provider_thread,
        }));
        for stale in &records.stale_checkpoints {
            let mut payload = stale.clone();
            payload["status"] = json!("stale");
            let mut event = json!({
                "type": "checkpoint.captured",
                "threadId": thread_id,
                "nodeId": stale["nodeId"],
                "providerInstanceId": instance,
                "occurredAt": now,
                "payload": payload,
            });
            if !stale["runId"].is_null() {
                event["runId"] = stale["runId"].clone();
            }
            events.push(event);
        }
        for run in &records.runs_to_rollback {
            let root = (records.root_nodes.iter()).find(|node| node["id"] == run["rootNodeId"]);
            let rolled_back = |record: &Value| {
                let mut record = record.clone();
                record["status"] = json!("rolled_back");
                record["completedAt"] = json!(now);
                record
            };
            let mut event = json!({
                "type": "run.updated",
                "threadId": thread_id,
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": rolled_back(run),
            });
            if let Some(root) = root {
                event["nodeId"] = root["id"].clone();
            }
            events.push(event);
            if let Some(root) = root {
                events.push(json!({
                    "type": "node.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "nodeId": root["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": rolled_back(root),
                }));
            }
        }
        for event in &mut events {
            event["id"] = json!((self.allocate_event)(thread_id).map_err(RollbackCause::Service)?);
        }
        self.events
            .write(events)
            .await
            .map_err(RollbackCause::Write)
    }
}

impl RollbackSteps for RollbackServices {
    type Target = ProviderAdapterV2RollbackTarget;
    type Session = Arc<dyn ProviderAdapterV2SessionRuntime>;
    /// The provider thread as the provider left it, in its stored form.
    type Snapshot = Value;

    async fn get_checkpoint_rollback_context(
        &self,
        input: &RollbackInput,
    ) -> Result<RollbackContext, RollbackCause> {
        let target = CheckpointRollbackTarget {
            provider_thread_id: &input.provider_thread_id,
            checkpoint_id: &input.checkpoint_id,
            scope_id: &input.scope_id,
        };
        let records = self
            .sql
            .read(|connection| {
                get_checkpoint_rollback_context(connection, &input.thread_id, target)
            })
            .await
            .map_err(RestoreSafetyStoreError::from)?;
        let thread = &records.thread;
        Ok(RollbackContext {
            thread: RollbackThread {
                deleted_at: optional(&thread["deletedAt"]),
                worktree_path: optional(&thread["worktreePath"]),
                active_provider_thread_id: optional(&thread["activeProviderThreadId"]),
                model_instance_id: text(&thread["modelSelection"]["instanceId"]),
            },
            provider_thread: (records.provider_thread.as_ref()).map(|thread| {
                RollbackProviderThread {
                    id: text(&thread["id"]),
                    provider_session_id: optional(&thread["providerSessionId"]),
                    provider_instance_id: text(&thread["providerInstanceId"]),
                }
            }),
            checkpoint: records.checkpoint.clone().map(checkpoint_of),
            scope: records.scope.clone().map(scope_of),
            runs_to_rollback: (records.runs_to_rollback.iter())
                .map(|run| text(&run["id"]))
                .collect(),
            records,
        })
    }

    async fn find_task_folder(
        &self,
        worktree_path: &str,
    ) -> Result<Option<RollbackTaskFolder>, RollbackCause> {
        self.task_folders
            .find(worktree_path.to_owned())
            .await
            .map_err(RollbackCause::Service)
    }

    async fn is_managed_restore_worktree(
        &self,
        worktree_path: &str,
        task_folder: Option<&RollbackTaskFolder>,
    ) -> Result<bool, RollbackCause> {
        let root = managed_restore_root(worktree_path, task_folder.map(|folder| &folder.record));
        Ok((self.is_managed_worktree_path)(root).await)
    }

    async fn rollback_target(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> Result<ProviderAdapterV2RollbackTarget, StepError<RollbackCause>> {
        let checkpoint_id = &input.checkpoint_id;
        let target_ordinal = context
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.app_run_ordinal)
            .unwrap_or(0);
        if target_ordinal == 0 {
            return Ok(decode(&json!({
                "type": "thread_start",
                "checkpointId": checkpoint_id,
                "appRunOrdinal": 0,
            }))?);
        }
        let records = &context.records;
        let unavailable = || StepError::Refused(RollbackFailureReason::ProviderTurnUnavailable);
        let attempt = records.target_attempt.as_ref().ok_or_else(unavailable)?;
        let turns = &records.provider_turns;
        let turn = latest_provider_turn_for_attempt(turns, &attempt.id)
            .or_else(|| {
                let id = attempt.provider_turn_id.as_deref()?;
                turns.iter().find(|turn| turn["id"] == id)
            })
            .ok_or_else(unavailable)?;
        let provider_thread_id = text(&turn["providerThreadId"]);
        if context
            .provider_thread
            .as_ref()
            .is_none_or(|thread| thread.id != provider_thread_id)
        {
            return Err(unavailable());
        }
        let target = ProjectionProviderControlTarget {
            provider_thread_id,
            provider_turn_id: text(&turn["id"]),
            attempt_id: Some(attempt.id.clone()),
            message_id: None,
        };
        let thread_id = input.thread_id.as_str();
        let control = self
            .sql
            .read(|connection| get_provider_control_context(connection, thread_id, &target))
            .await
            .map_err(RestoreSafetyStoreError::from)
            .map_err(RollbackCause::Store)?;
        let message = match &control.attempt {
            None => None,
            Some(attempt) => {
                let run_id = text(&attempt["runId"]);
                self.sql
                    .read(|connection| get_run_message(connection, thread_id, &run_id))
                    .await
                    .map_err(RestoreSafetyStoreError::from)
                    .map_err(RollbackCause::Store)?
            }
        };
        let mut target = json!({
            "type": "provider_turn",
            "checkpointId": checkpoint_id,
            "appRunOrdinal": target_ordinal,
            "providerTurn": turn,
        });
        if let Some(message) = message {
            target["message"] = message;
        }
        Ok(decode(&target)?)
    }

    async fn recreate_worktree(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        task_folder: Option<&RollbackTaskFolder>,
    ) -> Result<(), StepError<RollbackCause>> {
        self.recreate(input, context, task_folder).await
    }

    async fn repository_restore(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> Result<RepositoryRestore, RollbackCause> {
        let Some(scope) = &context.scope else {
            return Ok(RepositoryRestore::default());
        };
        let thread = &context.records.thread;
        let readable = self
            .checkpoints
            .repository_scopes_if_readable(
                scope.record.clone(),
                text(&thread["projectId"]),
                context.thread.worktree_path.clone(),
            )
            .await;
        // Unknown repositories are not "none": the rewind would leave their changes unmentioned.
        let Some(repositories) = readable else {
            return Err(RollbackCause::Service(RunExecutionCause(
                "The thread's repositories could not be read.".into(),
            )));
        };
        let recorded: Vec<Value> = if repositories.is_empty() {
            Vec::new()
        } else {
            let thread_id = input.thread_id.as_str();
            let read = self
                .sql
                .read(|connection| get_checkpoint_context(connection, thread_id))
                .await
                .map_err(RestoreSafetyStoreError::from)?;
            read.checkpoints
                .into_iter()
                .map(recorded_checkpoint)
                .collect()
        };
        let target_ordinal = context
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.app_run_ordinal)
            .unwrap_or(0);
        let mut restore = RepositoryRestore {
            scopes: repositories.into_iter().map(scope_of).collect(),
            ..RepositoryRestore::default()
        };
        for repository in &restore.scopes {
            let own: Vec<Value> = (recorded.iter())
                .filter(|candidate| candidate["scopeId"] == repository.id.as_str())
                .cloned()
                .collect();
            if let Some(target) = repository_rewind_checkpoint(&own, target_ordinal) {
                restore.targets.push(RestoreTarget {
                    scope: repository.clone(),
                    checkpoint: checkpoint_of(target.clone()),
                });
                continue;
            }
            let changed = own.iter().any(|candidate| {
                candidate["ordinalWithinScope"].as_i64() > Some(target_ordinal)
                    && (candidate["status"] == "ready" || !candidate["runId"].is_null())
            });
            if changed {
                restore.unrestorable.push(repository.clone());
            }
        }
        if !restore.unrestorable.is_empty() {
            let repositories: Vec<_> = (restore.unrestorable.iter())
                .map(|repository| repository.cwd.as_str())
                .collect();
            tracing::warn!(
                thread_id = input.thread_id,
                ?repositories,
                "Edit from here cannot restore repositories without a snapshot"
            );
        }
        Ok(restore)
    }

    async fn open_session(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
    ) -> Result<Self::Session, RollbackCause> {
        let thread = &context.records.thread;
        let model_selection: ModelSelection = decode(&thread["modelSelection"])?;
        let runtime_policy = self
            .runtime_policy
            .resolve(RuntimePolicyResolveInput {
                thread: RuntimePolicyThread {
                    id: text(&thread["id"]),
                    project_id: text(&thread["projectId"]),
                    runtime_mode: decode(&thread["runtimeMode"])?,
                    interaction_mode: decode(&thread["interactionMode"])?,
                    worktree_path: context.thread.worktree_path.clone(),
                },
                model_selection: model_selection.clone(),
            })
            .await
            .map_err(RollbackCause::Policy)?;
        let provider_thread =
            (context.records.provider_thread.as_ref()).map_or(&Value::Null, |thread| thread);
        self.sessions
            .open(OpenProviderSessionInput {
                thread_id: input.thread_id.clone(),
                provider_session_id: text(&provider_thread["providerSessionId"]),
                model_selection,
                runtime_policy,
                resume_from_session: context.records.provider_session.clone(),
                initial_native_thread_id: optional(&provider_thread["nativeThreadRef"]["nativeId"]),
                initial_provider_item_identity_version:
                    (provider_thread["nativeMetadata"]["itemIdentityVersion"].as_u64())
                        .and_then(|version| u8::try_from(version).ok()),
                on_waiting_for_capacity: None,
            })
            .await
            .map_err(RollbackCause::Session)
    }

    async fn rollback_thread(
        &self,
        session: &Self::Session,
        context: &RollbackContext,
        target: &ProviderAdapterV2RollbackTarget,
    ) -> Result<Value, RollbackCause> {
        let records = &context.records;
        let provider_thread = (records.provider_thread.as_ref()).map_or(&Value::Null, |t| t);
        // Rolled-back turns remain in audit history but no longer exist in the provider
        // conversation.
        let rolled_back: HashSet<&str> = (records.rolled_back_attempt_ids.iter())
            .map(String::as_str)
            .collect();
        let turns = (records.provider_turns.iter())
            .filter(|turn| {
                turn["providerThreadId"] == provider_thread["id"]
                    && (turn["runAttemptId"].as_str())
                        .is_none_or(|attempt| !rolled_back.contains(attempt))
            })
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        let snapshot = session
            .rollback_thread(ProviderAdapterV2RollbackThreadInput {
                provider_thread: decode(provider_thread)?,
                target: target.clone(),
                provider_thread_turns: turns,
            })
            .await
            .map_err(RollbackCause::Adapter)?;
        serde_json::to_value(snapshot.provider_thread)
            .map_err(|error| RollbackCause::Service(RunExecutionCause(error.to_string().into())))
    }

    async fn restore(
        &self,
        targets: &[RestoreTarget],
        scopes: &[RollbackScope],
    ) -> Result<(), RollbackCause> {
        let targets = (targets.iter())
            .map(|target| {
                (
                    target.scope.record.clone(),
                    target.checkpoint.record.clone(),
                )
            })
            .collect();
        let scopes = scopes.iter().map(|scope| scope.record.clone()).collect();
        self.checkpoints
            .restore(targets, scopes)
            .await
            .map_err(RollbackCause::Restore)
    }

    async fn record_rollback(
        &self,
        input: &RollbackInput,
        context: &RollbackContext,
        snapshot: Option<Value>,
        unrestorable: &[RollbackScope],
    ) -> Result<(), RollbackCause> {
        let records = &context.records;
        if let Some(scope) = context.scope.as_ref().map(|scope| scope.record.clone()) {
            let stale: Vec<Value> = (records.stale_checkpoints.iter())
                .filter(|stale| stale["scopeId"] == scope["id"])
                .cloned()
                .collect();
            if !stale.is_empty() {
                self.checkpoints
                    .delete_stale_refs(scope.clone(), stale)
                    .await
                    .map_err(RollbackCause::Service)?;
            }
            let ordinals = (records.runs_to_rollback.iter())
                .filter_map(|run| run["ordinal"].as_i64())
                .collect();
            self.checkpoints
                .discard_repository_snapshots(scope, records.thread.clone(), ordinals)
                .await;
        }
        // Locked against full-row thread writes that could restore the old native session after the
        // rollback.
        self.thread_commands
            .with_lock(
                input.thread_id.clone(),
                self.write_events(input, context, snapshot, unrestorable),
            )
            .await
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;

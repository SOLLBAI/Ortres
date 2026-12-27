#![allow(dead_code)]

//! Port of `apps/server/src/project/ScratchThreadPromotion.ts`: turns a No project thread's folder
//! into a project, in place, and moves every thread working in that folder into it.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::thread_has_unfinished_work;
use ortres_orchestration::thread_management_inputs::{ThreadDispatch, ThreadRecordReads};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::managed_project_folders::{ManagedProjectFolders, Projects};
use super::project_service::{ProjectBootstrapInput, ProjectServiceError, blocking};
use crate::worktrees_directory::dirname;

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct ScratchThreadPromotionError {
    pub reason: String,
    pub cause: Option<WriteCause>,
}

impl fmt::Display for ScratchThreadPromotionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for ScratchThreadPromotionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let cause = self.cause.as_deref()?;
        Some(cause)
    }
}

fn refused(reason: impl Into<String>) -> ScratchThreadPromotionError {
    ScratchThreadPromotionError {
        reason: reason.into(),
        cause: None,
    }
}

fn fail<E: Into<WriteCause>>(
    reason: impl Into<String>,
) -> impl FnOnce(E) -> ScratchThreadPromotionError {
    let reason = reason.into();
    move |cause| ScratchThreadPromotionError {
        reason,
        cause: Some(cause.into()),
    }
}

/// `ThreadManagementService.getThreadShell`.
pub trait ThreadShells: Send + Sync {
    /// The encoded shell, `None` for a thread that is not there.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>>;
}

/// `ThreadManagementService.readShellSnapshot`.
pub trait ShellSnapshotReads: Send + Sync {
    /// The encoded snapshot, its decode already run.
    fn read_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, WriteCause>>;
}

/// `ScheduledTaskService.moveThreadTasks`.
pub trait ThreadTaskMoves: Send + Sync {
    fn move_thread_tasks<'a>(
        &'a self,
        thread_ids: &'a [String],
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedScratchThread {
    pub project_id: String,
}

/// `ThreadManagementService.dispatch`, for the command that moves a thread.
pub trait FolderAdoption: Send + Sync {
    fn adopt_folder<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>>;
}

impl<T: ThreadDispatch> FolderAdoption for T {
    fn adopt_folder<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let dispatched = ThreadDispatch::dispatch(self, command).await;
            dispatched.map(drop).map_err(WriteCause::from)
        })
    }
}

pub struct ScratchThreadPromotion {
    pub managed_folders: Arc<ManagedProjectFolders>,
    pub projects: Arc<dyn Projects>,
    pub shells: Arc<dyn ThreadShells>,
    pub snapshots: Arc<dyn ShellSnapshotReads>,
    pub records: Arc<dyn ThreadRecordReads>,
    pub threads: Arc<dyn FolderAdoption>,
    pub tasks: Arc<dyn ThreadTaskMoves>,
}

fn text<'a>(thread: &'a Value, key: &str) -> &'a str {
    thread[key].as_str().unwrap_or_default()
}

async fn real_path(folder: String) -> String {
    blocking(move || node_realpath(&folder).unwrap_or(folder)).await
}

impl ScratchThreadPromotion {
    /// `promote`. Running it again finishes a partial move.
    pub async fn promote(
        &self,
        thread_id: &str,
    ) -> Result<PromotedScratchThread, ScratchThreadPromotionError> {
        let thread = self
            .shells
            .get_thread_shell(thread_id)
            .await
            .map_err(fail("Could not read the thread."))?
            .ok_or_else(|| refused("Thread not found."))?;
        let project_root = self
            .projects
            .root_of(text(&thread, "projectId"))
            .await
            .map_err(fail("Could not read the thread's project."))?;
        let folder = thread["worktreePath"]
            .as_str()
            .or(project_root.as_deref())
            .map(str::to_owned);
        let scratch_root = self.managed_folders.scratch_root().await;
        let is_scratch = self
            .managed_folders
            .is_scratch_project(text(&thread, "projectId"))
            .await;
        // A thread already rooted at its folder is a partial earlier promotion; finish it.
        let already_promoted = !is_scratch && project_root.is_some() && project_root == folder;
        let only_own_folder = "Only a No project thread with its own folder can become a project.";
        let (Some(folder), Some(scratch_root)) = (folder, scratch_root) else {
            return Err(refused(only_own_folder));
        };
        if real_path(dirname(&folder)).await != real_path(scratch_root).await
            || !(is_scratch || already_promoted)
        {
            return Err(refused(only_own_folder));
        }

        let options = ShellRowOptions {
            worktree_path: Some(folder.clone()),
            ..ShellRowOptions::default()
        };
        let snapshot = self
            .snapshots
            .read_shell_snapshot(&options)
            .await
            .map_err(fail("Could not read the threads in this folder."))?;
        let title = text(&thread, "title").to_owned();
        let mut move_set: IndexMap<String, Value> = IndexMap::new();
        if is_scratch {
            move_set.insert(text(&thread, "id").to_owned(), thread);
        }
        for list in ["threads", "archivedThreads"] {
            for candidate in snapshot[list].as_array().into_iter().flatten() {
                let project_id = text(candidate, "projectId");
                if self.managed_folders.is_scratch_project(project_id).await {
                    move_set.insert(text(candidate, "id").to_owned(), candidate.clone());
                }
            }
        }

        for (id, candidate) in &move_set {
            let filter = ProjectionRecordFilter {
                turn_item_types: Some(Vec::new()),
                ..ProjectionRecordFilter::default()
            };
            let fields = [
                ProjectionRecordField::Runs,
                ProjectionRecordField::RuntimeRequests,
            ];
            let title = text(candidate, "title");
            let records = self
                .records
                .get_thread_records(id, &fields, filter)
                .await
                .map_err(fail(format!("Could not read \"{title}\".")))?;
            if thread_has_unfinished_work(&records) {
                return Err(refused(format!(
                    "\"{title}\" is still working. Finish or stop it first."
                )));
            }
        }

        // `Effect.uninterruptible`: from here on a caller that leaves does not stop the move.
        let moving = tokio::spawn(move_into_project(
            Arc::clone(&self.projects),
            Arc::clone(&self.tasks),
            Arc::clone(&self.threads),
            title,
            folder,
            move_set,
        ));
        match moving.await {
            Ok(moved) => moved,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // The runtime is shutting down, so nothing polls this again.
                Err(_) => std::future::pending().await,
            },
        }
    }
}

async fn move_into_project(
    projects: Arc<dyn Projects>,
    tasks: Arc<dyn ThreadTaskMoves>,
    threads: Arc<dyn FolderAdoption>,
    title: String,
    folder: String,
    move_set: IndexMap<String, Value>,
) -> Result<PromotedScratchThread, ScratchThreadPromotionError> {
    let project_id = create_project(projects.as_ref(), title, folder).await?;
    let thread_ids: Vec<String> = move_set.keys().cloned().collect();
    tasks
        .move_thread_tasks(&thread_ids, &project_id)
        .await
        .map_err(fail("Could not move the thread's scheduled tasks."))?;
    for (id, candidate) in &move_set {
        let command = json!({
            "type": "thread.project.adopt-folder",
            "commandId": format!("scratch-promotion:{}", random_uuid_v4()),
            "threadId": id,
            "projectId": project_id,
        });
        let title = text(candidate, "title");
        threads
            .adopt_folder(&command)
            .await
            .map_err(fail(format!("Could not move \"{title}\". Try again.")))?;
    }
    Ok(PromotedScratchThread { project_id })
}

/// `createProject`. `bootstrap` returns the project that already owns the folder, so retries reuse
/// it.
async fn create_project(
    projects: &dyn Projects,
    title: String,
    workspace_root: String,
) -> Result<String, ScratchThreadPromotionError> {
    let id = random_uuid_v4();
    let bootstrapped = projects.bootstrap_project(ProjectBootstrapInput {
        command_id: format!("scratch-promotion-project:{id}"),
        project_id: id,
        title,
        workspace_root,
        ..Default::default()
    });
    match bootstrapped.await {
        Ok((project_id, _)) => Ok(project_id),
        // bootstrap reads before locking; racing creates return the winner in a conflict.
        Err(ProjectServiceError::Conflict(conflict)) => Ok(conflict.conflicting_project_id),
        Err(error) => Err(fail("Could not create the project.")(error)),
    }
}

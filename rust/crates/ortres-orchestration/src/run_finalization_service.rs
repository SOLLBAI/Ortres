//! Port of `apps/server/src/orchestration-v2/RunFinalizationService.ts`: what happens once a run
//! is over. Its checkpoint is captured before the thread's next turn may start; everything that
//! only updates the display goes on in the background.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_store::control_reads::ProjectionStoreV2Error;
use serde_json::Value;
use tokio::task::{JoinHandle, JoinSet};

use crate::checkpoint_capture_service::{CaptureExecuteInput, CheckpointCaptureServiceV2Shape};
use crate::provider_commit_batch::BoxError;

const REPOSITORY_REFRESH_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFinalizationOperation {
    CaptureCheckpoint,
    RefreshWorkspace,
}

impl RunFinalizationOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CaptureCheckpoint => "capture-checkpoint",
            Self::RefreshWorkspace => "refresh-workspace",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunFinalizationError {
    pub thread_id: String,
    pub run_id: String,
    pub scope_id: String,
    pub operation: RunFinalizationOperation,
    pub cause: BoxError,
}

impl RunFinalizationError {
    pub const TAG: &'static str = "RunFinalizationError";

    fn new(
        input: &CaptureExecuteInput,
        operation: RunFinalizationOperation,
        cause: BoxError,
    ) -> Self {
        Self {
            thread_id: input.thread_id.clone(),
            run_id: input.run_id.clone(),
            scope_id: input.scope_id.clone(),
            operation,
            cause,
        }
    }
}

impl std::fmt::Display for RunFinalizationError {
    // The TypeScript error declares no message; its cause tells what went wrong.
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

impl std::error::Error for RunFinalizationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.cause)
    }
}

#[derive(Debug, Clone)]
pub struct RunFinalizationRefreshError {
    pub cwd: String,
    pub cause: BoxError,
}

impl RunFinalizationRefreshError {
    pub const TAG: &'static str = "RunFinalizationRefreshError";
}

impl std::fmt::Display for RunFinalizationRefreshError {
    // The TypeScript error declares no message; its cause tells what went wrong.
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

impl std::error::Error for RunFinalizationRefreshError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.cause)
    }
}

/// A scope of `ProjectionCheckpointContext`, as far as this service reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointContextScope {
    pub id: String,
    pub cwd: String,
    pub repository_path: Option<String>,
}

/// A checkpoint of `ProjectionCheckpointContext`, as far as this service reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointContextCheckpoint {
    pub scope_id: String,
    pub run_id: Option<String>,
}

/// `ProjectionCheckpointContext` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointContext {
    pub checkpoint_scopes: Vec<CheckpointContextScope>,
    pub checkpoints: Vec<CheckpointContextCheckpoint>,
}

/// `OrchestrationV2ThreadShell` subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadShell {
    pub project_id: String,
    pub branch: Option<String>,
    pub active_run_id: Option<String>,
}

/// The reads of `ProjectionStoreV2` this service needs.
pub trait RunFinalizationProjections: Send + Sync {
    fn get_checkpoint_context<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<CheckpointContext, ProjectionStoreV2Error>>;
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ThreadShell>, ProjectionStoreV2Error>>;
}

/// The methods of `WorkspaceEntries` and `PullRequestService` the observer needs.
pub trait RunFinalizationCaches: Send + Sync {
    /// `WorkspaceEntries.refresh`
    fn refresh<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;
    /// `PullRequestService.refreshAfterTurn`, without its `pushed` option.
    fn refresh_after_turn<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, ()>;
}

/// The methods of `VcsStatusBroadcaster` the observer needs.
pub trait RunFinalizationVcsStatus: Send + Sync {
    /// The `VcsStatusLocalResult` as JSON.
    fn refresh_local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, BoxError>>;
    fn refresh_pull_request_status<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// The methods of `ProjectService` and `ProjectEnrichmentService` the observer needs.
pub trait RunFinalizationProjects: Send + Sync {
    /// The project's `workspaceRoot`; `None` without such a project.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>>;
    fn read_repository_identity<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<Value>>;
    fn refresh_repository_identity<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, ()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFinalizationRefreshInput {
    pub cwd: String,
    pub thread_id: String,
    pub run_id: String,
}

/// `RunFinalizationObserver`; each method does nothing unless it is overridden.
pub trait RunFinalizationObserver: Send + Sync {
    fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn refresh<'a>(
        &'a self,
        _input: &'a RunFinalizationRefreshInput,
    ) -> BoxFuture<'a, Result<(), RunFinalizationRefreshError>> {
        Box::pin(async { Ok(()) })
    }

    /// Local status of the tracked repositories a run checkpointed. Returns before it finishes.
    fn refresh_repositories(&self, _thread_id: &str, _cwds: Vec<String>) {}
}

/// The observer's `defaultValue`.
pub struct DefaultRunFinalizationObserver;

impl RunFinalizationObserver for DefaultRunFinalizationObserver {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` up to where it first waits, as Effect starts a fiber, and hands back the rest.
/// Whatever it calls first is then called before the caller goes on.
fn start(work: impl Future<Output = ()> + Send + 'static) -> Option<BoxFuture<'static, ()>> {
    let mut work: BoxFuture<'static, ()> = Box::pin(work);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    work.as_mut()
        .poll(&mut context)
        .is_pending()
        .then_some(work)
}

/// `FiberSet`: background tasks that end with their owner.
#[derive(Default)]
struct FiberSet(Mutex<JoinSet<()>>);

impl FiberSet {
    fn run(&self, work: impl Future<Output = ()> + Send + 'static) {
        let Some(rest) = start(work) else { return };
        let mut fibers = lock(&self.0);
        while fibers.try_join_next().is_some() {}
        fibers.spawn(rest);
    }
}

struct Fiber(JoinHandle<()>);

impl Drop for Fiber {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `FiberMap`: one background task for each key. A newer one replaces the one still running, and
/// all of them end with their owner.
#[derive(Default)]
struct FiberMap(Mutex<HashMap<String, Fiber>>);

impl FiberMap {
    fn run(&self, key: &str, work: impl Future<Output = ()> + Send + 'static) {
        let rest = start(work);
        let mut fibers = lock(&self.0);
        fibers.retain(|other, Fiber(task)| other != key && !task.is_finished());
        if let Some(rest) = rest {
            fibers.insert(key.to_owned(), Fiber(tokio::spawn(rest)));
        }
    }
}

/// `RunFinalizationService`
pub struct RunFinalizationService {
    checkpoint_capture: Arc<dyn CheckpointCaptureServiceV2Shape>,
    projections: Arc<dyn RunFinalizationProjections>,
    observer: Arc<dyn RunFinalizationObserver>,
    refreshes: FiberSet,
}

pub fn layer(
    checkpoint_capture: Arc<dyn CheckpointCaptureServiceV2Shape>,
    projections: Arc<dyn RunFinalizationProjections>,
    observer: Arc<dyn RunFinalizationObserver>,
) -> RunFinalizationService {
    RunFinalizationService {
        checkpoint_capture,
        projections,
        observer,
        refreshes: FiberSet::default(),
    }
}

impl RunFinalizationService {
    pub async fn finalize(&self, input: &CaptureExecuteInput) -> Result<(), RunFinalizationError> {
        self.checkpoint_capture
            .execute(input)
            .await
            .map_err(|cause| {
                let operation = RunFinalizationOperation::CaptureCheckpoint;
                RunFinalizationError::new(input, operation, Arc::new(cause))
            })?;
        let projection = self
            .projections
            .get_checkpoint_context(&input.thread_id)
            .await
            .map_err(|cause| {
                let operation = RunFinalizationOperation::RefreshWorkspace;
                RunFinalizationError::new(input, operation, Arc::new(cause))
            })?;
        let scopes = &projection.checkpoint_scopes;
        if let Some(scope) = scopes.iter().find(|scope| scope.id == input.scope_id) {
            // The refresh only updates the display, so the thread's next turn must not wait for it.
            // Never replaced by a newer one: back-to-back turns would interrupt each before it
            // publishes.
            let observer = Arc::clone(&self.observer);
            let scope_id = input.scope_id.clone();
            let refresh = RunFinalizationRefreshInput {
                cwd: scope.cwd.clone(),
                thread_id: input.thread_id.clone(),
                run_id: input.run_id.clone(),
            };
            self.refreshes.run(async move {
                if let Err(RunFinalizationRefreshError { cwd, cause }) =
                    observer.refresh(&refresh).await
                {
                    tracing::warn!(
                        thread_id = refresh.thread_id,
                        run_id = refresh.run_id,
                        scope_id,
                        cwd,
                        %cause,
                        "Failed to refresh workspace after checkpoint capture"
                    );
                }
            });
        }
        let repository_scope_ids: HashSet<&str> = (projection.checkpoints.iter())
            .filter(|checkpoint| checkpoint.run_id.as_ref() == Some(&input.run_id))
            .map(|checkpoint| checkpoint.scope_id.as_str())
            .collect();
        let cwds: Vec<String> = (scopes.iter())
            .filter(|scope| scope.repository_path.is_some())
            .filter(|scope| repository_scope_ids.contains(scope.id.as_str()))
            .map(|scope| scope.cwd.clone())
            .collect();
        if !cwds.is_empty() {
            self.observer.refresh_repositories(&input.thread_id, cwds);
        }
        Ok(())
    }
}

struct Observer {
    caches: Arc<dyn RunFinalizationCaches>,
    vcs_status: Arc<dyn RunFinalizationVcsStatus>,
    projections: Arc<dyn RunFinalizationProjections>,
    projects: Arc<dyn RunFinalizationProjects>,
    pull_request_lookups: FiberMap,
    repository_refreshes: FiberMap,
    identity_refreshes: FiberMap,
}

pub fn layer_observer(
    caches: Arc<dyn RunFinalizationCaches>,
    vcs_status: Arc<dyn RunFinalizationVcsStatus>,
    projections: Arc<dyn RunFinalizationProjections>,
    projects: Arc<dyn RunFinalizationProjects>,
) -> impl RunFinalizationObserver {
    Observer {
        caches,
        vcs_status,
        projections,
        projects,
        pull_request_lookups: FiberMap::default(),
        repository_refreshes: FiberMap::default(),
        identity_refreshes: FiberMap::default(),
    }
}

/// A turn can add the first remote (`git remote add`, `gh repo create --push`), which the
/// enrichment and resolver caches would otherwise keep reporting as missing for a minute.
async fn refresh_missing_repository_identity(
    projects: Arc<dyn RunFinalizationProjects>,
    project_id: String,
) {
    let workspace_root = match projects.get_by_id(&project_id).await {
        Ok(Some(workspace_root)) => workspace_root,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(
                project_id,
                detail = %error,
                "failed to refresh repository identity after run completion"
            );
            return;
        }
    };
    let identity = projects.read_repository_identity(&workspace_root).await;
    if identity.is_none() {
        projects.refresh_repository_identity(&workspace_root).await;
    }
}

impl RunFinalizationObserver for Observer {
    fn refresh_after_turn<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, ()> {
        self.caches.refresh_after_turn(project_id)
    }

    /// A project can track dozens of repositories, so the next turn must not wait for them all.
    /// A newer turn's refresh replaces a running one.
    fn refresh_repositories(&self, thread_id: &str, cwds: Vec<String>) {
        let vcs_status = Arc::clone(&self.vcs_status);
        let id = thread_id.to_owned();
        self.repository_refreshes.run(thread_id, async move {
            let (vcs_status, thread_id) = (&vcs_status, &id);
            futures::stream::iter(cwds)
                .for_each_concurrent(REPOSITORY_REFRESH_CONCURRENCY, |cwd| async move {
                    if let Err(error) = vcs_status.refresh_local_status(&cwd).await {
                        tracing::warn!(
                            thread_id,
                            cwd,
                            detail = %error,
                            "failed to refresh repository status after run completion"
                        );
                    }
                })
                .await;
        });
    }

    fn refresh<'a>(
        &'a self,
        input: &'a RunFinalizationRefreshInput,
    ) -> BoxFuture<'a, Result<(), RunFinalizationRefreshError>> {
        let RunFinalizationRefreshInput {
            cwd,
            thread_id,
            run_id,
        } = input;
        let failed = |cause| RunFinalizationRefreshError {
            cwd: cwd.clone(),
            cause,
        };
        Box::pin(async move {
            let refresh_entries = async {
                self.caches.refresh(cwd).await;
                Ok(())
            };
            let refresh_status = self.vcs_status.refresh_local_status(cwd);
            let ((), local) = tokio::try_join!(refresh_entries, refresh_status).map_err(failed)?;
            let thread = self.projections.get_thread_shell(thread_id).await;
            let Some(thread) = thread.map_err(|cause| failed(Arc::new(cause)))? else {
                return Ok(());
            };
            // Forge discovery probes can take seconds; like the PR lookup, the next turn must not
            // wait.
            self.identity_refreshes.run(
                &thread.project_id,
                refresh_missing_repository_identity(
                    Arc::clone(&self.projects),
                    thread.project_id.clone(),
                ),
            );
            let Some(ref_name) = local["refName"].as_str() else {
                return Ok(());
            };
            if local["isDefaultRef"] == true
                || thread.branch.as_deref() != Some(ref_name)
                || thread.active_run_id.is_some_and(|active| active != *run_id)
            {
                return Ok(());
            }
            // The forge CLI can take minutes, so the next turn must not wait for it. A newer
            // turn's lookup replaces a running one instead of queueing behind the cwd's lock.
            let vcs_status = Arc::clone(&self.vcs_status);
            let (thread_id, lookup_cwd) = (thread_id.clone(), cwd.clone());
            self.pull_request_lookups.run(cwd, async move {
                if let Err(error) = vcs_status.refresh_pull_request_status(&lookup_cwd).await {
                    tracing::warn!(
                        thread_id,
                        cwd = lookup_cwd,
                        detail = %error,
                        "failed to refresh pull request status after run completion"
                    );
                }
            });
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "run_finalization_service_tests.rs"]
mod tests;

//! What the settlement service takes from services that ortresd holds or that have no port yet.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::Value;

use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::ProviderSessionClock;
use crate::pull_request_sync_reactor::{
    BackgroundOrchestrator, PullRequestProjections, PullRequestSummaries, RandomUuid,
    ServerActivation, SourceControlDefinitions,
};
use crate::run_execution_service::RunExecutionServerSettings;

/// The parts of `ProjectionStoreV2` that settlement reads.
pub trait SettlementProjections: PullRequestProjections {
    /// `getSettlementCandidates`: encoded `ProjectionSettlementCandidate` rows.
    ///
    /// The service settles what this returns without asking again whether the thread is busy or
    /// waits for the user, so the query must leave out:
    /// - deleted, archived and pinned threads, those with a `settledOverride`, and those with
    ///   `autoSettleDisabledAt`;
    /// - a thread with a run that is `preparing`, `starting`, `running` or `waiting`;
    /// - a thread with a `pending` runtime request, which is an open approval or question;
    /// - a thread with a `waiting` `link_request` item, unless the user wrote after that card;
    /// - a subagent whose parent exists and is neither deleted, archived nor settled.
    ///
    /// `pendingRuntimeRequest`, `activityRunStatus` and `activityRunStartedAt` are therefore always
    /// `null` in a row and say nothing about the thread. `pendingBackgroundTasks` is filled in, and
    /// the service checks it.
    fn get_settlement_candidates<'a>(
        &'a self,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>>;
    /// `getThread`: `None` is a `ProjectionStoreThreadNotFoundError`.
    fn get_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>>;
    /// `getShellSnapshot`: encoded `OrchestrationV2ThreadShellSnapshot` of the threads at the
    /// options' `worktree_path`.
    fn get_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, BoxError>>;
}

/// `ProjectStoreV2`, as far as settlement uses it.
pub trait SettlementProjects: Send + Sync {
    /// `listShells`: encoded `OrchestrationProjectShell`s.
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<Value>, BoxError>>;
    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>>;
}

/// `ServerSettingsService`, as far as settlement uses it.
pub trait SettlementServerSettings: RunExecutionServerSettings {
    /// Subscribes at the call.
    fn subscribe_changes(&self) -> BoxStream<'static, ServerSettings>;
}

/// The options of `GitManager.branchPullRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchPullRequestOptions {
    pub refresh: bool,
    pub fresh_git_state: bool,
    /// `true` when TypeScript leaves it out.
    pub confirm_terminal: bool,
}

/// `GitManager`, as far as settlement uses it.
pub trait SettlementGit: Send + Sync {
    /// Answers an encoded `GitBranchPullRequest`.
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchPullRequestOptions,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>>;
    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;
}

/// `PullRequestMergeEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestMergeEvent {
    pub project_id: String,
    pub repository: String,
    pub number: u64,
    pub merged_at: String,
}

/// `PullRequestService`, as far as settlement uses it.
pub trait SettlementPullRequests: PullRequestSummaries {
    /// Subscribes at the call.
    fn subscribe_merges(&self) -> BoxStream<'static, PullRequestMergeEvent>;
    /// Subscribes at the call.
    fn subscribe_refreshes(&self) -> BoxStream<'static, ()>;
}

/// `TerminalManager`, as far as settlement uses it.
pub trait SettlementTerminals: Send + Sync {
    fn has_active_subprocess<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, bool>;
    fn close_on_settle<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()>;
}

/// `ProjectSetupScriptRunnerInput` of a settle script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleScriptInput {
    pub thread_id: String,
    pub project_id: String,
    pub worktree_path: String,
}

/// `ProjectSetupScriptRunner`, as far as settlement uses it.
pub trait SettleScripts: Send + Sync {
    /// `runForThread({ …, trigger: "settle", observeCompletion: {} })`: the `completion` of a
    /// script that started.
    fn run_for_thread(
        &self,
        input: SettleScriptInput,
    ) -> BoxFuture<'_, Result<Option<BoxFuture<'static, ()>>, BoxError>>;
}

/// `FileSystem.exists`.
pub trait SettlementFiles: Send + Sync {
    fn exists(&self, path: PathBuf) -> BoxFuture<'_, io::Result<bool>>;
}

/// The disk of this machine.
pub struct HostSettlementFiles;

impl SettlementFiles for HostSettlementFiles {
    fn exists(&self, path: PathBuf) -> BoxFuture<'_, io::Result<bool>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || path.try_exists())
                .await
                .map_err(io::Error::other)?
        })
    }
}

/// What `ThreadSettlementServiceV2.make` takes from its context.
#[derive(Clone)]
pub struct ThreadSettlementServices {
    pub orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub projections: Arc<dyn SettlementProjections>,
    pub projects: Arc<dyn SettlementProjects>,
    pub settings: Arc<dyn SettlementServerSettings>,
    pub git: Arc<dyn SettlementGit>,
    pub pull_requests: Arc<dyn SettlementPullRequests>,
    pub terminals: Arc<dyn SettlementTerminals>,
    pub scripts: Arc<dyn SettleScripts>,
    pub files: Arc<dyn SettlementFiles>,
    pub source_control: Arc<dyn SourceControlDefinitions>,
    pub random_uuid: RandomUuid,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub activation: ServerActivation,
}

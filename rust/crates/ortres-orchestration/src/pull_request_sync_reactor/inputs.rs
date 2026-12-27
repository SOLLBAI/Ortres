//! What the sync reactor takes from services that ortresd holds or that have no port yet. The
//! settlement service uses most of it too.
//!
//! Both work in the background: an implementation runs the reads of git and of the hosts as
//! `GitVcsDriver.BackgroundGitWork` and `VcsProcess.Background` do.
//!
//! An error of `PullRequestService` or `GitManager` is its encoded form with its `message`, and
//! `cause` is the encoded error below it.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use serde_json::Value;

use crate::orchestrator::OrchestratorV2;
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::ProviderSessionClock;

/// `ServerActivation`: the wait for this server to become the one in charge, or `None` when it
/// already is.
pub type ServerActivation = Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>;

/// `SecureRandom.uuidV4`.
pub type RandomUuid = Arc<dyn Fn() -> String + Send + Sync>;

/// `OrchestratorV2`, as far as the background services use it.
pub trait BackgroundOrchestrator: Send + Sync {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>>;
    /// `streamDomainEvents`: what is stored after the first poll.
    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>>;
}

impl BackgroundOrchestrator for OrchestratorV2 {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            match OrchestratorV2::dispatch(self, &command).await {
                Ok(_) => Ok(()),
                Err(error) => Err(Arc::new(error) as BoxError),
            }
        })
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>> {
        OrchestratorV2::stream_domain_events(self)
            .map(|event| event.map_err(|error| Arc::new(error) as BoxError))
            .boxed()
    }
}

/// The read of `ProjectionStoreV2` that both services make.
pub trait PullRequestProjections: Send + Sync {
    /// `getThreadsWithPullRequests`: `ProjectionThreadPullRequests` rows.
    fn get_threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>>;
}

/// `ParsedChangeRequestUrl` with the kind of the host that knows the URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChangeRequest {
    pub kind: String,
    pub link: ChangeRequestLink,
    pub repository_url: String,
}

/// A host's `changeRequestCreateCommand`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestCreateCommand {
    pub kind: String,
    /// The pattern as the `regex` crate reads it, with JavaScript's `\s` and `\b`.
    pub pattern: String,
}

/// `sourceControlDefinitions`, whose hosts ortresd defines.
pub trait SourceControlDefinitions: ChangeRequestHosts + Send + Sync {
    /// Of every host that has one, in the order of `definitions`.
    fn change_request_create_commands(&self) -> Vec<ChangeRequestCreateCommand>;
    fn is_change_request_close_command(&self, command: &str) -> bool;
    /// `parseChangeRequestUrl`, with what [`ChangeRequestHosts`] leaves out.
    fn parse_change_request(&self, url: &str) -> Option<ParsedChangeRequest>;
    /// `definition.changeRequestUrl` of `sibling`'s host for another `number` in its repository,
    /// with its `repository_url` as the `webUrl`.
    fn change_request_url(&self, sibling: &ParsedChangeRequest, number: u64) -> Option<String>;
}

/// `PullRequestSummaryOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryOptions {
    pub recover_transient_failure: bool,
    pub bypass_cache: bool,
}

/// `PullRequestService.summary`.
pub trait PullRequestSummaries: Send + Sync {
    /// `reference` has a `projectId`, `repository` and `number`, and may have a `host`.
    fn summary(
        &self,
        reference: Value,
        options: SummaryOptions,
    ) -> BoxFuture<'_, Result<Value, Value>>;
}

/// The other parts of `PullRequestService` that the reactor uses.
pub trait SyncPullRequests: PullRequestSummaries {
    /// `stack(reference, { includeDetails: false })`.
    fn stack(&self, reference: Value) -> BoxFuture<'_, Result<Option<Value>, Value>>;
    /// `invalidate({ reference })`.
    fn invalidate(&self, reference: Value) -> BoxFuture<'_, ()>;
    fn batches_reads(&self, reference: Value) -> BoxFuture<'_, bool>;
    /// `withSharedProjectReads`: runs `sweep`, whose reads share what they learn about a project.
    fn with_shared_project_reads<'a>(&'a self, sweep: BoxFuture<'a, ()>) -> BoxFuture<'a, ()>;
    /// Subscribes at the call. Each item is a `ThreadPullRequestKey`.
    fn subscribe_state_changes(&self) -> BoxStream<'static, Value>;
}

/// `GitManager`, as far as the reactor uses it.
pub trait SyncGit: Send + Sync {
    /// `subscribePullRequestStateChanges`: subscribes at the call. Each item is a
    /// `ThreadPullRequestKey`.
    fn subscribe_pull_request_state_changes(&self) -> BoxStream<'static, Value>;
}

/// What `PullRequestSyncReactor.make` takes from its context.
#[derive(Clone)]
pub struct PullRequestSyncServices {
    pub orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub projections: Arc<dyn PullRequestProjections>,
    pub pull_requests: Arc<dyn SyncPullRequests>,
    pub git: Arc<dyn SyncGit>,
    pub source_control: Arc<dyn SourceControlDefinitions>,
    pub random_uuid: RandomUuid,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub activation: ServerActivation,
}

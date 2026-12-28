//! What Effect does for the background services: causes, bounded loops and parked fibers.

use std::fmt;
use std::panic::AssertUnwindSafe;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, stream};
use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, ThreadPullRequestKeySource, normalize_thread_pull_request_key,
};
use serde_json::Value;

use super::inputs::ServerActivation;
use crate::orchestrator::helpers::text;
use crate::orchestrator::scope::ScopeRef;
use crate::provider_commit_batch::BoxError;

/// A `Cause` that is no interruption.
#[derive(Debug, Clone)]
pub(crate) enum Failure {
    Error(BoxError),
    /// An encoded error of `PullRequestService` or `GitManager`.
    Encoded(Value),
    Defect(String),
}

impl From<BoxError> for Failure {
    fn from(error: BoxError) -> Self {
        Self::Error(error)
    }
}

impl From<Value> for Failure {
    fn from(error: Value) -> Self {
        Self::Encoded(error)
    }
}

impl fmt::Display for Failure {
    /// The error's `message`. The rest of an encoded error can hold what a host answered.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error(error) => write!(f, "{error}"),
            Self::Encoded(error) => {
                let message = text(error, "message").or_else(|| text(error, "_tag"));
                f.write_str(message.unwrap_or("unknown error"))
            }
            Self::Defect(message) => f.write_str(message),
        }
    }
}

/// `Effect.catchCause`: a panic is a failure like any other, so that it ends only `work`.
pub(crate) async fn caught<T>(
    work: impl Future<Output = Result<T, Failure>> + Send,
) -> Result<T, Failure> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(Failure::Defect("the work panicked".to_owned())))
}

/// `Effect.catchCause(logSkipped(message, { threadId }))`.
pub(crate) async fn log_skipped(
    message: &'static str,
    thread_id: Option<&str>,
    work: impl Future<Output = Result<(), Failure>> + Send,
) {
    if let Err(cause) = caught(work).await {
        tracing::warn!(thread_id, %cause, "{message}");
    }
}

/// `Effect.forEach(work, { concurrency })`. The results have the order of `work`.
pub(crate) fn for_each<'a, T: Send + 'a>(
    concurrency: usize,
    work: Vec<BoxFuture<'a, T>>,
) -> BoxFuture<'a, Vec<T>> {
    let mut numbered: Vec<BoxFuture<'a, (usize, T)>> = Vec::with_capacity(work.len());
    for (index, item) in work.into_iter().enumerate() {
        numbered.push(Box::pin(async move { (index, item.await) }));
    }
    stream::iter(numbered)
        .buffer_unordered(concurrency)
        .collect::<Vec<(usize, T)>>()
        .map(|mut results| {
            results.sort_by_key(|(index, _)| *index);
            results.into_iter().map(|(_, result)| result).collect()
        })
        .boxed()
}

/// `forkParked`: forks `work`, which starts once this server is in charge.
pub(crate) fn fork_parked(
    fibers: &ScopeRef,
    activation: &ServerActivation,
    work: impl Future<Output = ()> + Send + 'static,
) {
    let activation = activation.clone();
    fibers.fork(async move {
        if let Some(activated) = activation {
            activated().await;
        }
        work.await;
    });
}

/// `threadPullRequestKeyOf`.
pub(crate) fn thread_pull_request_key_of(
    hosts: &dyn ChangeRequestHosts,
    key: &ThreadPullRequestKeySource,
) -> String {
    let key = normalize_thread_pull_request_key(hosts, key);
    format!("{}/{}#{}", key.host, key.repository, key.number)
}

/// [`thread_pull_request_key_of`] for a stored link or an encoded `ThreadPullRequestKey`.
pub(crate) fn link_key_of(hosts: &dyn ChangeRequestHosts, link: &Value) -> String {
    thread_pull_request_key_of(hosts, &link_key_source(link))
}

/// Neither a link nor a key has an `authority` of its own.
pub(crate) fn link_key_source(link: &Value) -> ThreadPullRequestKeySource {
    ThreadPullRequestKeySource {
        authority: None,
        ..ThreadPullRequestKeySource::from(link)
    }
}

#![allow(dead_code)]

//! The Effect context `PullRequestService.ts` reads: `routingCredential` and
//! `sharedProjectReads`, with the credential a host verified for the running operation.
//!
//! A task local does not reach a spawned task, so work that outlives or is shared between callers
//! goes through [`fork`], which carries the caller's values as an Effect fiber does.

use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::task::JoinHandle;

use super::filter_options_limit::SharedProjectReads;
use super::provider_api::VerifiedCredential;
use crate::forge::source_control_core::server_source_control_rate_limit::{
    interactively, is_interactive,
};
use crate::server_pull_request_provider::provider_diff_file_contents::VerifiedCredentialIdentity;

#[derive(Clone, Default)]
pub struct CallerContext {
    /// `routingCredential`.
    pub routing_credential: Option<VerifiedCredentialIdentity>,
    /// What `withVerifiedCredential` provides to the operation it runs.
    pub verified_credential: Option<Arc<VerifiedCredential>>,
    pub shared_project_reads: Option<Arc<SharedProjectReads>>,
}

tokio::task_local! {
    static CALLER: CallerContext;
}

pub fn caller() -> CallerContext {
    CALLER.try_with(CallerContext::clone).unwrap_or_default()
}

pub async fn with_caller<F: Future>(context: CallerContext, work: F) -> F::Output {
    CALLER.scope(context, work).await
}

/// The credential the running operation is pinned to. A host adapter reads it in
/// `PullRequestProviderApi::call`.
pub fn verified_credential() -> Option<Arc<VerifiedCredential>> {
    caller().verified_credential
}

fn in_current_context<F>(work: F) -> impl Future<Output = F::Output> + Send + 'static
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let context = caller();
    let interactive = is_interactive();
    async move {
        let work = with_caller(context, work);
        if interactive {
            interactively(work).await
        } else {
            work.await
        }
    }
}

/// Starts `work` in a task of its own, with the caller's context.
pub fn fork<F>(work: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(in_current_context(work))
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `work` as a future any caller may poll: it starts on the first poll, keeps the context of the
/// caller that made it, and stops when dropped. `None` when `work` panicked.
pub fn child<F>(work: F) -> BoxFuture<'static, Option<F::Output>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let work = in_current_context(work);
    Box::pin(async move {
        let mut task = AbortOnDrop(tokio::spawn(work));
        (&mut task.0).await.ok()
    })
}

struct Finalizer(Option<BoxFuture<'static, ()>>);

impl Drop for Finalizer {
    fn drop(&mut self) {
        if let Some(finalizer) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(finalizer);
        }
    }
}

/// `Effect.ensuring`: `finalizer` runs after `work`, also when the caller gives up on it.
pub async fn ensuring<F: Future>(
    work: F,
    finalizer: impl Future<Output = ()> + Send + 'static,
) -> F::Output {
    let mut held = Finalizer(Some(Box::pin(in_current_context(finalizer))));
    let output = work.await;
    if let Some(finalizer) = held.0.as_mut() {
        finalizer.await;
    }
    held.0 = None;
    output
}

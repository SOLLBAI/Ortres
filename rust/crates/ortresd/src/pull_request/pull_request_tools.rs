//! What the pull request tools and `PullRequestWatchService` ask of the pull request services
//! of this process, and how a call of theirs ends without a result.

use futures::future::BoxFuture;
use serde_json::Value;

use super::pull_request_service::live::background::message_of;

/// Why a service did not answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// Only Node can answer. Nothing was asked of a host that changes anything.
    Node,
    /// The error the service failed with, encoded.
    Failed(Value),
    Defect,
}

/// Why a tool's call ends without a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    DeferredTool,
    /// A declared failure's message.
    Error(String),
    Defect,
}

/// The `message` getter of a service's error.
pub fn error_message(error: &Value) -> String {
    error["message"]
        .as_str()
        .map_or_else(|| message_of(error), str::to_owned)
}

impl From<Refusal> for Stop {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Node => Self::DeferredTool,
            Refusal::Failed(error) => Self::Error(error_message(&error)),
            Refusal::Defect => Self::Defect,
        }
    }
}

pub type Asked<'a, T> = BoxFuture<'a, Result<T, Refusal>>;

pub trait PullRequestTools: Send + Sync {
    /// `PullRequestService.addressedProject`.
    fn addressed_project<'a>(&'a self, project_id: &'a str) -> Asked<'a, Option<Value>>;

    /// `ProjectService.listShells`, with each repository identity.
    fn project_shells(&self) -> Asked<'_, Vec<Value>>;

    /// The method of `PullRequestService` that `pullRequests.<method>` names, as that method
    /// runs it: what Node holds is forgotten first, and Node is told of a write.
    fn call(&self, method: &'static str, input: Value) -> Asked<'_, Value>;

    /// `summary` past the cache, failing rather than answering with what it held.
    fn fresh_summary(&self, input: Value) -> Asked<'_, Value>;

    /// `stack` past the cache.
    fn fresh_stack(&self, input: Value) -> Asked<'_, Value>;

    fn diff(&self, input: Value) -> Asked<'_, Value>;

    fn check_logs(&self, input: Value) -> Asked<'_, Vec<Value>>;

    fn rerun_checks(&self, input: Value) -> Asked<'_, Vec<Value>>;

    /// Whether the review guides are this process's. Asked before a tool starts any run.
    fn guides_ready(&self) -> Asked<'_, ()>;

    /// `PullRequestReviewGuideService.get`.
    fn read_guide(&self, reference: Value) -> Asked<'_, Value>;

    /// `PullRequestReviewGuideService.generate`.
    fn generate_guide(&self, reference: Value) -> Asked<'_, Value>;
}

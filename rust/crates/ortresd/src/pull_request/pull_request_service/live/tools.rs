//! `PullRequestService` and `PullRequestReviewGuideService` as the pull request tools ask them.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::PullRequestLive;
use super::guides::REVIEW_GUIDES;
use crate::methods::is_hand_back;
use crate::pull_request::pull_request_service::live_listings;
use crate::pull_request::pull_request_service::live_writes;
use crate::pull_request::pull_request_service::refresh_after_turn::{StackOptions, SummaryOptions};
use crate::pull_request::pull_request_tools::{Asked, PullRequestTools, Refusal};

impl PullRequestLive {
    /// The canonical reference of a pull request ortresd reads itself, with nothing old of it
    /// left; asked before anything is done, so that Node can answer instead.
    async fn held_for_tools(&self, input: &Value) -> Result<Value, Refusal> {
        let services = &self.services;
        services.require_settings().map_err(|_| Refusal::Node)?;
        let service = &self.rpc.pull_requests;
        let project = service.require_project(input).await;
        let project = project.map_err(|_| Refusal::Node)?;
        if project.kind != "github" {
            return Err(Refusal::Node);
        }
        let reference = live_listings::reference_in(&project, &input["number"]);
        let caught_up = self.catch_up(&reference).await;
        caught_up.map_err(|_| Refusal::Node)?;
        Ok(reference)
    }
}

fn refusal_of(failure: Failure) -> Refusal {
    if is_hand_back(&failure) {
        return Refusal::Node;
    }
    match failure {
        Failure::Fail(error) => Refusal::Failed(error),
        Failure::Die(defect) => {
            tracing::error!(%defect, "a pull request tool's call ended without an answer");
            Refusal::Defect
        }
    }
}

impl PullRequestTools for Arc<PullRequestLive> {
    fn addressed_project<'a>(&'a self, project_id: &'a str) -> Asked<'a, Option<Value>> {
        async move {
            let services = &self.services;
            services.require_settings().map_err(|_| Refusal::Node)?;
            let service = &self.rpc.pull_requests;
            let project = service.addressed_project(project_id).await;
            project.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn project_shells(&self) -> Asked<'_, Vec<Value>> {
        async move {
            let services = &self.services;
            services.require_settings().map_err(|_| Refusal::Node)?;
            let projects = self.rpc.pull_requests.project_shells().await;
            projects.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn call(&self, method: &'static str, input: Value) -> Asked<'_, Value> {
        async move {
            let answered = Box::pin(Arc::clone(self).call(method, input)).await;
            answered.map_err(refusal_of)
        }
        .boxed()
    }

    fn fresh_summary(&self, input: Value) -> Asked<'_, Value> {
        async move {
            self.held_for_tools(&input).await?;
            let options = SummaryOptions {
                recover_transient_failure: false,
                bypass_cache: true,
            };
            let summary = self.rpc.pull_requests.summary(&input, options).await;
            summary.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn fresh_stack(&self, input: Value) -> Asked<'_, Value> {
        async move {
            self.held_for_tools(&input).await?;
            let options = StackOptions {
                bypass_cache: true,
                ..StackOptions::default()
            };
            let stack = self.rpc.pull_requests.stack(&input, options).await;
            stack.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn diff(&self, input: Value) -> Asked<'_, Value> {
        async move {
            self.held_for_tools(&input).await?;
            let diff = self.rpc.pull_requests.diff(&input).await;
            diff.map(Arc::unwrap_or_clone).map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn check_logs(&self, input: Value) -> Asked<'_, Vec<Value>> {
        async move {
            self.held_for_tools(&input).await?;
            let logs = self.rpc.pull_requests.check_logs(&input).await;
            logs.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn rerun_checks(&self, input: Value) -> Asked<'_, Vec<Value>> {
        async move {
            let mut reference = self.held_for_tools(&input).await?;
            let live = Arc::clone(self);
            // A client that goes away must not leave the rerun unreported.
            let rerun = tokio::spawn(async move {
                let answer = live.rpc.pull_requests.rerun_checks(&input).await;
                reference["succeeded"] = json!(answer.is_ok());
                let report = ("pullRequestWritten", reference);
                live_writes::tell(&live.node, live.refreshes, report).await;
                answer
            });
            let rerun = rerun.await.map_err(|error| {
                tracing::error!(%error, "a rerun of checks ended without an answer");
                Refusal::Defect
            })?;
            rerun.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn guides_ready(&self) -> Asked<'_, ()> {
        async move {
            let guides = REVIEW_GUIDES.for_tools().ok_or(Refusal::Node)?;
            guides.owned().await.map_err(|_| Refusal::Node)
        }
        .boxed()
    }

    fn read_guide(&self, reference: Value) -> Asked<'_, Value> {
        async move {
            let guides = REVIEW_GUIDES.for_tools().ok_or(Refusal::Node)?;
            let answer = Box::pin(guides.for_tool("pullRequests.reviewGuide", &reference)).await;
            answer.map_err(Refusal::Failed)
        }
        .boxed()
    }

    fn generate_guide(&self, reference: Value) -> Asked<'_, Value> {
        async move {
            let guides = REVIEW_GUIDES.for_tools().ok_or(Refusal::Node)?;
            let method = "pullRequests.generateReviewGuide";
            let answer = Box::pin(guides.for_tool(method, &reference)).await;
            answer.map_err(Refusal::Failed)
        }
        .boxed()
    }
}

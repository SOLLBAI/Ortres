//! The Bitbucket provider as the service calls it: the wire JSON of
//! `packages/source-control-bitbucket/src/server/BitbucketPullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use serde_json::Value;

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::ProviderCall;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_provider::{
    self as bitbucket, BitbucketPullRequestProvider, ListChangeRequestsInput,
};
use crate::forge::source_control_bitbucket::shared_definition::KIND;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::UnavailableRequirement;

type Answer = Result<Value, PullRequestProviderError>;

pub struct BitbucketApi {
    provider: Arc<BitbucketPullRequestProvider>,
    capabilities: Value,
}

impl BitbucketApi {
    pub fn new(provider: Arc<BitbucketPullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(bitbucket::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

async fn answer(provider: Arc<BitbucketPullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    match call.method {
        M::GetViewer => provider.get_viewer().await.map(Value::String),
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: call.text("state").to_owned(),
                viewer: call.text("viewer").to_owned(),
                limit: call.required("limit")?,
                query: call.optional_text("query").map(str::to_owned),
                cursor: call.given("cursor")?,
                filters: call.given("filters")?,
            };
            call.answer(provider.list_change_requests(&request).await?)
        }
        M::GetChangeRequest => call.answer(provider.get_change_request(at, number).await?),
        M::GetChangeRequestPreview => {
            call.answer(provider.get_change_request_preview(at, number).await?)
        }
        M::GetChangeRequestChecks => {
            call.answer(provider.get_change_request_checks(at, number).await?)
        }
        M::GetCheckLogs => {
            let checks: Vec<crate::server_pull_request_provider::ProviderCheckReference> =
                call.required("checks")?;
            let tail_lines: usize = call.required("tailLines")?;
            call.answer(provider.get_check_logs(at, &checks, tail_lines).await?)
        }
        M::GetChangeRequestActivity => {
            call.answer(provider.get_change_request_activity(at, number).await?)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions(at).await?),
        M::GetDiff => {
            let commit = call.optional_text("commit");
            call.answer(provider.get_diff(at, number, commit).await?)
        }
        M::GetFileRevisions => {
            let paths: Vec<String> = call.required("paths")?;
            call.answer(provider.get_file_revisions(at, number, &paths).await?)
        }
        M::ListReviewerCandidates => {
            call.answer(provider.list_reviewer_candidates(at, number).await?)
        }
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &BitbucketPullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), call.number(), call.text("body"));
    let written = match call.method {
        M::RerunChecks => {
            let checks: Vec<crate::server_pull_request_provider::ProviderCheckReference> =
                call.required("checks")?;
            return call.answer(provider.rerun_checks(at, &checks).await?);
        }
        M::RunAction => {
            let (action, method) = (call.required("action")?, call.given("mergeMethod")?);
            return call.answer(provider.run_action(at, number, action, method).await?);
        }
        M::UpdateChangeRequest => {
            let (title, body) = (call.optional_text("title"), call.optional_text("body"));
            provider
                .update_change_request(at, number, title, body)
                .await
        }
        M::Comment => provider.comment(at, number, body).await,
        M::UpdateComment => {
            let comment = call.text("commentId");
            provider.update_comment(at, number, comment, body).await
        }
        M::SubmitReview => {
            let (verdict, comments) = (call.required("verdict")?, call.required("comments")?);
            provider
                .submit_review(at, number, verdict, body, comments)
                .await
        }
        M::ReplyToThread => {
            let thread = call.text("threadId");
            provider.reply_to_thread(at, number, thread, body).await
        }
        M::SetReaction => provider.set_reaction(),
        M::SetThreadResolution => {
            let (thread, resolved) = (call.text("threadId"), call.is_set("resolved"));
            provider
                .set_thread_resolution(at, number, thread, resolved)
                .await
        }
        M::SetReviewerRequest => {
            let (reviewers, requested) = (call.reviewer_ids(), call.is_set("requested"));
            provider
                .set_reviewer_request(at, number, reviewers, requested)
                .await
        }
        _ => Err(call.not_offered()),
    };
    written.map(|()| Value::Null)
}

impl PullRequestProviderApi for BitbucketApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(bitbucket::unavailable_requirement())
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        true
    }

    fn serves_host(&self, host: &str) -> bool {
        self.provider.serves_host(host)
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        use ProviderMethod as M;
        !matches!(
            method,
            M::GetRoutingIdentity
                | M::ListChangeRequestsAcross
                | M::ListChangeRequestStats
                | M::GetChangeRequestSummary
                | M::GetChangeRequestStack
                | M::GetChangeRequestWatchFingerprint
                | M::GetReviewThreadComments
                | M::GetDiffFilePaths
                | M::GetDiffFileContents
                | M::GetFilesViewed
                | M::GetFileStats
                | M::SetFilesViewed
                | M::ListLabelCandidates
                | M::SetLabels
                | M::ListRepositoryLabels
                | M::SearchRepositoryAuthors
                | M::SearchRepositoryReferences
        )
    }

    fn call(&self, method: ProviderMethod, input: Value) -> ProviderAnswer {
        let call = ProviderCall {
            kind: KIND,
            method,
            input,
        };
        Box::pin(answer(Arc::clone(&self.provider), call))
    }
}

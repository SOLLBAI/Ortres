//! The TanStack Source provider as the service calls it: the wire JSON of
//! `packages/source-control-tanstack-source/src/server/TanStackSourcePullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use futures::stream::BoxStream;
use serde_json::Value;

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_pull_request_provider::{
    self as tanstack_source, TanStackSourcePullRequestProvider,
};
use crate::forge::source_control_tanstack_source::shared_definition::KIND;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestListFilters, PullRequestReviewCommentDraft, UnavailableRequirement,
};
use crate::server_pull_request_provider::{
    ProviderCheckReference, ProviderListCursor, PullRequestProviderError,
};

type Answer = Result<Value, PullRequestProviderError>;

pub struct TanStackSourceApi {
    provider: Arc<TanStackSourcePullRequestProvider>,
    capabilities: Value,
}

impl TanStackSourceApi {
    pub fn new(provider: Arc<TanStackSourcePullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(tanstack_source::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

async fn answer(provider: Arc<TanStackSourcePullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    let commit = call.optional_text("commit");
    match call.method {
        M::GetViewer => {
            let viewer = provider.get_viewer(call.optional_text("host")).await;
            viewer.map(Value::String)
        }
        M::ListChangeRequests => {
            let cursor: Option<ProviderListCursor> = call.given("cursor")?;
            let filters: Option<PullRequestListFilters> = call.given("filters")?;
            let listed = provider
                .list_change_requests(
                    at,
                    call.text("state"),
                    call.required("involvement")?,
                    call.text("viewer"),
                    call.required("limit")?,
                    call.optional_text("query"),
                    cursor.as_ref(),
                    filters.as_ref(),
                )
                .await?;
            let mut page = call.answer(listed)?;
            each(&mut page, "items", |item| with_nulls(item, &["mergedAt"]));
            Ok(page)
        }
        M::GetChangeRequest => {
            let mut detail = call.answer(provider.get_change_request(at, number).await?)?;
            with_nulls(
                &mut detail,
                &["headRepositoryNameWithOwner", "mergeCommitSha", "mergedBy"],
            );
            Ok(detail)
        }
        M::GetChangeRequestSummary => {
            let read = provider.get_change_request_summary(at, number).await?;
            let mut summary = call.answer(read)?;
            with_nulls(&mut summary, &["mergedAt"]);
            Ok(summary)
        }
        M::GetChangeRequestChecks => {
            call.answer(provider.get_change_request_checks(at, number).await?)
        }
        M::GetChangeRequestStack => {
            call.answer(provider.get_change_request_stack(at, number).await?)
        }
        M::GetChangeRequestActivity => {
            call.answer(provider.get_change_request_activity(at, number).await?)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions(at, number).await?),
        M::GetDiff => {
            let path = call.optional_text("path");
            call.answer(provider.get_diff(at, number, commit, path).await?)
        }
        M::GetDiffFilePaths => call.answer(provider.get_diff_file_paths(at, number, commit).await?),
        M::GetFileStats => call.answer(provider.get_file_stats(at, number).await?),
        M::GetDiffFileContents => {
            let contents = provider
                .get_diff_file_contents(
                    at,
                    number,
                    commit,
                    call.text("changeType"),
                    call.text("oldPath"),
                    call.text("newPath"),
                )
                .await?;
            call.answer(contents)
        }
        M::GetCheckLogs => {
            let checks: Vec<ProviderCheckReference> = call.required("checks")?;
            let lines = call.required("tailLines")?;
            call.answer(provider.get_check_logs(at, &checks, lines).await?)
        }
        M::ListReviewerCandidates => call.answer(provider.list_reviewer_candidates()),
        M::ListLabelCandidates => {
            let mut found = call.answer(provider.list_label_candidates(at, number).await?)?;
            each(&mut found, "candidates", |label| {
                with_nulls(label, &["description"]);
            });
            Ok(found)
        }
        M::ListRepositoryLabels => call.answer(provider.list_repository_labels(at).await?),
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &TanStackSourcePullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), call.number(), call.text("body"));
    let written = match call.method {
        M::RunAction => {
            provider
                .run_action(
                    at,
                    number,
                    call.required("action")?,
                    call.optional_text("expectedHeadSha"),
                    call.given("mergeMethod")?,
                    call.given("updateMethod")?,
                )
                .await
        }
        M::RerunChecks => {
            let checks: Vec<ProviderCheckReference> = call.required("checks")?;
            return call.answer(provider.rerun_checks(at, &checks).await?);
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
            provider.update_comment(at, comment, body).await
        }
        M::SubmitReview => {
            let verdict = call.required("verdict")?;
            let comments: Vec<PullRequestReviewCommentDraft> = call.required("comments")?;
            provider
                .submit_review(at, number, verdict, body, &comments)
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
                .set_reviewer_request(at, number, &reviewers, requested)
                .await
        }
        M::SetLabels => {
            let labels: Vec<String> = call.required("labels")?;
            provider
                .set_labels(at, number, &labels, call.is_set("applied"))
                .await
        }
        _ => Err(call.not_offered()),
    };
    written.map(|()| Value::Null)
}

impl PullRequestProviderApi for TanStackSourceApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(UnavailableRequirement {
            missing: Some(tanstack_source::UNAVAILABLE_MISSING.to_owned()),
            unauthenticated: Some(tanstack_source::UNAVAILABLE_UNAUTHENTICATED.to_owned()),
        })
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        tanstack_source::READS_PUBLIC_HOST_WITHOUT_CHECKOUT
    }

    fn serves_host(&self, host: &str) -> bool {
        tanstack_source::serves_host(host)
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        use ProviderMethod as M;
        !matches!(
            method,
            M::GetRoutingIdentity
                | M::ListChangeRequestsAcross
                | M::ListChangeRequestStats
                | M::GetChangeRequestPreview
                | M::GetChangeRequestWatchFingerprint
                | M::GetReviewThreadComments
                | M::GetFilesViewed
                | M::SetFilesViewed
                | M::GetFileRevisions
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

    fn change_request_events(&self, input: Value) -> Option<BoxStream<'static, ()>> {
        let number = input["number"].as_u64()?;
        let call = ProviderCall {
            kind: KIND,
            method: ProviderMethod::GetChangeRequest,
            input,
        };
        Some(
            self.provider
                .change_request_events(&call.repository(), number),
        )
    }
}

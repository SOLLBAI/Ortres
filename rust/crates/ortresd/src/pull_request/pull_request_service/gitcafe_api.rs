//! The GitCafe provider as the service calls it: the wire JSON of
//! `packages/source-control-gitcafe/src/server/GitCafePullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use serde_json::Value;

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_gitcafe::server_git_cafe_pull_request_provider::limit::{
    DiffFileInput, ListChangeRequestsInput, SubmitReviewInput,
};
use crate::forge::source_control_gitcafe::server_git_cafe_pull_request_provider::read_comments::RunActionInput;
use crate::forge::source_control_gitcafe::server_git_cafe_pull_request_provider::{
    self as gitcafe, GitCafePullRequestProvider,
};
use crate::forge::source_control_gitcafe::shared_definition::KIND;
use crate::server_pull_request_provider::{ProviderCheckReference, PullRequestProviderError};

type Answer = Result<Value, PullRequestProviderError>;

const TIMES: &[&str] = &["closedAt", "mergedAt"];

pub struct GitCafeApi {
    provider: Arc<GitCafePullRequestProvider>,
    capabilities: Value,
}

impl GitCafeApi {
    pub fn new(provider: Arc<GitCafePullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(gitcafe::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

async fn answer(provider: Arc<GitCafePullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    let (cursor, commit) = (call.optional_text("cursor"), call.optional_text("commit"));
    match call.method {
        M::GetViewer => {
            let viewer = provider.get_viewer(call.optional_text("host")).await;
            viewer.map(Value::String)
        }
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: call.text("state").to_owned(),
                involvement: call.given("involvement")?,
                viewer: call.text("viewer").to_owned(),
                limit: call.required("limit")?,
                query: call.optional_text("query").map(str::to_owned),
                cursor: call.given("cursor")?,
                filters: call.given("filters")?,
            };
            call.answer(provider.list_change_requests(&request).await?)
        }
        M::GetChangeRequest => {
            let mut detail = call.answer(provider.get_change_request(at, number).await?)?;
            with_nulls(&mut detail, &["headSha", "mergeCommitSha"]);
            Ok(detail)
        }
        M::GetChangeRequestSummary => {
            let read = provider.get_change_request_summary(at, number).await?;
            let mut summary = call.answer(read)?;
            with_nulls(&mut summary, TIMES);
            Ok(summary)
        }
        M::GetChangeRequestPreview => {
            call.answer(provider.get_change_request_preview(at, number).await?)
        }
        M::GetChangeRequestStack => {
            call.answer(provider.get_change_request_stack(at, number).await?)
        }
        M::GetChangeRequestActivity => {
            call.answer(provider.get_change_request_activity(at, number).await?)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions(at, number).await?),
        M::GetDiff => call.answer(provider.get_diff(at, number, cursor, commit).await?),
        M::GetDiffFilePaths => {
            let paths = provider.get_diff_file_paths(at, number, cursor, commit);
            call.answer(paths.await?)
        }
        M::GetDiffFileContents => {
            let file = DiffFileInput {
                commit,
                change_type: call.text("changeType"),
                old_path: call.text("oldPath"),
                new_path: call.text("newPath"),
            };
            call.answer(provider.get_diff_file_contents(at, number, file).await?)
        }
        M::GetCheckLogs => {
            let checks: Vec<ProviderCheckReference> = call.required("checks")?;
            let lines = call.required("tailLines")?;
            call.answer(provider.get_check_logs(at, &checks, lines).await?)
        }
        M::ListReviewerCandidates => {
            call.answer(provider.list_reviewer_candidates(at, number).await?)
        }
        M::ListLabelCandidates => {
            let mut found = call.answer(provider.list_label_candidates(at, number).await?)?;
            each(&mut found, "candidates", |label| {
                with_nulls(label, &["description"]);
            });
            Ok(found)
        }
        M::ListRepositoryLabels => call.answer(provider.list_repository_labels(at).await?),
        M::SearchRepositoryAuthors => {
            let query = call.optional_text("query");
            call.answer(provider.search_repository_authors(at, query).await?)
        }
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &GitCafePullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), call.number(), call.text("body"));
    let head = || call.optional_text("expectedHeadSha").map(str::to_owned);
    let written = match call.method {
        M::RunAction => {
            let request = RunActionInput {
                repository: at.clone(),
                number,
                action: call.required("action")?,
                stack_number: call.given("stackNumber")?,
                expected_stack_heads: call.given("expectedStackHeads")?,
                expected_head_sha: head(),
                merge_method: call.given("mergeMethod")?,
            };
            let mut summary = call.answer(provider.run_action(&request).await?)?;
            with_nulls(&mut summary, TIMES);
            return Ok(summary);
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
            provider.update_comment(at, number, comment, body).await
        }
        M::SubmitReview => {
            let review = SubmitReviewInput {
                repository: at.clone(),
                number,
                verdict: call.required("verdict")?,
                body: body.to_owned(),
                comments: call.required("comments")?,
                expected_head_sha: head(),
            };
            provider.submit_review(&review).await
        }
        M::ReplyToThread => {
            let thread = call.text("threadId");
            provider.reply_to_thread(at, number, thread, body).await
        }
        M::SetReaction => {
            let (subject, content) = (call.optional_text("subjectId"), call.required("content")?);
            provider
                .set_reaction(at, number, subject, content, call.is_set("reacted"))
                .await
        }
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

impl PullRequestProviderApi for GitCafeApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        use ProviderMethod as M;
        !matches!(
            method,
            M::GetRoutingIdentity
                | M::ListChangeRequestsAcross
                | M::ListChangeRequestStats
                | M::GetChangeRequestChecks
                | M::GetChangeRequestWatchFingerprint
                | M::GetReviewThreadComments
                | M::GetFilesViewed
                | M::GetFileStats
                | M::SetFilesViewed
                | M::GetFileRevisions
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

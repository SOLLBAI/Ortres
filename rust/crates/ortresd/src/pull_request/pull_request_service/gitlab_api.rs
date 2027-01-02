//! The GitLab provider as the service calls it: the wire JSON of
//! `packages/source-control-gitlab/src/server/GitLabPullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_gitlab::server_git_lab_pull_request_provider::{
    self as gitlab, GitLabPullRequestProvider, ListChangeRequestsInput,
};
use crate::forge::source_control_gitlab::shared_definition::KIND;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestReviewCommentDraft, UnavailableRequirement,
};
use crate::server_pull_request_provider::{ProviderRepositoryNumber, PullRequestProviderError};

type Answer = Result<Value, PullRequestProviderError>;

pub struct GitLabApi {
    provider: Arc<GitLabPullRequestProvider>,
    capabilities: Value,
}

impl GitLabApi {
    pub fn new(provider: Arc<GitLabPullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(gitlab::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

async fn answer(provider: Arc<GitLabPullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    let query = call.optional_text("query");
    match call.method {
        M::GetViewer => provider
            .get_viewer(&at.cwd, call.optional_text("host"))
            .await
            .map(Value::String),
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: call.text("state").to_owned(),
                involvement: call.required("involvement")?,
                viewer: call.text("viewer").to_owned(),
                limit: call.required("limit")?,
                query: query.map(str::to_owned),
                cursor: call.given("cursor")?,
                filters: call.given("filters")?,
            };
            provider.list_change_requests_json(&request).await
        }
        M::ListChangeRequestStats => {
            let wanted: Vec<ProviderRepositoryNumber> = call.required("changeRequests")?;
            let wanted: Vec<(String, i64)> = wanted
                .into_iter()
                .map(|wanted| (wanted.repository, wanted.number))
                .collect();
            let stats = provider
                .list_change_request_stats(&at.cwd, &at.host, &wanted)
                .await?;
            call.answer(stats)
        }
        M::GetChangeRequest => provider.get_change_request_json(at, number).await,
        M::GetChangeRequestSummary => provider.get_change_request_summary_json(at, number).await,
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
        M::GetChangeRequestWatchFingerprint => {
            let read = provider
                .get_change_request_watch_fingerprint(at, number)
                .await?;
            call.answer(read)
        }
        M::GetChangeRequestActivity => {
            call.answer(provider.get_change_request_activity(at, number).await?)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions(at, number).await?),
        M::GetDiff => {
            let slice = provider
                .get_diff(
                    at,
                    number,
                    call.optional_text("cursor"),
                    call.optional_text("commit"),
                    call.optional_text("path"),
                )
                .await?;
            call.answer(slice)
        }
        M::GetDiffFileContents => {
            let contents = provider
                .get_diff_file_contents(
                    at,
                    number,
                    call.optional_text("commit"),
                    call.text("changeType"),
                    call.text("oldPath"),
                    call.text("newPath"),
                )
                .await?;
            call.answer(contents)
        }
        M::GetFileStats => call.answer(provider.get_file_stats(at, number).await?),
        M::GetFileRevisions => {
            let paths: Vec<String> = call.required("paths")?;
            call.answer(provider.get_file_revisions(at, number, &paths).await?)
        }
        M::ListReviewerCandidates => {
            let candidates = provider.list_reviewer_candidates(at, number, query).await?;
            call.answer(candidates)
        }
        M::ListLabelCandidates => {
            let mut found = call.answer(provider.list_label_candidates(at, number).await?)?;
            each(&mut found, "candidates", |label| {
                with_nulls(label, &["description"]);
            });
            Ok(found)
        }
        M::ListRepositoryLabels => call.answer(provider.list_repository_labels(at, query).await?),
        M::SearchRepositoryAuthors => {
            call.answer(provider.search_repository_authors(at, query).await?)
        }
        M::SearchRepositoryReferences => {
            let found = provider
                .search_repository_references(at, query, call.given("sigil")?)
                .await?;
            call.answer(found)
        }
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &GitLabPullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), call.number(), call.text("body"));
    let written = match call.method {
        M::RerunChecks => {
            let checks: Vec<crate::server_pull_request_provider::ProviderCheckReference> =
                call.required("checks")?;
            return call.answer(provider.rerun_checks(at, &checks).await?);
        }
        M::RunAction => {
            return provider
                .run_action_json(
                    at,
                    number,
                    call.required("action")?,
                    call.given("mergeMethod")?,
                    call.is_set("removeAgentCreditsOnMerge"),
                    call.optional_text("expectedHeadSha"),
                )
                .await;
        }
        M::UpdateChangeRequest => {
            provider
                .update_change_request(
                    at,
                    number,
                    call.input["maintainerCanModify"].as_bool(),
                    call.optional_text("title"),
                    call.optional_text("body"),
                )
                .await
        }
        M::Comment => provider.comment(at, number, body).await,
        M::UpdateComment => {
            let comment = call.text("commentId");
            provider.update_comment(at, number, comment, body).await
        }
        M::SubmitReview => {
            let comments: Vec<PullRequestReviewCommentDraft> = call.required("comments")?;
            provider
                .submit_review(
                    at,
                    number,
                    call.required("verdict")?,
                    body,
                    &comments,
                    call.optional_text("expectedHeadSha"),
                )
                .await
        }
        M::ReplyToThread => {
            let thread = call.text("threadId");
            provider.reply_to_thread(at, number, thread, body).await
        }
        M::SetReaction => {
            provider
                .set_reaction(
                    at,
                    number,
                    call.optional_text("subjectId"),
                    call.required("content")?,
                    call.is_set("reacted"),
                )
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

impl PullRequestProviderApi for GitLabApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn rewrites_merge_messages(&self) -> bool {
        true
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(gitlab::unavailable_requirement())
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        use ProviderMethod as M;
        !matches!(
            method,
            M::GetRoutingIdentity
                | M::ListChangeRequestsAcross
                | M::GetChangeRequestStack
                | M::GetReviewThreadComments
                | M::GetDiffFilePaths
                | M::GetFilesViewed
                | M::SetFilesViewed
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

    fn forget_change_request_reads(&self, scope: Option<Value>) -> BoxFuture<'static, ()> {
        let scope = scope.unwrap_or_else(|| json!({}));
        self.provider
            .forget_change_request_reads(scope["repository"].as_str(), scope["number"].as_i64());
        Box::pin(std::future::ready(()))
    }
}

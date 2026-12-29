//! The Cursor Origin provider as the service calls it: the wire JSON of
//! `packages/source-control-cursor-origin/src/server/OriginPullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use serde_json::Value;

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_cursor_origin::server_origin_pull_request_provider::{
    self as cursor_origin, OriginPullRequestProvider,
};
use crate::forge::source_control_cursor_origin::shared_definition::KIND;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestListFilters, PullRequestReviewCommentDraft,
};
use crate::server_pull_request_provider::{ProviderListCursor, PullRequestProviderError};
use crate::server_source_control_host::SourceControlHost;

type Answer = Result<Value, PullRequestProviderError>;

const TIMES: &[&str] = &["closedAt", "mergedAt"];

pub struct CursorOriginApi {
    provider: Arc<OriginPullRequestProvider>,
    host: Arc<dyn SourceControlHost>,
    capabilities: Value,
}

impl CursorOriginApi {
    pub fn new(
        provider: Arc<OriginPullRequestProvider>,
        host: Arc<dyn SourceControlHost>,
    ) -> Result<Self, String> {
        Ok(Self {
            provider,
            host,
            capabilities: serde_json::to_value(cursor_origin::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

fn with_label_nulls(value: &mut Value) {
    each(value, "labels", |label| with_nulls(label, &["description"]));
}

async fn answer(
    provider: Arc<OriginPullRequestProvider>,
    host: Arc<dyn SourceControlHost>,
    call: ProviderCall,
) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    match call.method {
        M::GetViewer => provider.get_viewer(&at.cwd, host).await.map(Value::String),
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
            each(&mut page, "items", |item| {
                with_nulls(item, TIMES);
                with_label_nulls(item);
            });
            Ok(page)
        }
        M::GetChangeRequest => {
            let mut detail = call.answer(provider.get_change_request(at, number).await?)?;
            with_nulls(&mut detail, &["checksState", "headSha"]);
            with_label_nulls(&mut detail);
            Ok(detail)
        }
        M::GetChangeRequestSummary => {
            let read = provider.get_change_request_summary(at, number).await?;
            let mut summary = call.answer(read)?;
            with_nulls(&mut summary, TIMES);
            Ok(summary)
        }
        M::GetChangeRequestChecks => {
            call.answer(provider.get_change_request_checks(at, number).await?)
        }
        M::GetChangeRequestActivity => {
            let read = provider.get_change_request_activity(at, number).await?;
            let mut activity = call.answer(read)?;
            each(&mut activity, "reviewThreads", |thread| {
                each(thread, "comments", |comment| {
                    with_nulls(comment, &["editedAt"]);
                });
            });
            Ok(activity)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions()),
        M::GetDiff => {
            let commit = call.optional_text("commit");
            call.answer(provider.get_diff(at, number, commit).await?)
        }
        M::ListReviewerCandidates => call.answer(provider.list_reviewer_candidates()?),
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &Arc<OriginPullRequestProvider>, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), call.number(), call.text("body"));
    let written = match call.method {
        M::RunAction => {
            let (action, method) = (call.required("action")?, call.given("mergeMethod")?);
            provider.run_action(at, number, action, method).await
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
        M::SetReviewerRequest => provider.set_reviewer_request(),
        _ => Err(call.not_offered()),
    };
    written.map(|()| Value::Null)
}

impl PullRequestProviderApi for CursorOriginApi {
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
                | M::GetChangeRequestPreview
                | M::GetChangeRequestStack
                | M::GetChangeRequestWatchFingerprint
                | M::GetReviewThreadComments
                | M::GetDiffFilePaths
                | M::GetDiffFileContents
                | M::GetFilesViewed
                | M::GetFileStats
                | M::SetFilesViewed
                | M::GetFileRevisions
                | M::GetCheckLogs
                | M::RerunChecks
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
        Box::pin(answer(
            Arc::clone(&self.provider),
            Arc::clone(&self.host),
            call,
        ))
    }
}

//! The Forgejo provider as the service calls it: the wire JSON of
//! `packages/source-control-forgejo/src/server/ForgejoPullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use serde_json::{Value, json};

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_forgejo::server_forgejo_pull_request_provider::{
    self as forgejo, ForgejoPullRequestProvider, ListChangeRequestsInput,
};
use crate::forge::source_control_forgejo::shared_definition::KIND;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestReviewCommentDraft, UnavailableRequirement,
};

type Answer = Result<Value, PullRequestProviderError>;

const TIMES: &[&str] = &["closedAt", "mergedAt"];

pub struct ForgejoApi {
    provider: Arc<ForgejoPullRequestProvider>,
    capabilities: Value,
}

impl ForgejoApi {
    pub fn new(provider: Arc<ForgejoPullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(forgejo::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

fn number_of(call: &ProviderCall) -> u64 {
    u64::try_from(call.number()).unwrap_or_default()
}

async fn answer(provider: Arc<ForgejoPullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), number_of(&call));
    match call.method {
        M::GetViewer => {
            let (repository, host) = (call.optional_text("repository"), call.optional_text("host"));
            let viewer = provider.get_viewer(&at.cwd, repository, host).await;
            viewer.map(Value::String)
        }
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: call.text("state").to_owned(),
                viewer: call.text("viewer").to_owned(),
                limit: call.required("limit")?,
                cursor: call.given("cursor")?,
                filters: call.given("filters")?,
            };
            let mut page = call.answer(provider.list_change_requests(&request).await?)?;
            each(&mut page, "items", |item| {
                with_nulls(item, TIMES);
                with_nulls(item, &["headRepositoryNameWithOwner"]);
            });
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
            with_nulls(&mut summary, TIMES);
            Ok(summary)
        }
        M::GetChangeRequestPreview => {
            call.answer(provider.get_change_request_preview(at, number).await?)
        }
        M::GetChangeRequestChecks => {
            let (state, checks) = provider.get_change_request_checks(at, number).await?;
            call.answer(json!({ "state": state, "checks": checks }))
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
        M::GetViewerPermissions => call.answer(provider.get_permissions(at, number).await?),
        M::GetDiff => {
            let commit = call.optional_text("commit");
            call.answer(provider.get_diff(at, number, commit).await?)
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
        M::GetFileRevisions => {
            let paths: Vec<String> = call.required("paths")?;
            call.answer(provider.get_file_revisions(at, number, &paths).await?)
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

async fn write(provider: &ForgejoPullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number, body) = (&call.repository(), number_of(call), call.text("body"));
    let head = call.optional_text("expectedHeadSha");
    let written = match call.method {
        M::RerunChecks => {
            let checks: Vec<crate::server_pull_request_provider::ProviderCheckReference> =
                call.required("checks")?;
            return call.answer(provider.rerun_checks(at, &checks).await?);
        }
        M::RunAction => {
            let (action, method) = (call.required("action")?, call.given("mergeMethod")?);
            let update = call.given("updateMethod")?;
            let ran = provider.run_action(at, number, action, head, method, update);
            let mut summary = call.answer(ran.await?)?;
            with_nulls(&mut summary, TIMES);
            return Ok(summary);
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
                .submit_review(at, number, verdict, body, &comments, head)
                .await
        }
        M::ReplyToThread => provider.reply_to_thread(),
        M::SetReaction => {
            let (subject, content) = (call.optional_text("subjectId"), call.required("content")?);
            provider
                .set_reaction(at, number, subject, content, call.is_set("reacted"))
                .await
        }
        M::SetThreadResolution => provider.set_thread_resolution(),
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

impl PullRequestProviderApi for ForgejoApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(forgejo::unavailable_requirement())
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        true
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        use ProviderMethod as M;
        !matches!(
            method,
            M::GetRoutingIdentity
                | M::ListChangeRequestsAcross
                | M::ListChangeRequestStats
                | M::GetChangeRequestStack
                | M::GetChangeRequestWatchFingerprint
                | M::GetReviewThreadComments
                | M::GetDiffFilePaths
                | M::GetFilesViewed
                | M::GetFileStats
                | M::SetFilesViewed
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

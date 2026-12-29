//! The Azure DevOps provider as the service calls it: the wire JSON of
//! `packages/source-control-azure-devops/src/server/AzureDevOpsPullRequestProvider.ts` over the typed Rust one.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use serde_json::{Value, json};

use super::provider_api::{ProviderAnswer, ProviderMethod, PullRequestProviderApi};
use super::provider_call::{ProviderCall, each, with_nulls};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_cli::PullRequestListState;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_cli::provider::{
    self as azure_devops, AzureDevOpsPullRequestProvider, ListChangeRequestsInput,
};
use crate::forge::source_control_azure_devops::shared_definition::KIND;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::UnavailableRequirement;

type Answer = Result<Value, PullRequestProviderError>;

const TIMES: &[&str] = &["closedAt", "mergedAt"];

pub struct AzureDevOpsApi {
    provider: Arc<AzureDevOpsPullRequestProvider>,
    capabilities: Value,
}

impl AzureDevOpsApi {
    pub fn new(provider: Arc<AzureDevOpsPullRequestProvider>) -> Result<Self, String> {
        Ok(Self {
            provider,
            capabilities: serde_json::to_value(azure_devops::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

fn state(call: &ProviderCall) -> Result<PullRequestListState, PullRequestProviderError> {
    match call.text("state") {
        "open" => Ok(PullRequestListState::Open),
        "closed" => Ok(PullRequestListState::Closed),
        "merged" => Ok(PullRequestListState::Merged),
        "all" => Ok(PullRequestListState::All),
        _ => Err(call.failed("The request has no readable state.")),
    }
}

async fn answer(provider: Arc<AzureDevOpsPullRequestProvider>, call: ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    match call.method {
        M::GetViewer => provider.get_viewer(&at.cwd).await.map(Value::String),
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: state(&call)?,
                involvement: call.required("involvement")?,
                viewer: call.text("viewer").to_owned(),
                limit: call.required("limit")?,
                cursor: call.given("cursor")?,
                filters: call.given("filters")?,
            };
            let mut page = call.answer(provider.list_change_requests(&request).await?)?;
            each(&mut page, "items", |item| with_nulls(item, TIMES));
            Ok(page)
        }
        M::GetChangeRequest => call.answer(provider.get_change_request(at, number).await?),
        M::GetChangeRequestSummary => {
            let (summary, checks) = provider.get_change_request_summary(at, number).await?;
            let mut summary = call.answer(summary)?;
            with_nulls(&mut summary, TIMES);
            // Absent where the checks were not read.
            if let Some(checks) = checks {
                summary["checksState"] = json!(checks);
            }
            Ok(summary)
        }
        M::GetChangeRequestPreview => {
            call.answer(provider.get_change_request_preview(at, number).await?)
        }
        M::GetChangeRequestChecks => {
            call.answer(provider.get_change_request_checks(at, number).await?)
        }
        M::GetChangeRequestActivity => {
            call.answer(provider.get_change_request_activity(at, number).await?)
        }
        M::GetViewerPermissions => call.answer(provider.get_viewer_permissions()),
        M::GetDiff => {
            let cursor = call.optional_text("cursor");
            call.answer(provider.get_diff(at, number, cursor).await?)
        }
        M::GetDiffFileContents => {
            let contents = provider
                .get_diff_file_contents(
                    at,
                    number,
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
        M::ListReviewerCandidates => provider.list_reviewer_candidates::<Value>(),
        _ => Box::pin(write(&provider, &call)).await,
    }
}

async fn write(provider: &AzureDevOpsPullRequestProvider, call: &ProviderCall) -> Answer {
    use ProviderMethod as M;
    let (at, number) = (&call.repository(), call.number());
    let written = match call.method {
        M::RunAction => {
            let (action, method) = (call.required("action")?, call.given("mergeMethod")?);
            let summary = provider.run_action(at, number, action, method).await?;
            let mut summary = call.answer(summary)?;
            with_nulls(&mut summary, TIMES);
            return Ok(summary);
        }
        M::UpdateChangeRequest => {
            let (title, body) = (call.optional_text("title"), call.optional_text("body"));
            provider
                .update_change_request(at, number, title, body)
                .await
        }
        M::SetReviewerRequest => {
            let (reviewers, requested) = (call.reviewer_ids(), call.is_set("requested"));
            provider
                .set_reviewer_request(at, number, reviewers, requested)
                .await
        }
        M::Comment => provider.comment(),
        M::SubmitReview => provider.submit_review(),
        M::ReplyToThread => provider.reply_to_thread(),
        M::SetReaction => provider.set_reaction(),
        M::SetThreadResolution => provider.set_thread_resolution(),
        _ => Err(call.not_offered()),
    };
    written.map(|()| Value::Null)
}

impl PullRequestProviderApi for AzureDevOpsApi {
    fn kind(&self) -> &str {
        KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(azure_devops::unavailable_requirement())
    }

    fn keys_repositories(&self) -> bool {
        true
    }

    fn repository_key(&self, canonical_key: &str) -> Option<String> {
        Some(self.provider.repository_key(canonical_key))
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
                | M::GetCheckLogs
                | M::RerunChecks
                | M::UpdateComment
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

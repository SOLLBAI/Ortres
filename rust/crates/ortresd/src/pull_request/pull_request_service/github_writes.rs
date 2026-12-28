#![allow(dead_code)]

//! The provider calls of `github_api` that write to GitHub, and the two reads they rest on: the
//! head a write is pinned to, and the summary that confirms a merge.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;

use super::github_api::{encoded, failed, repository};
use super::provider_api::ProviderMethod;
use crate::forge::source_control_github::server_git_hub_pull_request_provider::{
    GitHubPullRequestProvider, RunActionInput,
};
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReviewCommentDraft;
use ortres_forge::server_git_hub_pull_request_api::PullRequestCommentKind;

/// A field the payload's own check has already read once.
#[allow(clippy::result_large_err)]
fn field<T: DeserializeOwned>(
    method: ProviderMethod,
    input: &Value,
    key: &str,
) -> Result<T, PullRequestProviderError> {
    T::deserialize(&input[key])
        .map_err(|_| failed(method, &format!("The request has no readable {key}.")))
}

#[allow(clippy::result_large_err)]
pub(super) async fn answer(
    provider: Arc<GitHubPullRequestProvider>,
    context: GitHubRequestContext,
    method: ProviderMethod,
    input: Value,
) -> Result<Value, PullRequestProviderError> {
    use ProviderMethod as M;
    let (at, context) = (&repository(&input), &context);
    let number = input["number"].as_i64().unwrap_or_default();
    let body = input["body"].as_str().unwrap_or_default();
    let written = match method {
        M::GetChangeRequest => {
            let detail = provider.get_change_request(context, at, number).await?;
            return encoded(method, detail);
        }
        M::GetChangeRequestSummary => {
            let summary = provider
                .get_change_request_summary(context, at, number)
                .await?;
            return encoded(method, summary);
        }
        M::RunAction => {
            let action = RunActionInput {
                action: field(method, &input, "action")?,
                stack_number: field(method, &input, "stackNumber")?,
                expected_stack_heads: field(method, &input, "expectedStackHeads")?,
                expected_head_sha: field(method, &input, "expectedHeadSha")?,
                remove_agent_credits_on_merge: field(method, &input, "removeAgentCreditsOnMerge")?,
                merge_method: field(method, &input, "mergeMethod")?,
                update_method: field(method, &input, "updateMethod")?,
            };
            let ran = provider.run_action(context, at, number, action).await?;
            let mut summary = encoded(method, ran)?;
            // `toPullRequestActionSummary` names these even where GitHub has none.
            if let Some(summary) = summary.as_object_mut() {
                for key in ["mergedAt", "closedAt", "author"] {
                    summary.entry(key).or_insert(Value::Null);
                }
            }
            return Ok(summary);
        }
        M::UpdateChangeRequest => {
            provider
                .update_change_request(
                    context,
                    at,
                    number,
                    input["maintainerCanModify"].as_bool(),
                    input["title"].as_str(),
                    input["body"].as_str(),
                )
                .await
        }
        M::Comment => provider.comment(context, at, number, body).await,
        M::UpdateComment => {
            let kind = match input["kind"].as_str() {
                Some("issue-comment") => PullRequestCommentKind::IssueComment,
                Some("review-comment") => PullRequestCommentKind::ReviewComment,
                _ => return Err(failed(method, "Unknown kind of comment.")),
            };
            let id = input["commentId"].as_str().unwrap_or_default();
            provider
                .update_comment(context, at, number, id, kind, body)
                .await
        }
        M::SubmitReview => {
            let comments: Vec<PullRequestReviewCommentDraft> = field(method, &input, "comments")?;
            provider
                .submit_review(
                    context,
                    at,
                    number,
                    field(method, &input, "verdict")?,
                    body,
                    &comments,
                    input["expectedHeadSha"].as_str(),
                )
                .await
        }
        M::ReplyToThread => {
            let thread = input["threadId"].as_str().unwrap_or_default();
            provider
                .reply_to_thread(context, at, number, thread, body)
                .await
        }
        M::SetReaction => {
            provider
                .set_reaction(
                    context,
                    at,
                    number,
                    input["subjectId"].as_str(),
                    field(method, &input, "content")?,
                    input["reacted"] == true,
                )
                .await
        }
        M::SetReviewerRequest => {
            let reviewers: Vec<(&str, &str)> = (input["reviewers"].as_array().into_iter())
                .flatten()
                .filter_map(|reviewer| Some((reviewer["id"].as_str()?, reviewer["kind"].as_str()?)))
                .collect();
            let requested = input["requested"] == true;
            provider
                .set_reviewer_request(context, at, number, &reviewers, requested)
                .await
        }
        M::SetLabels => {
            let labels: Vec<String> = field(method, &input, "labels")?;
            provider
                .set_labels(context, at, number, &labels, input["applied"] == true)
                .await
        }
        _ => return Err(failed(method, "ortresd does not ask GitHub this yet.")),
    };
    written.map(|()| Value::Null)
}

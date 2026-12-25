//! `GitHubPullRequestApi.ts` lines 3236–3382: replies, file view state, thread resolution,
//! reactions and edits.

use serde_json::{Map, Value, json};

use super::check_log_max_bytes::{Target, parse_repository_selector};
use super::pull_request_graphql::{self as documents, Template};
use super::simple_action_mutations::aliased_in_chunks;
use super::*;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::server_git_hub_pull_request_json::to_files_patch::{
    FilesPullRequest, GitHubFileViewed, GitHubPullRequestFileStat, to_pull_request_file_stats_page,
    to_pull_request_files_viewed_page,
};
use crate::server_git_hub_pull_request_json::{RepositoryResult, git_hub_reaction_content};
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReactionContent;

impl GitHubPullRequestApi {
    /// `replyToReviewThread`.
    pub async fn reply_to_review_thread(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        thread_id: &str,
        body: &str,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "replyToReviewThread";
        self.require_subject_of_pull_request(context, input, thread_id, OPERATION)
            .await?;
        self.graphql::<Value>(
            context,
            Target::of(input, OPERATION),
            &documents::ADD_REVIEW_THREAD_REPLY,
            json!({ "threadId": thread_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    /// `getPullRequestFilesViewed`.
    pub async fn get_pull_request_files_viewed(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestFilesViewed<GitHubFileViewed>, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "getPullRequestFilesViewed");
        let (pages, truncated) = self
            .read_pages(
                |page: &(Vec<GitHubFileViewed>, Option<String>)| page.1.clone(),
                Some(FILES_VIEWED_MAX_PAGES),
                |_| false,
                |after| {
                    let mut variables =
                        json!({ "owner": owner, "name": name, "number": input.number });
                    if let Some(after) = after {
                        variables["after"] = Value::String(after);
                    }
                    async move {
                        let result: RepositoryResult<FilesPullRequest<_>> = self
                            .graphql(
                                context,
                                target,
                                &documents::PULL_REQUEST_FILES_VIEWED,
                                variables,
                            )
                            .await?;
                        let page = to_pull_request_files_viewed_page(&result);
                        Ok((page.files, page.next_cursor))
                    }
                },
            )
            .await?;
        Ok(GitHubPullRequestFilesViewed {
            files: pages.into_iter().flat_map(|(files, _)| files).collect(),
            truncated,
        })
    }

    /// `getPullRequestFileStats`.
    pub async fn get_pull_request_file_stats(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestFilesViewed<GitHubPullRequestFileStat>, GitHubPullRequestApiError>
    {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "getPullRequestFileStats");
        let (pages, truncated) = self
            .read_pages(
                |page: &(Vec<GitHubPullRequestFileStat>, Option<String>)| page.1.clone(),
                Some(FILES_VIEWED_MAX_PAGES),
                |_| false,
                |after| {
                    let mut variables =
                        json!({ "owner": owner, "name": name, "number": input.number });
                    if let Some(after) = after {
                        variables["after"] = Value::String(after);
                    }
                    async move {
                        let result: RepositoryResult<FilesPullRequest<_>> = self
                            .graphql(
                                context,
                                target,
                                &documents::PULL_REQUEST_FILE_STATS,
                                variables,
                            )
                            .await?;
                        let page = to_pull_request_file_stats_page(&result);
                        Ok((page.files, page.next_cursor))
                    }
                },
            )
            .await?;
        Ok(GitHubPullRequestFilesViewed {
            files: pages.into_iter().flat_map(|(files, _)| files).collect(),
            truncated,
        })
    }

    /// `setPullRequestFilesViewed`. `files` holds each path and whether it was viewed.
    pub async fn set_pull_request_files_viewed(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        files: &[(String, bool)],
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "setPullRequestFilesViewed";
        if files.is_empty() {
            return Ok(());
        }
        let pull_request_id = self.pull_request_node_id(context, input, OPERATION).await?;
        let lookups: Vec<Value> = files
            .iter()
            .map(|(path, viewed)| {
                json!({ "pullRequestId": pull_request_id, "path": path, "viewed": viewed })
            })
            .collect();
        let target = Target::of(input, OPERATION);
        // Top-level mutation fields run in order, so the last toggle for a path wins.
        let answers = aliased_in_chunks(
            &self.client,
            &documents::SET_FILE_VIEWED,
            context,
            &target.graph_ql(),
            &lookups,
            FILES_VIEWED_PER_REQUEST,
        )
        .await;
        for answer in answers {
            answer.map_err(|error| target.settle(error))?;
        }
        Ok(())
    }

    /// `setReviewThreadResolution`.
    pub async fn set_review_thread_resolution(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        thread_id: &str,
        resolved: bool,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "setReviewThreadResolution";
        self.require_subject_of_pull_request(context, input, thread_id, OPERATION)
            .await?;
        let template = if resolved {
            &documents::RESOLVE_REVIEW_THREAD
        } else {
            &documents::UNRESOLVE_REVIEW_THREAD
        };
        self.graphql::<Value>(
            context,
            Target::of(input, OPERATION),
            template,
            json!({ "threadId": thread_id }),
        )
        .await?;
        Ok(())
    }

    /// `setReaction`. The pull request itself takes the reaction when no subject is given.
    pub async fn set_reaction(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        subject_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "setReaction";
        let subject_id = match subject_id {
            None => self.pull_request_node_id(context, input, OPERATION).await?,
            Some(subject_id) => {
                self.require_subject_of_pull_request(context, input, subject_id, OPERATION)
                    .await?;
                subject_id.to_string()
            }
        };
        let template = if reacted {
            &documents::ADD_REACTION
        } else {
            &documents::REMOVE_REACTION
        };
        self.graphql::<Value>(
            context,
            Target::of(input, OPERATION),
            template,
            json!({ "subjectId": subject_id, "content": git_hub_reaction_content(content) }),
        )
        .await?;
        Ok(())
    }

    /// `updatePullRequest`. Only the given fields are sent.
    pub async fn update_pull_request(
        &self,
        context: &GitHubRequestContext,
        input: &UpdatePullRequestInput,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "updatePullRequest";
        let pull_request = &input.pull_request;
        let pull_request_id = self
            .pull_request_node_id(context, pull_request, OPERATION)
            .await?;
        let mut variables = Map::new();
        variables.insert("pullRequestId".to_string(), Value::String(pull_request_id));
        if let Some(maintainer_can_modify) = input.maintainer_can_modify {
            variables.insert(
                "maintainerCanModify".to_string(),
                Value::Bool(maintainer_can_modify),
            );
        }
        if let Some(title) = &input.title {
            variables.insert("title".to_string(), Value::String(title.clone()));
        }
        if let Some(body) = &input.body {
            variables.insert("body".to_string(), Value::String(body.clone()));
        }
        self.graphql::<Value>(
            context,
            Target::of(pull_request, OPERATION),
            &documents::UPDATE_PULL_REQUEST,
            Value::Object(variables),
        )
        .await?;
        Ok(())
    }

    /// `updateComment`.
    pub async fn update_comment(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        comment_id: &str,
        kind: PullRequestCommentKind,
        body: &str,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "updateComment";
        self.require_subject_of_pull_request(context, input, comment_id, OPERATION)
            .await?;
        let template: &Template = match kind {
            PullRequestCommentKind::IssueComment => &documents::UPDATE_ISSUE_COMMENT,
            PullRequestCommentKind::ReviewComment => &documents::UPDATE_REVIEW_COMMENT,
        };
        self.graphql::<Value>(
            context,
            Target::of(input, OPERATION),
            template,
            json!({ "commentId": comment_id, "body": body }),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;

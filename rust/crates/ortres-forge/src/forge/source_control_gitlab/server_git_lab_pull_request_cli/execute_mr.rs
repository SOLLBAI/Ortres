#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 2842–3088: merge request writes and reviews.

use serde_json::{Map, Value, json};

use super::git_lab_unknown_label_error::{GitLabPullRequestCli, GitLabPullRequestCliError};
use super::project_path::{
    git_lab_diff_header, git_lab_line_range, git_lab_review_position_lines, project_path,
};
use super::query::{ApiInput, MergeRequestInput};
use super::{GitLabMutationRefusedError, REQUEST_CHANGES_MUTATION, SET_SELF_AS_REVIEWER_MUTATION};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestReviewCommentDraft, PullRequestReviewVerdict,
};

pub struct SubmitReviewInput<'a> {
    pub target: MergeRequestInput<'a>,
    pub verdict: PullRequestReviewVerdict,
    pub body: &'a str,
    pub comments: &'a [PullRequestReviewCommentDraft],
    pub expected_head_sha: Option<&'a str>,
}

impl GitLabPullRequestCli {
    /// Writes `body` to `projects/<repository>/merge_requests/<number><suffix>`.
    async fn write_merge_request(
        &self,
        input: MergeRequestInput<'_>,
        method: &str,
        suffix: &str,
        body: Option<Value>,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.api(ApiInput {
            cwd: input.cwd,
            host: input.host,
            path: format!(
                "projects/{}/merge_requests/{}{suffix}",
                project_path(input.repository),
                input.number
            ),
            method: Some(method),
            stdin: body.map(|body| body.to_string()),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    pub async fn update_merge_request(
        &self,
        input: MergeRequestInput<'_>,
        title: Option<&str>,
        description: Option<&str>,
        allow_collaboration: Option<bool>,
    ) -> Result<(), GitLabPullRequestCliError> {
        let mut body = Map::new();
        if let Some(title) = title {
            body.insert("title".to_string(), json!(title));
        }
        if let Some(description) = description {
            body.insert("description".to_string(), json!(description));
        }
        if let Some(allow) = allow_collaboration {
            body.insert("allow_collaboration".to_string(), json!(allow));
        }
        self.put_merge_request(input, Value::Object(body)).await
    }

    pub async fn comment_on_merge_request(
        &self,
        input: MergeRequestInput<'_>,
        body: &str,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.write_merge_request(input, "POST", "/notes", Some(json!({ "body": body })))
            .await
    }

    pub async fn update_note(
        &self,
        input: MergeRequestInput<'_>,
        note_id: &str,
        body: &str,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.write_merge_request(
            input,
            "PUT",
            &format!("/notes/{}", encode_uri_component(note_id)),
            Some(json!({ "body": body })),
        )
        .await
    }

    pub async fn submit_review(
        &self,
        input: SubmitReviewInput<'_>,
    ) -> Result<(), GitLabPullRequestCliError> {
        let target = input.target;
        if input.verdict == PullRequestReviewVerdict::RequestChanges {
            let viewer = self.get_viewer_username(target.cwd, target.host).await?;
            let iid = target.number.to_string();
            self.graphql_mutation(
                target.cwd,
                target.host,
                "submitReview",
                SET_SELF_AS_REVIEWER_MUTATION,
                json!({ "projectPath": target.repository, "iid": iid, "reviewers": [viewer] }),
            )
            .await?;
            self.graphql_mutation(
                target.cwd,
                target.host,
                "submitReview",
                REQUEST_CHANGES_MUTATION,
                json!({ "projectPath": target.repository, "iid": iid }),
            )
            .await?;
        }
        if !input.comments.is_empty() {
            let refs = self.get_diff_refs(target).await?;
            if let Some(expected) = input.expected_head_sha
                && refs.head_sha != expected
            {
                return Err(GitLabMutationRefusedError {
                    cwd: target.cwd.to_string(),
                    operation: "submitReview".to_string(),
                    reasons: vec![format!("the head is now {}, not {expected}", refs.head_sha)],
                }
                .into());
            }
            let headers: Vec<String> = input
                .comments
                .iter()
                .filter(|comment| {
                    comment.start_position.as_ref().is_some_and(|start| {
                        start.kind != "context" || comment.position.kind != "context"
                    })
                })
                .map(|comment| {
                    git_lab_diff_header(
                        comment.old_path.as_deref().unwrap_or(&comment.path),
                        &comment.path,
                    )
                })
                .collect();
            // Without the diff the ranges fall back to the positions' own lines.
            let patch = self
                .patch_covering(target, &headers)
                .await
                .unwrap_or_default();
            let sends = input.comments.iter().map(|comment| {
                let mut position = Map::new();
                position.insert("base_sha".to_string(), json!(refs.base_sha));
                position.insert("head_sha".to_string(), json!(refs.head_sha));
                position.insert("start_sha".to_string(), json!(refs.start_sha));
                position.insert("position_type".to_string(), json!("text"));
                position.insert(
                    "old_path".to_string(),
                    json!(comment.old_path.as_ref().unwrap_or(&comment.path)),
                );
                position.insert("new_path".to_string(), json!(comment.path));
                let lines = git_lab_review_position_lines(&comment.position);
                if let Some(line) = lines.old_line {
                    position.insert("old_line".to_string(), json!(line));
                }
                if let Some(line) = lines.new_line {
                    position.insert("new_line".to_string(), json!(line));
                }
                if let Some(range) = git_lab_line_range(&patch, comment) {
                    position.insert("line_range".to_string(), range);
                }
                self.write_merge_request(
                    target,
                    "POST",
                    "/discussions",
                    Some(json!({ "body": comment.body, "position": position })),
                )
            });
            // One at a time, as `Effect.forEach` runs them: the comments keep their order.
            for send in sends {
                send.await?;
            }
        }
        if !input.body.trim().is_empty() {
            self.comment_on_merge_request(target, input.body).await?;
        }
        if input.verdict == PullRequestReviewVerdict::Approve {
            let body = input.expected_head_sha.map(|sha| json!({ "sha": sha }));
            self.write_merge_request(target, "POST", "/approve", body)
                .await?;
        }
        Ok(())
    }

    pub async fn reply_to_discussion(
        &self,
        input: MergeRequestInput<'_>,
        discussion_id: &str,
        body: &str,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.write_merge_request(
            input,
            "POST",
            &format!("/discussions/{}/notes", encode_uri_component(discussion_id)),
            Some(json!({ "body": body })),
        )
        .await
    }

    pub async fn set_discussion_resolution(
        &self,
        input: MergeRequestInput<'_>,
        discussion_id: &str,
        resolved: bool,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.write_merge_request(
            input,
            "PUT",
            &format!("/discussions/{}", encode_uri_component(discussion_id)),
            Some(json!({ "resolved": resolved })),
        )
        .await
    }
}

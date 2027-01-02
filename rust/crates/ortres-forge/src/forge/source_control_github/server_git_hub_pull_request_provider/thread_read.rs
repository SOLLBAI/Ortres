//! `GitHubPullRequestProvider.ts` lines 545â€“823: the conversation, and every call that writes.

use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::js_trim;

use super::{
    GitHubPullRequestProvider, fail, git_hub_viewer_permissions, is_rate_limited, pull_request,
    with_avatar,
};
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::server_git_hub_pull_request_api::{
    DiffChangeType, DiffFileContents, DiffFileContentsInput, DiffInput, GitHubPullRequestApiError,
    GitHubPullRequestDiffSlice, GitHubPullRequestFilesViewed, PullRequestCommentKind,
    PullRequestInput, RunPullRequestActionInput, UpdatePullRequestInput,
};
use crate::server_git_hub_pull_request_json::to_files_patch::{
    GitHubFileViewed, GitHubPullRequestFileStat,
};
use crate::server_git_hub_pull_request_json::to_pull_request_activity_page::{
    GitHubReviewThreadComments, GitHubViewerFields,
};
use crate::server_git_hub_pull_request_json::to_review_thread_comments_page::{
    GitHubRepositoryAuthors, GitHubRepositoryLabels, GitHubRepositoryReferences,
};
use crate::server_git_hub_pull_request_json_review_events::PullRequestReviewCommentDraft as GitHubReviewCommentDraft;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestLabelCandidateList,
    PullRequestMergeMethod, PullRequestReactionContent, PullRequestReviewCommentDraft,
    PullRequestReviewVerdict, PullRequestReviewerCandidateList, PullRequestStackHead,
    PullRequestThreadCommentsResult, PullRequestUpdateMethod,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestActivity, ProviderChangeRequestSummary, ProviderCheckLog,
    ProviderCheckReference, ProviderCheckRerun, PullRequestActor, PullRequestComment,
    PullRequestCommit, PullRequestProviderError, PullRequestReviewThread,
    PullRequestViewerPermissions,
};

/// What `runAction` is asked beyond the pull request.
#[derive(Debug, Clone)]
pub struct RunActionInput {
    pub action: PullRequestAction,
    pub stack_number: Option<i64>,
    pub expected_stack_heads: Option<Vec<PullRequestStackHead>>,
    pub expected_head_sha: Option<String>,
    pub remove_agent_credits_on_merge: Option<bool>,
    pub merge_method: Option<PullRequestMergeMethod>,
    pub update_method: Option<PullRequestUpdateMethod>,
}

fn renders_empty(body: &str) -> bool {
    let mut visible = String::new();
    let mut rest = body;
    while let Some((before, comment)) = rest.split_once("<!--") {
        let Some((_, after)) = comment.split_once("-->") else {
            break;
        };
        visible.push_str(before);
        rest = after;
    }
    visible.push_str(rest);
    js_trim(&visible).is_empty()
}

/// What stands in for a thread read GitHub failed: nothing, and said to be partial.
fn unread_threads() -> GitHubReviewThreadComments {
    GitHubReviewThreadComments {
        comments: Vec::new(),
        dismissals_by_review_id: HashMap::new(),
        reactions: Vec::new(),
        reactions_by_id: HashMap::new(),
        edited_at_by_id: HashMap::new(),
        review_threads: Vec::new(),
        comment_count: 0,
        truncated: true,
        review_threads_truncated: true,
        reviewers: Vec::new(),
        avatars_by_login: HashMap::new(),
        bot_logins: HashSet::new(),
        commits: Vec::new(),
        viewer: GitHubViewerFields {
            can_update: true,
            did_author: false,
        },
    }
}

type Answer<A> = Result<A, PullRequestProviderError>;

impl GitHubPullRequestProvider {
    pub async fn get_change_request_activity(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Answer<ProviderChangeRequestActivity> {
        let input = pull_request(repository, number);
        let activity = self.cli.get_pull_request_activity(context, &input);
        let threads = async {
            match self.cli.list_review_thread_comments(context, &input).await {
                Err(error) if !is_rate_limited(&error) => Ok(unread_threads()),
                answer => answer,
            }
        };
        let (pull_request, threads) =
            futures::try_join!(activity, threads).map_err(fail("getChangeRequestActivity"))?;

        let avatar = |actor: Option<PullRequestActor>| {
            with_avatar(
                actor,
                &threads.avatars_by_login,
                &input.host,
                Some(&threads.bot_logins),
            )
        };
        let commit_stats: HashMap<&str, (i64, Option<i64>)> = pull_request
            .commits
            .iter()
            .filter_map(|commit| {
                let additions = commit.additions?;
                Some((commit.oid.as_str(), (additions, commit.deletions)))
            })
            .collect();
        let listed = if threads.commits.is_empty() {
            &pull_request.commits
        } else {
            &threads.commits
        };
        let commits: Vec<PullRequestCommit> = listed
            .iter()
            .map(|commit| {
                let mut commit = commit.clone();
                if let Some((additions, deletions)) = commit_stats.get(commit.oid.as_str()) {
                    commit.additions = Some(*additions);
                    commit.deletions = *deletions;
                }
                commit.authors = commit.authors.map(|authors| {
                    authors
                        .into_iter()
                        .map(|author| avatar(Some(author.clone())).unwrap_or(author))
                        .collect()
                });
                commit
            })
            .collect();
        let mut comments: Vec<PullRequestComment> = pull_request
            .comments
            .iter()
            .chain(&threads.comments)
            .map(|comment| {
                let mut comment = comment.clone();
                // Dismissal reasons live on timeline events; HTML-only bot reviews need that
                // fallback too.
                if comment.kind == "review"
                    && comment
                        .review_state
                        .as_ref()
                        .is_some_and(|state| state.to_uppercase() == "DISMISSED")
                    && renders_empty(&comment.body)
                    && let Some(reason) = threads.dismissals_by_review_id.get(&comment.id)
                {
                    comment.body.clone_from(reason);
                }
                comment.author = avatar(comment.author);
                comment.reactions = comment.reactions.or_else(|| {
                    Some(
                        threads
                            .reactions_by_id
                            .get(&comment.id)
                            .cloned()
                            .unwrap_or_default(),
                    )
                });
                comment.edited_at = threads
                    .edited_at_by_id
                    .get(&comment.id)
                    .cloned()
                    .or(comment.edited_at);
                comment
            })
            .collect();
        comments.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        let review_threads: Vec<PullRequestReviewThread> = threads
            .review_threads
            .iter()
            .map(|thread| {
                let mut thread = thread.clone();
                for comment in &mut thread.comments {
                    comment.author = avatar(comment.author.take());
                }
                thread
            })
            .collect();
        Ok(ProviderChangeRequestActivity {
            author: avatar(pull_request.author.clone()),
            reviewers: Some(threads.reviewers.clone()),
            reactions: Some(threads.reactions.clone()),
            commits,
            comments,
            comment_count: i64::try_from(pull_request.comments.len())
                .unwrap_or(i64::MAX)
                .saturating_add(threads.comment_count),
            comments_truncated: pull_request.truncated || threads.truncated,
            review_threads_truncated: Some(threads.review_threads_truncated),
            review_threads,
            overview_threads: None,
        })
    }

    pub async fn get_review_thread_comments(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        cursor: Option<&str>,
    ) -> Answer<PullRequestThreadCommentsResult> {
        let page = self
            .cli
            .get_review_thread_comments(
                context,
                &pull_request(repository, number),
                thread_id,
                cursor,
            )
            .await
            .map_err(fail("getReviewThreadComments"))?;
        Ok(PullRequestThreadCommentsResult {
            comments: page.comments,
            next_cursor: page.next_cursor,
            hidden_count: Some(i64::try_from(page.hidden_count).unwrap_or(i64::MAX)),
        })
    }

    pub async fn get_viewer_permissions(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        include_update_branch: Option<bool>,
    ) -> Answer<PullRequestViewerPermissions> {
        const OPERATION: &str = "getViewerPermissions";
        let input = pull_request(repository, number);
        if include_update_branch == Some(false) {
            return self
                .light_access(context, &input)
                .await
                .map_err(fail(OPERATION));
        }
        let interactive = GitHubRequestContext {
            interactive: true,
            ..context.clone()
        };
        match self.cli.get_pull_request_detail(&interactive, &input).await {
            Ok(core) => {
                let mut access = core.viewer_access;
                access.can_update_branch = Some(
                    core.detail.list_item.state == "open"
                        && core
                            .comparison
                            .as_ref()
                            .is_some_and(|comparison| comparison.viewer_can_update),
                );
                Ok(git_hub_viewer_permissions(
                    &access,
                    core.repository_access.auto_merge_allowed,
                ))
            }
            Err(error) if !is_rate_limited(&error) => self
                .light_access(context, &input)
                .await
                .map_err(fail(OPERATION)),
            Err(error) => Err(fail(OPERATION)(error)),
        }
    }

    /// `lightAccess`.
    async fn light_access(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<PullRequestViewerPermissions, GitHubPullRequestApiError> {
        let access = self.cli.get_viewer_access(context, input, true).await?;
        Ok(git_hub_viewer_permissions(
            &access.viewer_access,
            access.repository_access.auto_merge_allowed,
        ))
    }

    pub async fn get_diff(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
        path: Option<&str>,
    ) -> Answer<GitHubPullRequestDiffSlice> {
        let input = DiffInput {
            pull_request: pull_request(repository, number),
            cursor: cursor.map(str::to_string),
            commit: commit.map(str::to_string),
            path: path.map(str::to_string),
        };
        self.cli
            .get_pull_request_diff(context, &input)
            .await
            .map_err(fail("getDiff"))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_diff_file_contents(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
        change_type: DiffChangeType,
        old_path: &str,
        new_path: &str,
    ) -> Answer<DiffFileContents> {
        let input = DiffFileContentsInput {
            pull_request: pull_request(repository, number),
            commit: commit.map(str::to_string),
            change_type,
            old_path: old_path.to_string(),
            new_path: new_path.to_string(),
        };
        self.cli
            .get_pull_request_diff_file_contents(context, &input)
            .await
            .map_err(fail("getDiffFileContents"))
    }

    pub async fn get_files_viewed(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Answer<GitHubPullRequestFilesViewed<GitHubFileViewed>> {
        self.cli
            .get_pull_request_files_viewed(context, &pull_request(repository, number))
            .await
            .map_err(fail("getFilesViewed"))
    }

    pub async fn get_file_stats(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Answer<GitHubPullRequestFilesViewed<GitHubPullRequestFileStat>> {
        self.cli
            .get_pull_request_file_stats(context, &pull_request(repository, number))
            .await
            .map_err(fail("getFileStats"))
    }

    pub async fn set_files_viewed(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        files: &[(String, bool)],
    ) -> Answer<()> {
        self.cli
            .set_pull_request_files_viewed(context, &pull_request(repository, number), files)
            .await
            .map_err(fail("setFilesViewed"))
    }

    pub async fn list_reviewer_candidates(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        query: Option<&str>,
    ) -> Answer<PullRequestReviewerCandidateList> {
        self.cli
            .list_reviewer_candidates(context, &pull_request(repository, number), query)
            .await
            .map_err(fail("listReviewerCandidates"))
    }

    pub async fn set_reviewer_request(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        reviewers: &[(&str, &str)],
        requested: bool,
    ) -> Answer<()> {
        self.cli
            .set_reviewer_request(
                context,
                &pull_request(repository, number),
                reviewers,
                requested,
            )
            .await
            .map_err(fail("setReviewerRequest"))
    }

    pub async fn list_label_candidates(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Answer<PullRequestLabelCandidateList> {
        self.cli
            .list_label_candidates(context, &pull_request(repository, number))
            .await
            .map_err(fail("listLabelCandidates"))
    }

    pub async fn list_repository_labels(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Answer<GitHubRepositoryLabels> {
        self.cli
            .list_repository_labels(context, &pull_request(repository, 0), query)
            .await
            .map_err(fail("listRepositoryLabels"))
    }

    pub async fn search_repository_authors(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Answer<GitHubRepositoryAuthors> {
        self.cli
            .search_repository_authors(context, &pull_request(repository, 0), query)
            .await
            .map_err(fail("searchRepositoryAuthors"))
    }

    pub async fn search_repository_references(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Answer<GitHubRepositoryReferences> {
        self.cli
            .search_repository_references(context, &pull_request(repository, 0), query)
            .await
            .map_err(fail("searchRepositoryReferences"))
    }

    pub async fn set_labels(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        labels: &[String],
        applied: bool,
    ) -> Answer<()> {
        self.cli
            .set_labels(context, &pull_request(repository, number), labels, applied)
            .await
            .map_err(fail("setLabels"))
    }

    pub async fn run_action(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        input: RunActionInput,
    ) -> Answer<Option<ProviderChangeRequestSummary>> {
        let request = RunPullRequestActionInput {
            pull_request: pull_request(repository, number),
            action: input.action,
            stack_number: input
                .stack_number
                .and_then(|stack| u64::try_from(stack).ok()),
            expected_stack_heads: input.expected_stack_heads,
            expected_head_sha: input.expected_head_sha,
            remove_agent_credits_on_merge: (input.remove_agent_credits_on_merge == Some(true))
                .then_some(true),
            merge_method: input.merge_method,
            update_method: input.update_method,
        };
        let ran = self
            .cli
            .run_pull_request_action(context, &request)
            .await
            .map_err(fail("runAction"))?;
        Ok(ran.map(|summary| ProviderChangeRequestSummary {
            number: i64::try_from(summary.number).unwrap_or(i64::MAX),
            title: summary.title,
            url: summary.url,
            head_branch: summary.head_branch,
            base_branch: summary.base_branch,
            state: summary.state,
            is_draft: Some(summary.is_draft),
            closed_at: summary.closed_at,
            merged_at: summary.merged_at,
            updated_at: summary.updated_at,
            author: summary.author.map(|author| PullRequestActor {
                is_bot: author.is_bot,
                login: author.login,
                name: author.name,
                avatar_url: author.avatar_url,
            }),
            additions: None,
            deletions: None,
            changed_files: None,
            review_decision: None,
            checks_state: None,
            mergeability: None,
            rebase_required: None,
            stack: None,
            head_sha: Some(summary.head_sha),
            auto_merge_enabled: Some(summary.auto_merge_enabled),
            merge_queue: summary.merge_queue,
            auto_merge_method: summary.auto_merge_method,
        }))
    }

    pub async fn get_check_logs(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Answer<Vec<ProviderCheckLog>> {
        self.cli
            .read_check_logs(
                context,
                &pull_request(repository, number),
                checks,
                tail_lines,
            )
            .await
            .map_err(fail("getCheckLogs"))
    }

    pub async fn rerun_checks(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        checks: &[ProviderCheckReference],
    ) -> Answer<Vec<ProviderCheckRerun>> {
        self.cli
            .rerun_checks(context, &pull_request(repository, number), checks)
            .await
            .map_err(fail("rerunChecks"))
    }

    pub async fn update_change_request(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        maintainer_can_modify: Option<bool>,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Answer<()> {
        let input = UpdatePullRequestInput {
            pull_request: pull_request(repository, number),
            maintainer_can_modify,
            title: title.map(str::to_string),
            body: body.map(str::to_string),
        };
        self.cli
            .update_pull_request(context, &input)
            .await
            .map_err(fail("updateChangeRequest"))
    }

    pub async fn comment(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Answer<()> {
        self.cli
            .comment_on_pull_request(context, &pull_request(repository, number), body)
            .await
            .map_err(fail("comment"))
    }

    pub async fn update_comment(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        kind: PullRequestCommentKind,
        body: &str,
    ) -> Answer<()> {
        self.cli
            .update_comment(
                context,
                &pull_request(repository, number),
                comment_id,
                kind,
                body,
            )
            .await
            .map_err(fail("updateComment"))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_review(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
        expected_head_sha: Option<&str>,
    ) -> Answer<()> {
        let comments = github_drafts(comments)?;
        self.cli
            .submit_review(
                context,
                &pull_request(repository, number),
                verdict,
                body,
                &comments,
                expected_head_sha,
            )
            .await
            .map_err(fail("submitReview"))
    }

    pub async fn reply_to_thread(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Answer<()> {
        self.cli
            .reply_to_review_thread(context, &pull_request(repository, number), thread_id, body)
            .await
            .map_err(fail("replyToThread"))
    }

    pub async fn set_reaction(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        subject_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Answer<()> {
        self.cli
            .set_reaction(
                context,
                &pull_request(repository, number),
                subject_id,
                content,
                reacted,
            )
            .await
            .map_err(fail("setReaction"))
    }

    pub async fn set_thread_resolution(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Answer<()> {
        self.cli
            .set_review_thread_resolution(
                context,
                &pull_request(repository, number),
                thread_id,
                resolved,
            )
            .await
            .map_err(fail("setThreadResolution"))
    }
}

/// The contract's drafts as the API takes them; a position missing a line its kind needs is refused.
fn github_drafts(
    drafts: &[PullRequestReviewCommentDraft],
) -> Result<Vec<GitHubReviewCommentDraft>, PullRequestProviderError> {
    serde_json::to_value(drafts)
        .and_then(serde_json::from_value)
        .map_err(|error| PullRequestProviderError {
            provider: super::KIND.to_string(),
            operation: "submitReview".to_string(),
            reason: "failed".to_string(),
            detail: format!("Invalid review comment: {error}"),
            retry_at: None,
            access_hint: None,
            cause: Some(error.to_string()),
        })
}

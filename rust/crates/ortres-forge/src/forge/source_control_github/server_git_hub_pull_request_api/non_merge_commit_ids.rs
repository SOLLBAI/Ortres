//! `GitHubPullRequestApi.ts` lines 2271–2756: the stack, the activity, the diff, review threads
//! and the reads and writes behind the reviewer and label pickers.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::check_log_max_bytes::{
    RestReadInput, Target, diff_cursor_page, parse_repository_selector, read_error,
};
use super::pull_request_graphql as documents;
use super::subject_belongs_to_pull_request::{encode_uri_component, typed};
use super::*;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlError, is_not_found_only,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::GitHubRestInput;
use crate::server_diff_file_revisions::{diff_file_section, truncate_long_diff_lines};
use crate::server_git_hub_pull_request_json::RepositoryResult;
use crate::server_git_hub_pull_request_json::rollup_states::decode_unfinished_workflow_runs_json;
use crate::server_git_hub_pull_request_json::to_files_patch::{
    GitHubPullRequestStack, decode_pull_request_stacks_json,
};
use crate::server_git_hub_pull_request_json::to_pull_request_activity_page::{
    ActivityPullRequest, CommitStatsResult, DismissalsPullRequest, GitHubPullRequestActivityPage,
    GitHubReviewThreadComments, ReviewThreadsResult, review_thread_conversation,
    to_later_review_thread_page, to_pull_request_activity_page, to_pull_request_commit_stats,
    to_review_dismissals_page, to_review_thread_page,
};
use crate::server_git_hub_pull_request_json::to_review_thread_comments_page::{
    GitHubRepositoryAuthors, GitHubRepositoryLabels, GitHubRepositoryReferences,
    GitHubReviewThreadCommentsPage, GitHubViewerPermissions, LabelCandidatesResult,
    RepositoryAuthorsResult, RepositoryLabelsResult, RepositoryReferencesResult,
    ReviewThreadCommentsResult, ReviewerCandidatesResult, ViewerPermissionsResult,
    build_label_request, build_reviewer_request, reference_search_query, to_label_candidates,
    to_repository_authors, to_repository_labels, to_repository_references,
    to_review_thread_comments_page, to_reviewer_candidates, to_viewer_permissions,
};
use crate::server_git_hub_pull_request_json_review_events::GitHubWorkflowRunApproval;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestLabelCandidateList, PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestComment, PullRequestCommit,
};
use crate::server_pull_request_utils::is_commit_sha;

/// `GitHubPullRequestActivity`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestActivity {
    pub author: Option<PullRequestActor>,
    pub comments: Vec<PullRequestComment>,
    pub commits: Vec<PullRequestCommit>,
    pub truncated: bool,
}

struct ActivityRead {
    author: Option<PullRequestActor>,
    commits: Vec<PullRequestCommit>,
    remarks: Vec<PullRequestComment>,
    comments_after: Option<String>,
    reviews_after: Option<String>,
    with_comments: bool,
    with_reviews: bool,
}

impl ActivityRead {
    fn take(&mut self, page: GitHubPullRequestActivityPage) {
        self.remarks.extend(page.remarks);
        self.comments_after = page.next_comments_cursor;
        self.reviews_after = page.next_reviews_cursor;
        self.with_comments = self.with_comments && self.comments_after.is_some();
        self.with_reviews = self.with_reviews && self.reviews_after.is_some();
    }
}

fn json_body<T: serde::Serialize>(
    cwd: &str,
    operation: &str,
    body: &T,
) -> Result<Value, GitHubPullRequestApiError> {
    serde_json::to_value(body).map_err(|error| read_error(cwd, operation, error.to_string()))
}

impl GitHubPullRequestApi {
    /// `listUnfinishedWorkflowRuns`. Read with every pull request detail, so revalidated.
    pub async fn list_unfinished_workflow_runs(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        head_sha: &str,
    ) -> Result<Vec<GitHubWorkflowRunApproval>, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let path = format!(
            "repos/{owner}/{name}/actions/runs?head_sha={}&per_page=100",
            encode_uri_component(head_sha)
        );
        self.revalidated_rest_read(
            context,
            RestReadInput {
                cwd: &input.cwd,
                host: &input.host,
                operation: "listUnfinishedWorkflowRuns",
                path,
                decode: |raw| {
                    decode_unfinished_workflow_runs_json(raw).map_err(|error| format!("{error:?}"))
                },
            },
        )
        .await
    }

    /// `getPullRequestStack`. Polled for every linked pull request, so revalidated. A 404 means
    /// stacks are unsupported; other failures must keep the synced stacks for a retry.
    pub async fn get_pull_request_stack(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        include_details: bool,
    ) -> Result<Option<GitHubPullRequestStack>, GitHubPullRequestApiError> {
        const OPERATION: &str = "getPullRequestStack";
        let (owner, name) = parse_repository_selector(&input.repository);
        let read = async {
            let path = format!("repos/{owner}/{name}/stacks?pull_request={}", input.number);
            let stack = self
                .revalidated_rest_read(
                    context,
                    RestReadInput {
                        cwd: &input.cwd,
                        host: &input.host,
                        operation: OPERATION,
                        path,
                        decode: |raw| {
                            decode_pull_request_stacks_json(raw)
                                .map_err(|error| format!("{error:?}"))
                        },
                    },
                )
                .await?;
            let Some(number) = stack
                .as_ref()
                .filter(|_| include_details)
                .map(|stack| stack.number)
            else {
                return Ok(stack);
            };
            self.rest_read(
                context,
                RestReadInput {
                    cwd: &input.cwd,
                    host: &input.host,
                    operation: OPERATION,
                    path: format!("repos/{owner}/{name}/stacks/{number}"),
                    decode: |raw| {
                        decode_pull_request_stacks_json(&format!("[{raw}]"))
                            .map_err(|error| format!("{error:?}"))
                    },
                },
            )
            .await
        };
        match read.await {
            Err(GitHubPullRequestApiError::Api(GitHubApiError::NotFound(_))) => Ok(None),
            answer => answer,
        }
    }

    /// `readActivityPage`.
    async fn read_activity_page(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        page: usize,
        read: &ActivityRead,
    ) -> Result<GitHubPullRequestActivityPage, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "getPullRequestActivity");
        let result: RepositoryResult<ActivityPullRequest> = self
            .graphql(
                context,
                target,
                &documents::PULL_REQUEST_ACTIVITY,
                json!({
                    "owner": owner,
                    "name": name,
                    "number": input.number,
                    "head": page == 0,
                    "withComments": read.with_comments,
                    "commentsAfter": read.comments_after,
                    "withReviews": read.with_reviews,
                    "reviewsAfter": read.reviews_after,
                }),
            )
            .await?;
        target.found(to_pull_request_activity_page(&result))
    }

    /// `getPullRequestActivity`.
    pub async fn get_pull_request_activity(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestActivity, GitHubPullRequestApiError> {
        let mut read = ActivityRead {
            author: None,
            commits: Vec::new(),
            remarks: Vec::new(),
            comments_after: None,
            reviews_after: None,
            with_comments: true,
            with_reviews: true,
        };
        let mut first = self.read_activity_page(context, input, 0, &read).await?;
        read.author = first.author.take().flatten();
        read.commits = first.commits.take().unwrap_or_default();
        let non_merge_commit_ids = std::mem::take(&mut first.non_merge_commit_ids);
        read.take(first);

        let later_pages = async {
            for page in 1..REVIEW_THREAD_PAGES {
                if !read.with_comments && !read.with_reviews {
                    break;
                }
                let next = self.read_activity_page(context, input, page, &read).await?;
                read.take(next);
            }
            Ok::<_, GitHubPullRequestApiError>(())
        };
        let commit_stats = async {
            if non_merge_commit_ids.is_empty() {
                return Ok(HashMap::new());
            }
            let result: Result<CommitStatsResult, _> = self
                .graphql(
                    context,
                    Target::of(input, "getPullRequestActivity"),
                    &documents::PULL_REQUEST_COMMIT_STATS,
                    json!({ "ids": non_merge_commit_ids }),
                )
                .await;
            // Line counts only decorate the commits.
            Ok(result
                .map(|result| to_pull_request_commit_stats(&result))
                .unwrap_or_default())
        };
        let ((), stats) = futures::future::try_join(later_pages, commit_stats).await?;

        let mut comments = read.remarks;
        comments.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        let mut commits = read.commits;
        for commit in &mut commits {
            if let Some(stats) = stats.get(&commit.oid) {
                commit.additions = Some(stats.additions);
                commit.deletions = Some(stats.deletions);
            }
        }
        Ok(GitHubPullRequestActivity {
            author: read.author,
            comments,
            commits,
            truncated: read.comments_after.is_some() || read.reviews_after.is_some(),
        })
    }

    /// `getPullRequestDiff`.
    pub async fn get_pull_request_diff(
        &self,
        context: &GitHubRequestContext,
        input: &DiffInput,
    ) -> Result<GitHubPullRequestDiffSlice, GitHubPullRequestApiError> {
        const OPERATION: &str = "getPullRequestDiff";
        let pull_request = &input.pull_request;
        let commit = input.commit.as_deref();
        if commit.is_some_and(|commit| !is_commit_sha(commit)) {
            return Err(GitHubDiffCommitError {
                cwd: pull_request.cwd.clone(),
            }
            .into());
        }
        let (owner, name) = parse_repository_selector(&pull_request.repository);
        let full_diff = |max_response_bytes: usize| GitHubRestInput {
            host: pull_request.host.clone(),
            operation: OPERATION.to_string(),
            path: match commit {
                None => format!("repos/{owner}/{name}/pulls/{}", pull_request.number),
                Some(commit) => format!("repos/{owner}/{name}/commits/{commit}"),
            },
            accept: Some("application/vnd.github.diff".to_string()),
            max_response_bytes: Some(max_response_bytes),
            timeout: Some(DIFF_TIMEOUT),
            ..GitHubRestInput::default()
        };
        // GitHub has no per-file diff, so a withheld file is cut from the whole patch here and
        // only its section reaches the client.
        if let Some(path) = &input.path {
            let response = self
                .rest(context, full_diff(WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES))
                .await?;
            let section = (!response.truncated)
                .then(|| diff_file_section(&response.body, path))
                .flatten();
            let Some(section) = section else {
                let cause = if response.truncated {
                    format!("The diff for {path} is too large to load.")
                } else {
                    format!("GitHub's diff does not include {path}.")
                };
                return Err(read_error(&pull_request.cwd, OPERATION, cause));
            };
            return Ok(GitHubPullRequestDiffSlice {
                patch: truncate_long_diff_lines(&section, WITHHELD_FILE_MAX_LINE_LENGTH),
                truncated: false,
                next_cursor: None,
                omitted_file_stats: None,
                withheld_files_readable: None,
            });
        }
        if let Some(cursor) = &input.cursor {
            let Some(page) = diff_cursor_page(cursor) else {
                return Err(GitHubDiffCursorError {
                    cwd: pull_request.cwd.clone(),
                }
                .into());
            };
            return self
                .diff_files_page(context, pull_request, page, commit)
                .await;
        }
        // A withheld file is read from the whole diff, so it is readable unless GitHub refused
        // that.
        let readable_first_page = || async {
            let mut slice = self
                .diff_files_page(context, pull_request, 1, commit)
                .await?;
            slice.withheld_files_readable = Some(true);
            Ok::<_, GitHubPullRequestApiError>(slice)
        };
        if commit.is_some() {
            return readable_first_page().await;
        }
        match self.rest(context, full_diff(DIFF_MAX_OUTPUT_BYTES)).await {
            Ok(response) if response.truncated => readable_first_page().await,
            Ok(response) => Ok(GitHubPullRequestDiffSlice {
                patch: response.body,
                truncated: false,
                next_cursor: None,
                omitted_file_stats: None,
                withheld_files_readable: None,
            }),
            // Above 300 changed files (or about 20,000 lines), GitHub returns 406; use the paged
            // files API. That refusal also covers a single file's read, so none is offered.
            Err(error @ GitHubPullRequestApiError::Api(GitHubApiError::Response(_))) => self
                .diff_files_page(context, pull_request, 1, None)
                .await
                .map_err(|_| error),
            Err(error) => Err(error),
        }
    }

    /// `getReviewThreadComments`.
    pub async fn get_review_thread_comments(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        thread_id: &str,
        cursor: Option<&str>,
    ) -> Result<GitHubReviewThreadCommentsPage, GitHubPullRequestApiError> {
        const OPERATION: &str = "getReviewThreadComments";
        let (owner, name) = parse_repository_selector(&input.repository);
        let result: ReviewThreadCommentsResult = self
            .graphql(
                context,
                Target::of(input, OPERATION),
                &documents::REVIEW_THREAD_COMMENTS,
                json!({
                    "owner": owner,
                    "name": name,
                    "number": input.number,
                    "threadId": thread_id,
                    "after": cursor,
                }),
            )
            .await?;
        let page = to_review_thread_comments_page(&result);
        if page.belongs_to_pull_request {
            Ok(page)
        } else {
            Err(GitHubSubjectScopeError {
                cwd: input.cwd.clone(),
                operation: OPERATION.to_string(),
            }
            .into())
        }
    }

    /// `listReviewThreadComments`.
    pub async fn list_review_thread_comments(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubReviewThreadComments, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "listReviewThreadComments");
        let read = |requested_reviewers: u32| {
            let variables = json!({
                "owner": owner,
                "name": name,
                "number": input.number,
                "requestedReviewers": requested_reviewers,
            });
            async move {
                self.call::<Value>(context, target, &documents::REVIEW_THREADS, variables)
                    .await
            }
        };
        let data = self
            .read_requested_reviewers(context, input, 50, read)
            .await?
            .map_err(|error| target.settle(error))?;
        let result: ReviewThreadsResult = typed(target, data)?;
        let first = target.found(to_review_thread_page(&result))?;
        let mut entries = first.threads;
        let mut avatars_by_login = first.avatars_by_login;
        let mut bot_logins = first.bot_logins;
        let mut dismissals_by_review_id = first.dismissals_by_review_id;
        let mut cursor = first.next_cursor;
        let mut page = 1;
        // Later pages carry the threads alone; the PR-wide fields above come from the first.
        while page < REVIEW_THREAD_PAGES
            && let Some(after) = cursor.clone()
        {
            let result: ReviewThreadsResult = self
                .graphql(
                    context,
                    target,
                    &documents::REVIEW_THREAD_PAGES,
                    json!({ "owner": owner, "name": name, "number": input.number, "after": after }),
                )
                .await?;
            let later = target.found(to_later_review_thread_page(&result))?;
            entries.extend(later.threads);
            bot_logins.extend(later.bot_logins);
            avatars_by_login.extend(later.avatars_by_login);
            cursor = later.next_cursor;
            page += 1;
        }

        // Carries on from the thread read's own cursor.
        let mut after = first.next_dismissal_cursor;
        let mut seen = HashSet::new();
        while seen.len() < REVIEW_THREAD_PAGES
            && let Some(cursor) = after.clone()
            && seen.insert(cursor.clone())
        {
            let result: RepositoryResult<DismissalsPullRequest> = self
                .graphql(
                    context,
                    target,
                    &documents::REVIEW_DISMISSALS,
                    json!({ "owner": owner, "name": name, "number": input.number, "after": cursor }),
                )
                .await?;
            let read = target.found(to_review_dismissals_page(&result))?;
            dismissals_by_review_id.extend(read.dismissals_by_review_id);
            after = read.next_cursor;
        }

        let comment_count = entries.iter().map(|entry| entry.comment_count).sum();
        let review_threads_truncated = cursor.is_some();
        let truncated = review_threads_truncated
            || entries
                .iter()
                .any(|entry| entry.next_comment_cursor.is_some());
        let review_threads: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                let mut thread = entry.thread;
                thread.comment_count = Some(entry.comment_count);
                if entry.next_comment_cursor.is_some() {
                    thread.next_comments_cursor = entry.next_comment_cursor;
                }
                thread
            })
            .collect();
        Ok(GitHubReviewThreadComments {
            comments: review_thread_conversation(&review_threads),
            dismissals_by_review_id,
            review_threads,
            comment_count,
            truncated,
            review_threads_truncated,
            reactions: first.reactions,
            reactions_by_id: first.reactions_by_id,
            edited_at_by_id: first.edited_at_by_id,
            reviewers: first.reviewers,
            avatars_by_login,
            bot_logins,
            commits: first.commits,
            viewer: first.viewer,
        })
    }

    /// `getViewerAccess`.
    pub async fn get_viewer_access(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        allow_reserve: bool,
    ) -> Result<GitHubViewerPermissions, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let mut target = Target::of(input, "getViewerAccess");
        target.allow_reserve = allow_reserve;
        let result: ViewerPermissionsResult = self
            .graphql(
                context,
                target,
                &documents::VIEWER_PERMISSIONS,
                json!({ "owner": owner, "name": name, "number": input.number }),
            )
            .await?;
        target.found(to_viewer_permissions(&result))
    }

    /// `listReviewerCandidates`.
    pub async fn list_reviewer_candidates(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        query: Option<&str>,
    ) -> Result<PullRequestReviewerCandidateList, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "listReviewerCandidates").reserved();
        let result: ReviewerCandidatesResult = self
            .graphql(
                context,
                target,
                &documents::REVIEWER_CANDIDATES,
                json!({ "owner": owner, "name": name, "number": input.number, "query": query }),
            )
            .await?;
        target.found(to_reviewer_candidates(&result, query))
    }

    /// `setReviewerRequest`. `reviewers` holds each reviewer's id and kind.
    pub async fn set_reviewer_request(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        reviewers: &[(&str, &str)],
        requested: bool,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "setReviewerRequest";
        let (owner, name) = parse_repository_selector(&input.repository);
        let body = json_body(&input.cwd, OPERATION, &build_reviewer_request(reviewers))?;
        self.rest(
            context,
            GitHubRestInput {
                host: input.host.clone(),
                operation: OPERATION.to_string(),
                method: Some(if requested {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::DELETE
                }),
                path: format!(
                    "repos/{owner}/{name}/pulls/{}/requested_reviewers",
                    input.number
                ),
                body: Some(body),
                ..GitHubRestInput::default()
            },
        )
        .await?;
        Ok(())
    }

    /// `listLabelCandidates`.
    pub async fn list_label_candidates(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<PullRequestLabelCandidateList, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "listLabelCandidates").reserved();
        let result: LabelCandidatesResult = self
            .graphql(
                context,
                target,
                &documents::LABEL_CANDIDATES,
                json!({ "owner": owner, "name": name, "number": input.number }),
            )
            .await?;
        target.found(to_label_candidates(&result))
    }

    /// `listRepositoryLabels`. `input.number` is not read.
    pub async fn list_repository_labels(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        query: Option<&str>,
    ) -> Result<GitHubRepositoryLabels, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "listRepositoryLabels").reserved();
        let result: RepositoryLabelsResult = self
            .graphql(
                context,
                target,
                &documents::REPOSITORY_LABELS,
                json!({ "owner": owner, "name": name, "query": query }),
            )
            .await?;
        target.found(to_repository_labels(&result))
    }

    /// `searchRepositoryAuthors`. `input.number` is not read.
    pub async fn search_repository_authors(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        query: Option<&str>,
    ) -> Result<GitHubRepositoryAuthors, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, "searchRepositoryAuthors").reserved();
        let result: RepositoryAuthorsResult = self
            .graphql(
                context,
                target,
                &documents::REPOSITORY_AUTHORS,
                json!({ "owner": owner, "name": name, "query": query }),
            )
            .await?;
        target.found(to_repository_authors(&result))
    }

    /// `searchRepositoryReferences`. `input.number` is not read.
    pub async fn search_repository_references(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        query: Option<&str>,
    ) -> Result<GitHubRepositoryReferences, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let parsed = query
            .filter(|query| !query.is_empty() && query.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|query| query.parse::<u64>().ok())
            .unwrap_or_default();
        // GraphQL validates `$number: Int!` even when `@include` skips the lookup.
        let exact = parsed > 0 && parsed <= 2_147_483_647;
        let target = Target::of(input, "searchRepositoryReferences").reserved();
        let search = |lookup: bool| {
            let variables = json!({
                "owner": owner,
                "name": name,
                "q": reference_search_query(&input.repository, query),
                "number": if lookup { parsed } else { 0 },
                "exact": lookup,
            });
            async move {
                self.call::<RepositoryReferencesResult>(
                    context,
                    target,
                    &documents::REPOSITORY_REFERENCES,
                    variables,
                )
                .await
            }
        };
        let result = match search(exact).await {
            // A missing number fails the whole query, which would discard the search results.
            Err(GitHubGraphQlError::Client(error)) if exact && is_not_found_only(&error) => {
                search(false).await
            }
            answer => answer,
        };
        let result = result.map_err(|error| target.settle(error))?;
        Ok(to_repository_references(&result))
    }

    /// `setLabels`.
    pub async fn set_labels(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        labels: &[String],
        applied: bool,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "setLabels";
        let (owner, name) = parse_repository_selector(&input.repository);
        let issue = format!("repos/{owner}/{name}/issues/{}/labels", input.number);
        let request =
            |method: reqwest::Method, path: String, body: Option<Value>| GitHubRestInput {
                host: input.host.clone(),
                operation: OPERATION.to_string(),
                method: Some(method),
                path,
                body,
                ..GitHubRestInput::default()
            };
        if applied {
            let body = json_body(&input.cwd, OPERATION, &build_label_request(labels))?;
            self.rest(context, request(reqwest::Method::POST, issue, Some(body)))
                .await?;
            return Ok(());
        }
        for label in labels {
            let path = format!("{issue}/{}", encode_uri_component(label));
            self.rest(context, request(reqwest::Method::DELETE, path, None))
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "non_merge_commit_ids_tests.rs"]
mod tests;

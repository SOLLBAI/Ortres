//! `GitHubPullRequestApi.ts` lines 317–866: the error union, what the reads share and the shapes
//! of the service.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use serde_json::Value;

use super::{
    GitHubBranchDeletionRefusedError, GitHubDiffCommitError, GitHubDiffCursorError,
    GitHubDiffFileContentsUnavailableError, GitHubDiffRevisionsUnavailableError,
    GitHubPullRequestReadError, GitHubRepositorySelectorError, GitHubSubjectScopeError,
    GitHubViewerLoginUnavailableError, GitHubWorkflowApprovalHeadChangedError,
    GitHubWorkflowApprovalHeadUnavailableError, GitHubWorkflowApprovalRefusedError,
};
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlError, GraphQlClientError, GraphQlErrorReason,
};
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiError;
use crate::server_git_hub_pull_request_json_review_events::GitHubWorkflowRunApproval;
use crate::server_git_hub_pull_request_json_unset_timestamp::GitHubPullRequestListItem;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestInvolvement, PullRequestListFilters, PullRequestListState,
    PullRequestMergeMethod, PullRequestStackHead, PullRequestUpdateMethod,
};
use crate::server_pull_request_provider::{
    ProviderAcrossListCursor, ProviderListCursor, PullRequestOmittedFileStat,
};

/// `GitHubStackActionError`, as `runGitHubStackAction` of `githubStackActions.ts` raises it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubStackActionError {
    pub tag: &'static str,
    pub message: String,
}

/// `GitHubPullRequestApiError`.
#[derive(Debug, Clone, PartialEq)]
pub enum GitHubPullRequestApiError {
    BranchDeletionRefused(GitHubBranchDeletionRefusedError),
    StackAction(GitHubStackActionError),
    /// `GitHubApiError`, with `SourceControlRateLimitPausedError`.
    Api(GitHubApiError),
    Read(GitHubPullRequestReadError),
    DiffCursor(GitHubDiffCursorError),
    DiffCommit(GitHubDiffCommitError),
    DiffRevisionsUnavailable(GitHubDiffRevisionsUnavailableError),
    DiffFileContentsUnavailable(GitHubDiffFileContentsUnavailableError),
    RepositorySelector(GitHubRepositorySelectorError),
    SubjectScope(GitHubSubjectScopeError),
    WorkflowApprovalRefused(GitHubWorkflowApprovalRefusedError),
    WorkflowApprovalHeadUnavailable(GitHubWorkflowApprovalHeadUnavailableError),
    WorkflowApprovalHeadChanged(GitHubWorkflowApprovalHeadChangedError),
    ViewerLoginUnavailable(GitHubViewerLoginUnavailableError),
}

impl GitHubPullRequestApiError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::BranchDeletionRefused(_) => "GitHubBranchDeletionRefusedError",
            Self::StackAction(error) => error.tag,
            Self::Api(error) => error.tag(),
            Self::Read(_) => "GitHubPullRequestReadError",
            Self::DiffCursor(_) => "GitHubDiffCursorError",
            Self::DiffCommit(_) => "GitHubDiffCommitError",
            Self::DiffRevisionsUnavailable(_) => "GitHubDiffRevisionsUnavailableError",
            Self::DiffFileContentsUnavailable(_) => "GitHubDiffFileContentsUnavailableError",
            Self::RepositorySelector(_) => "GitHubRepositorySelectorError",
            Self::SubjectScope(_) => "GitHubSubjectScopeError",
            Self::WorkflowApprovalRefused(_) => "GitHubWorkflowApprovalRefusedError",
            Self::WorkflowApprovalHeadUnavailable(_) => {
                "GitHubWorkflowApprovalHeadUnavailableError"
            }
            Self::WorkflowApprovalHeadChanged(_) => "GitHubWorkflowApprovalHeadChangedError",
            Self::ViewerLoginUnavailable(_) => "GitHubViewerLoginUnavailableError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::BranchDeletionRefused(error) => error.message(),
            Self::StackAction(error) => error.message.clone(),
            Self::Api(error) => error.message(),
            Self::Read(error) => error.message(),
            Self::DiffCursor(error) => error.message(),
            Self::DiffCommit(error) => error.message(),
            Self::DiffRevisionsUnavailable(error) => error.message(),
            Self::DiffFileContentsUnavailable(error) => error.message(),
            Self::RepositorySelector(error) => error.message(),
            Self::SubjectScope(error) => error.message(),
            Self::WorkflowApprovalRefused(error) => error.message(),
            Self::WorkflowApprovalHeadUnavailable(error) => error.message(),
            Self::WorkflowApprovalHeadChanged(error) => error.message(),
            Self::ViewerLoginUnavailable(error) => error.message(),
        }
    }
}

impl std::fmt::Display for GitHubPullRequestApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitHubPullRequestApiError {}

macro_rules! from_error {
    ($($source:ty => $variant:ident),* $(,)?) => {
        $(impl From<$source> for GitHubPullRequestApiError {
            fn from(error: $source) -> Self {
                Self::$variant(error)
            }
        })*
    };
}

from_error!(
    GitHubBranchDeletionRefusedError => BranchDeletionRefused,
    GitHubStackActionError => StackAction,
    GitHubApiError => Api,
    GitHubPullRequestReadError => Read,
    GitHubDiffCursorError => DiffCursor,
    GitHubDiffCommitError => DiffCommit,
    GitHubDiffRevisionsUnavailableError => DiffRevisionsUnavailable,
    GitHubDiffFileContentsUnavailableError => DiffFileContentsUnavailable,
    GitHubRepositorySelectorError => RepositorySelector,
    GitHubSubjectScopeError => SubjectScope,
    GitHubWorkflowApprovalRefusedError => WorkflowApprovalRefused,
    GitHubWorkflowApprovalHeadUnavailableError => WorkflowApprovalHeadUnavailable,
    GitHubWorkflowApprovalHeadChangedError => WorkflowApprovalHeadChanged,
    GitHubViewerLoginUnavailableError => ViewerLoginUnavailable,
);

/// `isGitHubServerError`.
pub(super) fn is_git_hub_server_error(error: &GitHubPullRequestApiError) -> bool {
    matches!(
        error,
        GitHubPullRequestApiError::Api(GitHubApiError::Response(error)) if error.status >= 500
    )
}

/// `isMissingPullRef`.
pub(super) fn is_missing_pull_ref(error: &Value) -> bool {
    error["type"] == "NOT_FOUND"
        && error["path"].as_array().is_some_and(|path| {
            path.iter()
                .map(Value::as_str)
                .eq(["repository", "pullRequest", "baseRef", "compare"].map(Some))
        })
}

/// `isRefusedRequestedReviewersOnly`.
pub(super) fn is_refused_requested_reviewers_only(error: &GitHubGraphQlError) -> bool {
    let GitHubGraphQlError::Client(GraphQlClientError {
        reason:
            GraphQlErrorReason::ResponseError {
                errors,
                status: 200,
                ..
            },
        ..
    }) = error
    else {
        return false;
    };
    // A missing pull ref can come along; the retried read tolerates it.
    errors.iter().all(|error| {
        is_missing_pull_ref(error)
            || (error["type"] == "FORBIDDEN"
                && error["path"].as_array().is_some_and(|path| {
                    path.len() == 6
                        && path[0] == "repository"
                        && path[1] == "pullRequest"
                        && path[2] == "reviewRequests"
                        && path[3] == "nodes"
                        && path[4].as_u64().is_some()
                        && path[5] == "requestedReviewer"
                }))
    })
}

/// `isMissingPullRefOnly`: the data such an answer still carries.
///
/// GitHub can lack `refs/pull/<number>/head` for a pull request it otherwise answers, and then
/// fails only the comparison against it. The rest of that answer stands, its comparison unknown.
pub(super) fn is_missing_pull_ref_only(error: &GraphQlErrorReason) -> Option<&Value> {
    let GraphQlErrorReason::ResponseError {
        errors,
        data,
        status: 200,
        ..
    } = error
    else {
        return None;
    };
    errors
        .iter()
        .all(is_missing_pull_ref)
        .then_some(data.as_ref()?)
}

/// A large pull request can produce a multi-megabyte patch; past this it is truncated.
pub(super) const DIFF_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub(super) const WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
// Withheld files are mostly minified bundles; megabyte lines would freeze the client's layout.
pub(super) const WITHHELD_FILE_MAX_LINE_LENGTH: usize = 1_000;
pub(super) const DIFF_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const DIFF_FILE_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// `LIST_STATES`.
pub(super) fn list_states(state: &str) -> &'static [&'static str] {
    match state {
        "open" => &["OPEN"],
        "closed" => &["CLOSED", "MERGED"],
        "merged" => &["MERGED"],
        _ => &["OPEN", "CLOSED", "MERGED"],
    }
}

/// `GitHubPullRequestListPage`.
pub(super) struct GitHubPullRequestListPage<Item = GitHubPullRequestListItem> {
    pub items: Vec<Item>,
    pub raw_count: usize,
    pub end_cursor: Option<String>,
}

/// What `collect` answers with.
pub(super) struct Collected<Item> {
    pub items: Vec<Item>,
    pub raw_count: usize,
    pub truncated: bool,
}

/// `collect`. Pages of up to a hundred until `rows` have arrived or GitHub has no more. Each page
/// asks for only the rows still missing, so the last one does not overshoot.
pub(super) async fn collect<Item, E, Reading>(
    rows: usize,
    mut page: impl FnMut(Option<String>, usize) -> Reading,
) -> Result<Collected<Item>, E>
where
    Reading: Future<Output = Result<GitHubPullRequestListPage<Item>, E>>,
{
    let mut items = Vec::new();
    let mut raw_count = 0;
    let mut seen = HashSet::new();
    let mut after: Option<String> = None;
    let mut truncated = false;
    loop {
        let read = page(after.take(), rows.saturating_sub(raw_count)).await?;
        raw_count += read.raw_count;
        items.extend(read.items);
        let Some(next) = read.end_cursor else { break };
        // `truncated` also covers a cursor GitHub repeated before `rows` arrived.
        if seen.contains(&next) || raw_count >= rows {
            truncated = true;
            break;
        }
        seen.insert(next.clone());
        after = Some(next);
    }
    Ok(Collected {
        items,
        raw_count,
        truncated,
    })
}

pub(super) const PULL_REQUEST_FALLBACK_MAX_ROWS: usize = 1_000;

// Larger pages make GitHub drop patches and report those files as 0/0.
pub(super) const DIFF_FILES_PAGE_SIZE: usize = 30;
pub(super) const FILES_VIEWED_MAX_PAGES: usize = 5;
pub(super) const FILES_VIEWED_PER_REQUEST: usize = 100;

pub const NODE_ID_CACHE_CAPACITY: usize = 128;

pub(super) const REVIEW_THREAD_PAGES: usize = 10;

pub(super) const CHECK_CONTEXT_PAGES: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestListBatch {
    pub items: Vec<GitHubPullRequestListItem>,
    pub truncated: bool,
    /// False for unsearchable pages returned in `gh` order.
    pub continues: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullRequestStat {
    pub repository: String,
    pub number: u64,
    pub additions: i64,
    pub deletions: i64,
}

/// Four parallel batches of 25 took ~2.1s; one batch of 100 took ~5.2s.
pub(super) const STAT_ALIASES_PER_REQUEST: usize = 25;
// Cache checks stagger reads across scheduler ticks; allow time to batch.
pub(super) const SUMMARY_BATCH_WINDOW: Duration = Duration::from_millis(10);

/// A row of `searchPullRequests`: the listed item with its repository.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestSearchItem {
    pub item: GitHubPullRequestListItem,
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestSearchBatch {
    pub items: Vec<GitHubPullRequestSearchItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestDiffSlice {
    pub patch: String,
    /// Hunks were withheld within this slice.
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub omitted_file_stats: Option<Vec<PullRequestOmittedFileStat>>,
    pub withheld_files_readable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestFilesViewed<File> {
    pub files: Vec<File>,
    pub truncated: bool,
}

/// The pull request a method names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestInput {
    pub cwd: String,
    pub repository: String,
    pub host: String,
    pub number: u64,
}

#[derive(Debug, Clone)]
pub struct ListPullRequestsInput {
    pub cwd: String,
    pub repository: String,
    pub host: String,
    pub state: PullRequestListState,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

#[derive(Debug, Clone)]
pub struct SearchPullRequestsInput {
    pub cwd: String,
    pub host: String,
    pub repositories: Vec<String>,
    pub state: PullRequestListState,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderAcrossListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

/// A repository and number of `listPullRequestStats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestKey {
    pub repository: String,
    pub number: u64,
}

#[derive(Debug, Clone)]
pub struct WorkflowRunsInput {
    pub pull_request: PullRequestInput,
    pub head_sha: String,
    pub head_branch: String,
    pub head_repository_owner: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffChangeType {
    Change,
    RenamePure,
    RenameChanged,
    New,
    Deleted,
}

#[derive(Debug, Clone)]
pub struct DiffInput {
    pub pull_request: PullRequestInput,
    pub cursor: Option<String>,
    pub commit: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiffFileContentsInput {
    pub pull_request: PullRequestInput,
    pub commit: Option<String>,
    pub change_type: DiffChangeType,
    pub old_path: String,
    pub new_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFileContents {
    pub old_contents: String,
    pub new_contents: String,
}

#[derive(Debug, Clone)]
pub struct RunPullRequestActionInput {
    pub pull_request: PullRequestInput,
    pub action: PullRequestAction,
    pub stack_number: Option<u64>,
    pub expected_stack_heads: Option<Vec<PullRequestStackHead>>,
    pub expected_head_sha: Option<String>,
    pub remove_agent_credits_on_merge: Option<bool>,
    pub merge_method: Option<PullRequestMergeMethod>,
    pub update_method: Option<PullRequestUpdateMethod>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdatePullRequestInput {
    pub pull_request: PullRequestInput,
    pub maintainer_can_modify: Option<bool>,
    pub title: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestCommentKind {
    IssueComment,
    ReviewComment,
}

/// What `listUnfinishedWorkflowRuns` and `listWorkflowRunsRequiringApproval` answer with.
pub type WorkflowRunApprovals = Vec<GitHubWorkflowRunApproval>;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod collect_tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn asks_only_for_the_rows_still_missing_and_stops_at_a_repeated_cursor() {
        let mut asked = Vec::new();
        let read = collect(30, |after, rows| {
            asked.push((after, rows));
            std::future::ready(Ok::<_, ()>(GitHubPullRequestListPage {
                items: vec![rows],
                raw_count: 10,
                end_cursor: Some("same".to_string()),
            }))
        })
        .await
        .unwrap();
        assert_eq!(asked, [(None, 30), (Some("same".to_string()), 20)]);
        assert_eq!((read.raw_count, read.truncated), (20, true));
    }
}

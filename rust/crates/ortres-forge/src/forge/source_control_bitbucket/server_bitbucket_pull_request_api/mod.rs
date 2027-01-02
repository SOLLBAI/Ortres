#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]
// Variants are named after the TS error classes.
#![allow(clippy::enum_variant_names)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketPullRequestApi.ts` lines
//! 1–312: the errors, bounds, the `BitbucketPullRequestApi` service and the path helpers. Every
//! method also takes the references its requests read (`BitbucketRequestContext`).

use std::collections::HashMap;
use std::time::Duration;

use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::forge::source_control_bitbucket::server_bitbucket_api::BitbucketApiError;
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::BitbucketRequestContext;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::BitbucketPullRequest;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pipeline_json::{
    BitbucketPipeline, BitbucketPipelineStep,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pull_request_json::BitbucketDiffStat;
use crate::forge::source_control_github::server_git_hub_credentials::BoxFuture;
use crate::server_pull_request_checks::PullRequestCheck;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestListState, PullRequestMergeMethod, PullRequestReviewCommentDraft,
    PullRequestReviewVerdict, PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    ProviderListCursor, PullRequestComment, PullRequestCommit, PullRequestReviewThread,
};

/// `BitbucketPullRequestApiError`.
#[derive(Debug, Clone, PartialEq)]
pub enum BitbucketPullRequestApiError {
    BitbucketApiError(BitbucketApiError),
    BitbucketPullRequestReadError { operation: String, cause: Value },
    BitbucketViewerUnavailableError,
    BitbucketRepositoryUnsupportedError { repository: String },
    BitbucketDiffCommitError,
}

impl From<BitbucketApiError> for BitbucketPullRequestApiError {
    fn from(error: BitbucketApiError) -> Self {
        Self::BitbucketApiError(error)
    }
}

impl BitbucketPullRequestApiError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::BitbucketApiError(error) => error.tag(),
            Self::BitbucketPullRequestReadError { .. } => "BitbucketPullRequestReadError",
            Self::BitbucketViewerUnavailableError => "BitbucketViewerUnavailableError",
            Self::BitbucketRepositoryUnsupportedError { .. } => {
                "BitbucketRepositoryUnsupportedError"
            }
            Self::BitbucketDiffCommitError => "BitbucketDiffCommitError",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::BitbucketApiError(error) => error.detail(),
            Self::BitbucketPullRequestReadError { operation, .. } => {
                format!("Bitbucket returned an unreadable {operation} response.")
            }
            Self::BitbucketViewerUnavailableError => {
                "Bitbucket returned no account name for the configured credentials.".to_string()
            }
            Self::BitbucketRepositoryUnsupportedError { .. } => {
                "A Bitbucket repository is addressed as workspace/repository.".to_string()
            }
            Self::BitbucketDiffCommitError => "The named commit was not a commit sha.".to_string(),
        }
    }

    pub fn message(&self) -> String {
        let operation = match self {
            Self::BitbucketApiError(error) => return error.message(),
            Self::BitbucketPullRequestReadError { operation, .. } => operation,
            Self::BitbucketViewerUnavailableError => "getViewer",
            Self::BitbucketRepositoryUnsupportedError { .. } => "resolveRepository",
            Self::BitbucketDiffCommitError => "getPullRequestDiff",
        };
        format!("Bitbucket failed in {operation}: {}", self.detail())
    }
}

impl std::fmt::Display for BitbucketPullRequestApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for BitbucketPullRequestApiError {}

pub fn is_repository_permission_unavailable_error(error: &BitbucketPullRequestApiError) -> bool {
    matches!(
        error,
        BitbucketPullRequestApiError::BitbucketApiError(
            BitbucketApiError::BitbucketResponseError {
                status: 403 | 404 | 410,
                ..
            }
        )
    )
}

/// A pipeline step's log may hold the whole step output, so it reads up to this much.
pub const CHECK_LOG_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const PIPELINE_STEPS_PAGE_SIZE: usize = 100;
/// A pipeline keeps one log per step; these many failed ones fit a reply.
pub const MAX_STEP_LOGS: usize = 3;

/// Requests above this size return an empty page without an error.
pub const MAX_PAGE_SIZE: usize = 50;
pub const MAX_LIST_PAGES: usize = 10;
pub const CONVERSATION_PAGE_SIZE: usize = 50;
pub const CONVERSATION_PAGES: usize = 10;
pub const DIFF_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Must expire before the caller's version cache so refreshes reach Bitbucket.
pub const REVISION_PATCH_TTL: Duration = Duration::from_secs(5);
pub const REVISION_PATCH_CAPACITY: usize = 16;

pub fn encode_revision_key(repository: &str, number: i64) -> String {
    Value::from(vec![Value::from(repository), Value::from(number)]).to_string()
}

#[derive(Debug, Clone)]
pub struct BitbucketPullRequestBatch {
    pub items: Vec<BitbucketPullRequest>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ListPullRequestsInput {
    pub repository: String,
    pub state: PullRequestListState,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderListCursor>,
    /// Matched against the login a row shows, which is the nickname or else the display name.
    pub author: Option<String>,
    pub draft: Option<bool>,
}

/// The input that names one repository.
#[derive(Debug, Clone, Default)]
pub struct RepositoryInput {
    pub repository: String,
}

/// The input that names one pull request.
#[derive(Debug, Clone, Default)]
pub struct PullRequestInput {
    pub repository: String,
    pub number: i64,
}

#[derive(Debug, Clone, Default)]
pub struct GetPullRequestDiffInput {
    pub repository: String,
    pub number: i64,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketPullRequestDiff {
    pub patch: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GetFileRevisionsInput {
    pub repository: String,
    pub number: i64,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketFileRevisions {
    pub revisions: HashMap<String, String>,
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct BitbucketCommentList {
    pub comments: Vec<PullRequestComment>,
    pub threads: Vec<PullRequestReviewThread>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SetReviewerRequestInput {
    pub repository: String,
    pub number: i64,
    /// Each reviewer's `id`.
    pub reviewers: Vec<String>,
    pub requested: bool,
}

#[derive(Debug, Clone)]
pub struct RunActionInput {
    pub repository: String,
    pub number: i64,
    pub action: PullRequestAction,
    pub merge_method: Option<PullRequestMergeMethod>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateChangeRequestInput {
    pub repository: String,
    pub number: i64,
    pub title: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CommentInput {
    pub repository: String,
    pub number: i64,
    pub body: String,
}

/// The input of `updateComment` and `replyToComment`.
#[derive(Debug, Clone, Default)]
pub struct CommentOnCommentInput {
    pub repository: String,
    pub number: i64,
    pub comment_id: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct SubmitReviewInput {
    pub repository: String,
    pub number: i64,
    pub verdict: PullRequestReviewVerdict,
    pub body: String,
    pub comments: Vec<PullRequestReviewCommentDraft>,
}

#[derive(Debug, Clone, Default)]
pub struct SetCommentResolutionInput {
    pub repository: String,
    pub number: i64,
    pub comment_id: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PipelineInput {
    pub repository: String,
    pub build_number: String,
}

#[derive(Debug, Clone, Default)]
pub struct PipelineUuidInput {
    pub repository: String,
    pub pipeline_uuid: String,
}

#[derive(Debug, Clone, Default)]
pub struct PipelineStepLogInput {
    pub repository: String,
    pub pipeline_uuid: String,
    pub step_uuid: String,
}

#[derive(Debug, Clone, Default)]
pub struct PipelineRerunInput {
    pub repository: String,
    pub body: Value,
}

#[derive(Debug, Clone, Default)]
pub struct BitbucketStepLog {
    pub body: String,
    pub truncated: bool,
}

pub type Answer<'a, T> = BoxFuture<'a, Result<T, BitbucketPullRequestApiError>>;

/// `BitbucketPullRequestApi`.
pub trait BitbucketPullRequestApi: Send + Sync {
    fn get_viewer<'a>(&'a self, context: &'a BitbucketRequestContext) -> Answer<'a, String>;

    fn list_pull_requests<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: ListPullRequestsInput,
    ) -> Answer<'a, BitbucketPullRequestBatch>;

    fn get_pull_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketPullRequest>;

    fn get_repository_permission<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: RepositoryInput,
    ) -> Answer<'a, bool>;

    fn get_pull_request_diff<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: GetPullRequestDiffInput,
    ) -> Answer<'a, BitbucketPullRequestDiff>;

    fn get_diff_stat<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketDiffStat>;

    /// Truncated patches cannot identify absent paths as deleted.
    fn get_file_revisions<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: GetFileRevisionsInput,
    ) -> Answer<'a, BitbucketFileRevisions>;

    fn get_mergeability<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, String>;

    fn list_comments<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, BitbucketCommentList>;

    fn list_commits<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, Vec<PullRequestCommit>>;

    fn list_checks<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, Vec<PullRequestCheck>>;

    fn get_pipeline<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineInput,
    ) -> Answer<'a, BitbucketPipeline>;

    fn list_pipeline_steps<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineUuidInput,
    ) -> Answer<'a, Vec<BitbucketPipelineStep>>;

    fn read_pipeline_step_log<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineStepLogInput,
    ) -> Answer<'a, BitbucketStepLog>;

    fn rerun_pipeline<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PipelineRerunInput,
    ) -> Answer<'a, ()>;

    fn list_reviewer_candidates<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: PullRequestInput,
    ) -> Answer<'a, PullRequestReviewerCandidateList>;

    fn set_reviewer_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SetReviewerRequestInput,
    ) -> Answer<'a, ()>;

    fn run_action<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: RunActionInput,
    ) -> Answer<'a, Option<BitbucketPullRequest>>;

    fn update_change_request<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: UpdateChangeRequestInput,
    ) -> Answer<'a, ()>;

    fn comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentInput,
    ) -> Answer<'a, ()>;

    fn update_comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentOnCommentInput,
    ) -> Answer<'a, ()>;

    fn submit_review<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SubmitReviewInput,
    ) -> Answer<'a, ()>;

    fn reply_to_comment<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: CommentOnCommentInput,
    ) -> Answer<'a, ()>;

    fn set_comment_resolution<'a>(
        &'a self,
        context: &'a BitbucketRequestContext,
        input: SetCommentResolutionInput,
    ) -> Answer<'a, ()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySegments {
    pub workspace: String,
    pub slug: String,
}

pub fn repository_segments(
    repository: &str,
) -> Result<RepositorySegments, BitbucketPullRequestApiError> {
    let segments: Vec<&str> = repository
        .split('/')
        .map(js_trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    match segments.as_slice() {
        [workspace, slug] => Ok(RepositorySegments {
            workspace: (*workspace).to_string(),
            slug: (*slug).to_string(),
        }),
        _ => Err(
            BitbucketPullRequestApiError::BitbucketRepositoryUnsupportedError {
                repository: repository.to_string(),
            },
        ),
    }
}

pub fn repository_path_of(segments: &RepositorySegments) -> String {
    format!(
        "/repositories/{}/{}",
        encode_uri_component(&segments.workspace),
        encode_uri_component(&segments.slug)
    )
}

/// `state` is one of the four `PullRequestListState` values.
pub fn state_params(state: &str) -> &'static [&'static str] {
    match state {
        "open" => &["OPEN"],
        "merged" => &["MERGED"],
        "closed" => &["DECLINED", "SUPERSEDED"],
        _ => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
    }
}

pub mod search_filter;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_bitbucket::server_bitbucket_api::BitbucketApiOperation;

    #[test]
    fn errors_carry_the_typescript_messages() {
        for (error, message) in [
            (
                BitbucketPullRequestApiError::BitbucketPullRequestReadError {
                    operation: "getViewer".to_string(),
                    cause: Value::Null,
                },
                "Bitbucket failed in getViewer: Bitbucket returned an unreadable getViewer response.",
            ),
            (
                BitbucketPullRequestApiError::BitbucketViewerUnavailableError,
                "Bitbucket failed in getViewer: Bitbucket returned no account name for the configured credentials.",
            ),
            (
                BitbucketPullRequestApiError::BitbucketRepositoryUnsupportedError {
                    repository: "a".to_string(),
                },
                "Bitbucket failed in resolveRepository: A Bitbucket repository is addressed as workspace/repository.",
            ),
            (
                BitbucketPullRequestApiError::BitbucketDiffCommitError,
                "Bitbucket failed in getPullRequestDiff: The named commit was not a commit sha.",
            ),
        ] {
            assert_eq!(error.message(), message);
        }
    }

    #[test]
    fn only_a_refused_missing_or_gone_permission_read_is_unavailable() {
        for (status, unavailable) in [
            (403, true),
            (404, true),
            (410, true),
            (401, false),
            (500, false),
        ] {
            let error =
                BitbucketPullRequestApiError::from(BitbucketApiError::BitbucketResponseError {
                    operation: BitbucketApiOperation::Request,
                    status,
                    response_body_length: 0,
                    retry_at: None,
                    user_facing_detail: None,
                });
            assert_eq!(
                is_repository_permission_unavailable_error(&error),
                unavailable,
                "{status}"
            );
        }
    }

    #[test]
    fn addresses_a_repository_as_workspace_and_slug() {
        let segments = repository_segments(" team / my repo ").unwrap();
        assert_eq!(
            repository_path_of(&segments),
            "/repositories/team/my%20repo"
        );
        for repository in ["team", "a/b/c", ""] {
            assert!(repository_segments(repository).is_err(), "{repository}");
        }
    }

    #[test]
    fn asks_for_every_state_a_listing_covers() {
        assert_eq!(state_params("open"), ["OPEN"]);
        assert_eq!(state_params("merged"), ["MERGED"]);
        assert_eq!(state_params("closed"), ["DECLINED", "SUPERSEDED"]);
        assert_eq!(
            state_params("all"),
            ["OPEN", "MERGED", "DECLINED", "SUPERSEDED"]
        );
        assert_eq!(encode_revision_key("a/b", 4), r#"["a/b",4]"#);
    }
}

//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsPullRequestCli.ts`,
//! lines 1-315: the errors, the limits, the service and the `az` argument builders.
//!
//! `Context.Service` is a trait here; `make`, in `is_reviewer_name`, implements it.
#![allow(dead_code)]

pub mod is_reviewer_name;
/// `AzureDevOpsPullRequestProvider.ts`, the operations over this CLI.
pub mod provider;

use std::sync::LazyLock;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use regex::Regex;

use super::server_azure_dev_ops_cli::AzureDevOpsCliError;
use super::server_azure_dev_ops_pull_request_json::decode_pull_request_list_json::{
    AzureDevOpsChangeEntry, AzureDevOpsItemContent, AzureDevOpsIteration, AzureDevOpsPolicyChecks,
};
use super::server_azure_dev_ops_pull_request_json::{
    AzureDevOpsPullRequest, AzureDevOpsRepositoryLocation, PullRequestLabel,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestInvolvement, PullRequestMergeMethod,
};
use crate::server_pull_request_provider::{ProviderListCursor, PullRequestComment};

/// `AzureDevOpsPullRequestCliError`. The TS `command` field is always `az`.
#[derive(Debug, Clone, PartialEq)]
pub enum AzureDevOpsPullRequestCliError {
    Cli(AzureDevOpsCliError),
    /// `AzureDevOpsPullRequestReadError`.
    Read {
        cwd: String,
        operation: String,
        cause: String,
    },
    /// `AzureDevOpsPullRequestIncompleteError`.
    Incomplete {
        cwd: String,
        number: i64,
    },
    /// `AzureDevOpsReviewerNameError`.
    ReviewerName {
        cwd: String,
    },
    /// `AzureDevOpsViewerUnavailableError`.
    ViewerUnavailable {
        cwd: String,
    },
}

impl AzureDevOpsPullRequestCliError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Cli(error) => error.tag(),
            Self::Read { .. } => "AzureDevOpsPullRequestReadError",
            Self::Incomplete { .. } => "AzureDevOpsPullRequestIncompleteError",
            Self::ReviewerName { .. } => "AzureDevOpsReviewerNameError",
            Self::ViewerUnavailable { .. } => "AzureDevOpsViewerUnavailableError",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Cli(error) => error.detail(),
            Self::Read { operation, .. } => {
                format!("Azure CLI returned an unreadable {operation} response.")
            }
            Self::Incomplete { .. } => {
                "Azure DevOps returned no branch or link for the pull request.".to_string()
            }
            Self::ReviewerName { .. } => {
                "A reviewer is named by an email address or an identity id.".to_string()
            }
            Self::ViewerUnavailable { .. } => {
                "Azure CLI could not name the signed-in account. Run `az login` and retry."
                    .to_string()
            }
        }
    }

    pub fn message(&self) -> String {
        let operation = match self {
            Self::Cli(error) => return error.message(),
            Self::Read { operation, .. } => operation,
            Self::Incomplete { .. } => "getPullRequest",
            Self::ReviewerName { .. } => "setPullRequestReviewers",
            Self::ViewerUnavailable { .. } => "getViewer",
        };
        format!("Azure CLI failed in {operation}: {}", self.detail())
    }
}

impl std::fmt::Display for AzureDevOpsPullRequestCliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AzureDevOpsPullRequestCliError {}

impl From<AzureDevOpsCliError> for AzureDevOpsPullRequestCliError {
    fn from(error: AzureDevOpsCliError) -> Self {
        Self::Cli(error)
    }
}

pub const REST_API_VERSION: &str = "7.1";
pub const PULL_REQUEST_LIST_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// A 2,000-file page exceeds the default 1 MiB output budget.
pub const CHANGE_ENTRIES_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// JSON escaping and base64 can exceed the decoded file's size.
pub const ITEM_CONTENT_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// A larger batch is left to per-file reads rather than held in memory at once.
pub const BLOB_ARCHIVE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Matches what a per-file read could carry.
pub const BLOB_MAX_BYTES: usize = ITEM_CONTENT_MAX_OUTPUT_BYTES;
/// Blobs past this, together, are left to per-file reads, which hold a few at a time.
pub const BLOB_BATCH_MAX_BYTES: usize = 16 * 1024 * 1024;
pub static BLOB_ID: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("^[0-9a-fA-F]{40}$").ok());
/// Review history is unpaged and independent of diff size.
pub const REVIEW_HISTORY_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub const POLICY_EVALUATIONS_PER_PAGE: usize = 100;
pub const MAX_POLICY_EVALUATIONS: usize = 1000;

/// Azure's iteration-change page limit.
pub const CHANGE_ENTRIES_PER_PAGE: usize = 2000;

/// Count raw entries, including folders and malformed rows.
pub const MAX_CHANGE_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, PartialEq)]
pub struct AzureDevOpsIterationChanges {
    pub changes: Vec<AzureDevOpsChangeEntry>,
    pub truncated: bool,
}

/// `PullRequestListState` of the contracts, which `ortres-types` does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestListState {
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListPullRequestsInput {
    pub cwd: String,
    pub repository: String,
    pub state: PullRequestListState,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    /// Matched by `--creator`, which takes the email a row shows as its login.
    pub author: Option<String>,
    /// Where to carry on from. Azure has no date filter for a pull request listing, so the only
    /// part of a cursor it can use is how many rows have already been handed over.
    pub cursor: Option<ProviderListCursor>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AzureDevOpsPullRequestPage {
    pub items: Vec<AzureDevOpsPullRequest>,
    pub truncated: bool,
    pub cursor_advance: usize,
}

/// A pull request in the repository Azure keeps it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedPullRequestInput {
    pub cwd: String,
    pub location: AzureDevOpsRepositoryLocation,
    pub number: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadItemContentInput {
    pub cwd: String,
    pub location: AzureDevOpsRepositoryLocation,
    pub path: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBlobsInput {
    pub cwd: String,
    pub location: AzureDevOpsRepositoryLocation,
    pub object_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPullRequestActionInput {
    pub cwd: String,
    pub number: i64,
    pub action: PullRequestAction,
    pub merge_method: Option<PullRequestMergeMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePullRequestInput {
    pub cwd: String,
    pub number: i64,
    pub title: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPullRequestReviewersInput {
    pub cwd: String,
    pub number: i64,
    pub reviewers: Vec<String>,
    pub requested: bool,
}

pub type CliFuture<'a, T> = BoxFuture<'a, Result<T, AzureDevOpsPullRequestCliError>>;

pub trait AzureDevOpsPullRequestCli: Send + Sync {
    fn get_viewer(&self, cwd: String) -> CliFuture<'_, String>;

    fn list_pull_requests(
        &self,
        input: ListPullRequestsInput,
    ) -> CliFuture<'_, AzureDevOpsPullRequestPage>;

    fn get_pull_request(&self, cwd: String, number: i64) -> CliFuture<'_, AzureDevOpsPullRequest>;

    /// Azure holds builds back on a draft, which reads the same as a build about to start.
    fn list_policy_checks(
        &self,
        cwd: String,
        number: i64,
        is_draft: bool,
    ) -> CliFuture<'_, AzureDevOpsPolicyChecks>;

    fn list_threads(
        &self,
        input: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<PullRequestComment>>;

    /// `az repos pr show` returns null labels, so the detail reads them here.
    fn list_labels(&self, input: LocatedPullRequestInput) -> CliFuture<'_, Vec<PullRequestLabel>>;

    fn list_iterations(
        &self,
        input: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<AzureDevOpsIteration>>;

    /// Changes cover the whole PR from its merge base.
    fn list_iteration_changes(
        &self,
        input: LocatedPullRequestInput,
        iteration_id: i64,
    ) -> CliFuture<'_, AzureDevOpsIterationChanges>;

    fn read_item_content(
        &self,
        input: ReadItemContentInput,
    ) -> CliFuture<'_, AzureDevOpsItemContent>;

    /// Many files in one `az` run, by blob id, keyed by lowercase id. A blob only Azure's item read
    /// decodes faithfully, or one too large to carry, is left out.
    fn read_blobs(
        &self,
        input: ReadBlobsInput,
    ) -> CliFuture<'_, IndexMap<String, AzureDevOpsItemContent>>;

    fn run_pull_request_action(
        &self,
        input: RunPullRequestActionInput,
    ) -> CliFuture<'_, Option<AzureDevOpsPullRequest>>;

    fn update_pull_request(&self, input: UpdatePullRequestInput) -> CliFuture<'_, ()>;

    fn set_pull_request_reviewers(&self, input: SetPullRequestReviewersInput) -> CliFuture<'_, ()>;
}

pub fn status_args(state: PullRequestListState) -> [&'static str; 2] {
    let status = match state {
        PullRequestListState::Open => "active",
        PullRequestListState::Merged => "completed",
        PullRequestListState::Closed => "abandoned",
        PullRequestListState::All => "all",
    };
    ["--status", status]
}

pub fn involvement_args(involvement: PullRequestInvolvement, viewer: &str) -> Vec<String> {
    let flag = match involvement {
        PullRequestInvolvement::Authored => "--creator",
        PullRequestInvolvement::Reviewing => "--reviewer",
        PullRequestInvolvement::All => return Vec::new(),
    };
    vec![flag.to_string(), viewer.to_string()]
}

/// Fails for an action Azure DevOps does not support, where the TS throws.
pub fn action_args(
    action: PullRequestAction,
    merge_method: Option<PullRequestMergeMethod>,
) -> Result<Vec<&'static str>, String> {
    let squash = if merge_method == Some(PullRequestMergeMethod::Squash) {
        "true"
    } else {
        "false"
    };
    let unsupported = |action: &str| {
        Err(format!(
            "Azure DevOps pull request action {action} is unsupported"
        ))
    };
    Ok(match action {
        PullRequestAction::Merge => vec!["--status", "completed", "--squash", squash],
        PullRequestAction::EnableAutoMerge if merge_method.is_none() => {
            vec!["--auto-complete", "true"]
        }
        PullRequestAction::EnableAutoMerge => {
            vec!["--auto-complete", "true", "--squash", squash]
        }
        PullRequestAction::DisableAutoMerge => vec!["--auto-complete", "false"],
        PullRequestAction::Ready => vec!["--draft", "false"],
        PullRequestAction::Draft => vec!["--draft", "true"],
        PullRequestAction::Close => vec!["--status", "abandoned"],
        PullRequestAction::UpdateBranch => Vec::new(),
        PullRequestAction::Reopen => vec!["--status", "active"],
        PullRequestAction::Revert => return unsupported("revert"),
        PullRequestAction::ApproveWorkflows => return unsupported("approve-workflows"),
        PullRequestAction::DeleteBranch => return unsupported("delete-branch"),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn errors_carry_the_typescript_tags_and_messages() {
        let cwd = || "/w".to_string();
        for (error, tag, message) in [
            (
                AzureDevOpsPullRequestCliError::Read {
                    cwd: cwd(),
                    operation: "listPolicyChecks".to_string(),
                    cause: "bad".to_string(),
                },
                "AzureDevOpsPullRequestReadError",
                "Azure CLI failed in listPolicyChecks: Azure CLI returned an unreadable listPolicyChecks response.",
            ),
            (
                AzureDevOpsPullRequestCliError::ViewerUnavailable { cwd: cwd() },
                "AzureDevOpsViewerUnavailableError",
                "Azure CLI failed in getViewer: Azure CLI could not name the signed-in account. Run `az login` and retry.",
            ),
            (
                AzureDevOpsPullRequestCliError::Incomplete {
                    cwd: cwd(),
                    number: 42,
                },
                "AzureDevOpsPullRequestIncompleteError",
                "Azure CLI failed in getPullRequest: Azure DevOps returned no branch or link for the pull request.",
            ),
            (
                AzureDevOpsPullRequestCliError::ReviewerName { cwd: cwd() },
                "AzureDevOpsReviewerNameError",
                "Azure CLI failed in setPullRequestReviewers: A reviewer is named by an email address or an identity id.",
            ),
        ] {
            assert_eq!(error.tag(), tag);
            assert_eq!(error.message(), message);
        }
    }

    #[test]
    fn maps_each_list_state_to_azures_status() {
        for (state, status) in [
            (PullRequestListState::Open, "active"),
            (PullRequestListState::Merged, "completed"),
            (PullRequestListState::Closed, "abandoned"),
            (PullRequestListState::All, "all"),
        ] {
            assert_eq!(status_args(state), ["--status", status]);
        }
    }

    #[test]
    fn names_the_viewer_only_for_their_own_involvement() {
        let args = |involvement| involvement_args(involvement, "ada@acme.test");
        assert_eq!(
            args(PullRequestInvolvement::Authored),
            ["--creator", "ada@acme.test"]
        );
        assert_eq!(
            args(PullRequestInvolvement::Reviewing),
            ["--reviewer", "ada@acme.test"]
        );
        assert!(args(PullRequestInvolvement::All).is_empty());
    }

    #[test]
    fn builds_the_arguments_of_each_action() {
        use PullRequestAction::*;
        let squash = Some(PullRequestMergeMethod::Squash);
        let merge = Some(PullRequestMergeMethod::Merge);
        for (action, method, expected) in [
            (
                Merge,
                squash,
                &["--status", "completed", "--squash", "true"][..],
            ),
            (Merge, None, &["--status", "completed", "--squash", "false"]),
            (EnableAutoMerge, None, &["--auto-complete", "true"]),
            (
                EnableAutoMerge,
                squash,
                &["--auto-complete", "true", "--squash", "true"],
            ),
            (
                EnableAutoMerge,
                merge,
                &["--auto-complete", "true", "--squash", "false"],
            ),
            (DisableAutoMerge, None, &["--auto-complete", "false"]),
            (Ready, None, &["--draft", "false"]),
            (Draft, None, &["--draft", "true"]),
            (Close, None, &["--status", "abandoned"]),
            (UpdateBranch, None, &[]),
            (Reopen, None, &["--status", "active"]),
        ] {
            assert_eq!(
                action_args(action, method).as_deref(),
                Ok(expected),
                "{action:?}"
            );
        }
        for (action, name) in [
            (Revert, "revert"),
            (ApproveWorkflows, "approve-workflows"),
            (DeleteBranch, "delete-branch"),
        ] {
            assert_eq!(
                action_args(action, None),
                Err(format!(
                    "Azure DevOps pull request action {name} is unsupported"
                ))
            );
        }
    }

    #[test]
    fn blob_ids_are_forty_hex_digits() {
        let is_blob_id = |id: &str| BLOB_ID.as_ref().unwrap().is_match(id);
        assert!(is_blob_id(&"aF".repeat(20)));
        assert!(!is_blob_id(&"a".repeat(39)));
        assert!(!is_blob_id(&"g".repeat(40)));
    }
}

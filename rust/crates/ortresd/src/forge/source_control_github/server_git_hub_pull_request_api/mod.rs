#![allow(dead_code)]
//! Shared errors for `GitHubPullRequestApi.ts` (lines 1–316).

use std::fmt;

mod check_log_max_bytes;
mod git_hub_pull_request_api_error;
mod non_merge_commit_ids;
mod pull_request_graphql;
mod simple_action_mutations;
mod stack_number;
mod subject_belongs_to_pull_request;
mod target;
#[allow(unused_imports)]
pub(crate) use pull_request_graphql::{Selection, Template};
#[allow(unused_imports)]
pub(crate) use simple_action_mutations::aliased_in_chunks;
#[cfg(test)]
#[path = "support_tests.rs"]
pub(crate) mod test_support;

#[allow(unused_imports)]
pub use check_log_max_bytes::{
    GitHubPullRequestApi, GitHubPullRequestApiServices, GitHubRoutingIdentity, StackActionRunner,
    VerifiedIdentity,
};
pub use git_hub_pull_request_api_error::*;
#[allow(unused_imports)]
pub use non_merge_commit_ids::GitHubPullRequestActivity;

/// `GitHubPullRequestReadError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullRequestReadError {
    pub cwd: String,
    pub operation: String,
    /// Maps `Schema.Defect()` as its display text.
    pub cause: String,
}

impl GitHubPullRequestReadError {
    pub fn message(&self) -> String {
        format!("GitHub returned an unreadable {} response.", self.operation)
    }
}

impl fmt::Display for GitHubPullRequestReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubViewerLoginUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubViewerLoginUnavailableError {
    pub cwd: String,
}

impl GitHubViewerLoginUnavailableError {
    pub fn message(&self) -> String {
        "GitHub returned no login for the authenticated account.".to_owned()
    }
}

impl fmt::Display for GitHubViewerLoginUnavailableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubDiffCursorError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubDiffCursorError {
    pub cwd: String,
}

impl GitHubDiffCursorError {
    pub fn message(&self) -> String {
        "The diff cursor was not one this pull request handed out.".to_owned()
    }
}

impl fmt::Display for GitHubDiffCursorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubDiffCommitError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubDiffCommitError {
    pub cwd: String,
}

impl GitHubDiffCommitError {
    pub fn message(&self) -> String {
        "The named commit was not a commit sha.".to_owned()
    }
}

impl fmt::Display for GitHubDiffCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubDiffRevisionsUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubDiffRevisionsUnavailableError {
    pub cwd: String,
    pub number: i64,
    pub commit: Option<String>,
}

impl GitHubDiffRevisionsUnavailableError {
    pub fn message(&self) -> String {
        match &self.commit {
            None => format!(
                "Pull request #{} reported no usable base and head revisions.",
                self.number
            ),
            Some(commit) => format!(
                "Commit {} reported no usable revisions for this file.",
                commit
            ),
        }
    }
}

impl fmt::Display for GitHubDiffRevisionsUnavailableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubDiffFileContentsUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubDiffFileContentsUnavailableError {
    pub cwd: String,
    pub path: String,
    /// `"oversized"` or `"binary"`.
    pub reason: String,
}

impl GitHubDiffFileContentsUnavailableError {
    pub fn message(&self) -> String {
        if self.reason == "oversized" {
            format!(
                "The diff file '{}' exceeds the 1 MB expansion limit.",
                self.path
            )
        } else {
            format!("The diff file '{}' is binary.", self.path)
        }
    }
}

impl fmt::Display for GitHubDiffFileContentsUnavailableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubRepositorySelectorError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepositorySelectorError {
    pub cwd: String,
    pub operation: String,
}

impl GitHubRepositorySelectorError {
    pub fn message(&self) -> String {
        "A repository was named that GitHub cannot address.".to_owned()
    }
}

impl fmt::Display for GitHubRepositorySelectorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubSubjectScopeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubSubjectScopeError {
    pub cwd: String,
    pub operation: String,
}

impl GitHubSubjectScopeError {
    pub fn message(&self) -> String {
        "The named subject did not belong to the named pull request.".to_owned()
    }
}

impl fmt::Display for GitHubSubjectScopeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubWorkflowApprovalRefusedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubWorkflowApprovalRefusedError {
    pub cwd: String,
    pub number: i64,
    /// `"head-list-truncated"`, `"head-not-unique"` or `"run-list-truncated"`.
    pub reason: String,
    pub observed_count: i64,
    pub limit: i64,
}

impl GitHubWorkflowApprovalRefusedError {
    pub fn message(&self) -> String {
        if self.reason == "head-list-truncated" {
            return format!(
                "GitHub returned more than {} pull requests for this head branch.",
                self.limit
            );
        }
        if self.reason == "head-not-unique" {
            return format!(
                "The head revision matched {} pull requests instead of uniquely matching #{}.",
                self.observed_count, self.number
            );
        }
        format!(
            "GitHub returned more than {} workflow runs awaiting approval.",
            self.limit
        )
    }
}

impl fmt::Display for GitHubWorkflowApprovalRefusedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubWorkflowApprovalHeadUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubWorkflowApprovalHeadUnavailableError {
    pub cwd: String,
    pub number: i64,
}

impl GitHubWorkflowApprovalHeadUnavailableError {
    pub fn message(&self) -> String {
        format!(
            "GitHub did not report a complete head revision for #{}.",
            self.number
        )
    }
}

impl fmt::Display for GitHubWorkflowApprovalHeadUnavailableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubWorkflowApprovalHeadChangedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubWorkflowApprovalHeadChangedError {
    pub cwd: String,
    pub number: i64,
}

impl GitHubWorkflowApprovalHeadChangedError {
    pub fn message(&self) -> String {
        format!(
            "The head revision of #{} changed before its workflows could be approved.",
            self.number
        )
    }
}

impl fmt::Display for GitHubWorkflowApprovalHeadChangedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// `GitHubBranchDeletionRefusedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubBranchDeletionRefusedError {
    pub number: i64,
    /// `"open-pr"`, `"stack"`, `"source-unavailable"`, `"unsafe-branch"` or `"head-changed"`.
    pub reason: String,
}

impl GitHubBranchDeletionRefusedError {
    pub fn message(&self) -> String {
        match self.reason.as_str() {
            "open-pr" => format!(
                "Close or merge pull request #{} before deleting its source branch.",
                self.number
            ),
            "stack" => "Branch deletion is not supported for a stack.".to_owned(),
            "source-unavailable" => format!(
                "GitHub did not report a complete source branch for pull request #{}.",
                self.number
            ),
            "unsafe-branch" => {
                "The source branch is a default or base branch and cannot be deleted here."
                    .to_owned()
            }
            "head-changed" => "The source branch has new commits and was not deleted.".to_owned(),
            _ => String::new(),
        }
    }
}

impl fmt::Display for GitHubBranchDeletionRefusedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn read_error_uses_its_operation() {
        let error = GitHubPullRequestReadError {
            cwd: "/w".to_owned(),
            operation: "pull request".to_owned(),
            cause: "bad json".to_owned(),
        };
        assert_eq!(
            error.message(),
            "GitHub returned an unreadable pull request response."
        );
        assert_eq!(error.to_string(), error.message());
    }

    #[test]
    fn viewer_login_unavailable_message() {
        let error = GitHubViewerLoginUnavailableError {
            cwd: "/w".to_owned(),
        };
        assert_eq!(
            error.message(),
            "GitHub returned no login for the authenticated account."
        );
    }

    #[test]
    fn diff_cursor_message() {
        let error = GitHubDiffCursorError {
            cwd: "/w".to_owned(),
        };
        assert_eq!(
            error.message(),
            "The diff cursor was not one this pull request handed out."
        );
    }

    #[test]
    fn diff_commit_message() {
        let error = GitHubDiffCommitError {
            cwd: "/w".to_owned(),
        };
        assert_eq!(error.message(), "The named commit was not a commit sha.");
    }

    #[test]
    fn diff_revisions_unavailable_branches() {
        let without_commit = GitHubDiffRevisionsUnavailableError {
            cwd: "/w".to_owned(),
            number: 7,
            commit: None,
        };
        assert_eq!(
            without_commit.message(),
            "Pull request #7 reported no usable base and head revisions."
        );
        let with_commit = GitHubDiffRevisionsUnavailableError {
            cwd: "/w".to_owned(),
            number: 7,
            commit: Some("abc123".to_owned()),
        };
        assert_eq!(
            with_commit.message(),
            "Commit abc123 reported no usable revisions for this file."
        );
    }

    #[test]
    fn diff_file_contents_unavailable_branches() {
        let oversized = GitHubDiffFileContentsUnavailableError {
            cwd: "/w".to_owned(),
            path: "src/a.ts".to_owned(),
            reason: "oversized".to_owned(),
        };
        assert_eq!(
            oversized.message(),
            "The diff file 'src/a.ts' exceeds the 1 MB expansion limit."
        );
        let binary = GitHubDiffFileContentsUnavailableError {
            cwd: "/w".to_owned(),
            path: "image.png".to_owned(),
            reason: "binary".to_owned(),
        };
        assert_eq!(binary.message(), "The diff file 'image.png' is binary.");
    }

    #[test]
    fn repository_selector_message() {
        let error = GitHubRepositorySelectorError {
            cwd: "/w".to_owned(),
            operation: "read".to_owned(),
        };
        assert_eq!(
            error.message(),
            "A repository was named that GitHub cannot address."
        );
    }

    #[test]
    fn subject_scope_message() {
        let error = GitHubSubjectScopeError {
            cwd: "/w".to_owned(),
            operation: "read".to_owned(),
        };
        assert_eq!(
            error.message(),
            "The named subject did not belong to the named pull request."
        );
    }

    #[test]
    fn workflow_approval_refused_branches() {
        let head_list = GitHubWorkflowApprovalRefusedError {
            cwd: "/w".to_owned(),
            number: 7,
            reason: "head-list-truncated".to_owned(),
            observed_count: 5,
            limit: 50,
        };
        assert_eq!(
            head_list.message(),
            "GitHub returned more than 50 pull requests for this head branch."
        );
        let not_unique = GitHubWorkflowApprovalRefusedError {
            cwd: "/w".to_owned(),
            number: 7,
            reason: "head-not-unique".to_owned(),
            observed_count: 3,
            limit: 50,
        };
        assert_eq!(
            not_unique.message(),
            "The head revision matched 3 pull requests instead of uniquely matching #7."
        );
        let run_list = GitHubWorkflowApprovalRefusedError {
            cwd: "/w".to_owned(),
            number: 7,
            reason: "run-list-truncated".to_owned(),
            observed_count: 5,
            limit: 50,
        };
        assert_eq!(
            run_list.message(),
            "GitHub returned more than 50 workflow runs awaiting approval."
        );
    }

    #[test]
    fn workflow_approval_head_unavailable_message() {
        let error = GitHubWorkflowApprovalHeadUnavailableError {
            cwd: "/w".to_owned(),
            number: 7,
        };
        assert_eq!(
            error.message(),
            "GitHub did not report a complete head revision for #7."
        );
    }

    #[test]
    fn workflow_approval_head_changed_message() {
        let error = GitHubWorkflowApprovalHeadChangedError {
            cwd: "/w".to_owned(),
            number: 7,
        };
        assert_eq!(
            error.message(),
            "The head revision of #7 changed before its workflows could be approved."
        );
    }

    #[test]
    fn branch_deletion_refused_branches() {
        let cases = [
            (
                "open-pr",
                "Close or merge pull request #7 before deleting its source branch.",
            ),
            ("stack", "Branch deletion is not supported for a stack."),
            (
                "source-unavailable",
                "GitHub did not report a complete source branch for pull request #7.",
            ),
            (
                "unsafe-branch",
                "The source branch is a default or base branch and cannot be deleted here.",
            ),
            (
                "head-changed",
                "The source branch has new commits and was not deleted.",
            ),
        ];
        for (reason, expected) in cases {
            let error = GitHubBranchDeletionRefusedError {
                number: 7,
                reason: reason.to_owned(),
            };
            assert_eq!(error.message(), expected);
        }
    }
}

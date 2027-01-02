#![allow(dead_code)]
//! Port of `packages/source-control-gitlab/src/server/GitLabPullRequestCli.ts` lines 1–306:
//! the errors and reviewer mutations the later parts of the CLI use.

/// The `message` every error here builds from its `detail`, and what `Error` needs.
macro_rules! cli_error {
    ($name:ident, $operation:expr) => {
        impl $name {
            pub fn message(&self) -> String {
                let operation: fn(&Self) -> &str = $operation;
                format!(
                    "GitLab CLI failed in {}: {}",
                    operation(self),
                    self.detail()
                )
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.message())
            }
        }

        impl std::error::Error for $name {}
    };
}

pub mod check_jobs;
#[cfg(test)]
mod cli_tests;
pub mod execute_mr;
pub mod git_lab_unknown_label_error;
pub mod project_path;
pub mod query;
pub mod raw;
pub mod section;
pub mod stages;

/// `GitLabMergeRequestReadError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestReadError {
    pub cwd: String,
    pub operation: String,
    pub cause: String,
}

cli_error!(GitLabMergeRequestReadError, |error| &error.operation);

impl GitLabMergeRequestReadError {
    pub fn detail(&self) -> String {
        format!(
            "GitLab CLI returned an unreadable {} response.",
            self.operation
        )
    }
}

/// `GitLabViewerUnavailableError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabViewerUnavailableError {
    pub cwd: String,
}

cli_error!(GitLabViewerUnavailableError, |_| "getViewerUsername");

impl GitLabViewerUnavailableError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI returned no username for the authenticated account."
    }
}

/// `GitLabDiffRefsUnavailableError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffRefsUnavailableError {
    pub cwd: String,
    pub number: i64,
}

cli_error!(GitLabDiffRefsUnavailableError, |_| "getDiffRefs");

impl GitLabDiffRefsUnavailableError {
    pub fn detail(&self) -> &'static str {
        "The merge request reported no diff revisions."
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLabRevertUnavailableReason {
    NotMerged,
    SeveralCommits,
}

/// `GitLabRevertUnavailableError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabRevertUnavailableError {
    pub cwd: String,
    pub number: i64,
    pub reason: GitLabRevertUnavailableReason,
}

cli_error!(GitLabRevertUnavailableError, |_| "runMergeRequestAction");

impl GitLabRevertUnavailableError {
    pub fn detail(&self) -> &'static str {
        match self.reason {
            GitLabRevertUnavailableReason::NotMerged => {
                "Only a merged merge request can be reverted."
            }
            GitLabRevertUnavailableReason::SeveralCommits => {
                "This merge request landed as several commits, so there is no single commit to revert."
            }
        }
    }
}

/// `GitLabDiffCursorError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffCursorError {
    pub cwd: String,
}

cli_error!(GitLabDiffCursorError, |_| "getMergeRequestDiff");

impl GitLabDiffCursorError {
    pub fn detail(&self) -> &'static str {
        "The diff cursor was not one this merge request handed out."
    }
}

/// `GitLabDiffCommitError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffCommitError {
    pub cwd: String,
}

cli_error!(GitLabDiffCommitError, |_| "getMergeRequestDiff");

impl GitLabDiffCommitError {
    pub fn detail(&self) -> &'static str {
        "The named commit was not a commit sha."
    }
}

/// `GitLabDiffCommitParentUnavailableError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffCommitParentUnavailableError {
    pub cwd: String,
    pub commit: String,
}

cli_error!(
    GitLabDiffCommitParentUnavailableError,
    |_| "getMergeRequestDiffFileContents"
);

impl GitLabDiffCommitParentUnavailableError {
    pub fn detail(&self) -> String {
        format!("Commit {} reported no parent revision.", self.commit)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLabDiffFileContentsUnavailableReason {
    Oversized,
    Binary,
}

/// `GitLabDiffFileContentsUnavailableError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffFileContentsUnavailableError {
    pub cwd: String,
    pub path: String,
    pub reason: GitLabDiffFileContentsUnavailableReason,
}

cli_error!(
    GitLabDiffFileContentsUnavailableError,
    |_| "getMergeRequestDiffFileContents"
);

impl GitLabDiffFileContentsUnavailableError {
    pub fn detail(&self) -> String {
        match self.reason {
            GitLabDiffFileContentsUnavailableReason::Oversized => format!(
                "The diff file '{}' exceeds the 1 MB expansion limit.",
                self.path
            ),
            GitLabDiffFileContentsUnavailableReason::Binary => {
                format!("The diff file '{}' is binary.", self.path)
            }
        }
    }
}

/// `GitLabMutationRefusedError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMutationRefusedError {
    pub cwd: String,
    pub operation: String,
    pub reasons: Vec<String>,
}

cli_error!(GitLabMutationRefusedError, |error| &error.operation);

impl GitLabMutationRefusedError {
    pub fn detail(&self) -> String {
        format!("GitLab refused it: {}", self.reasons.join("; "))
    }
}

pub const SET_SELF_AS_REVIEWER_MUTATION: &str = r#"mutation($projectPath: ID!, $iid: String!, $reviewers: [String!]!) {
  mergeRequestSetReviewers(
    input: { projectPath: $projectPath, iid: $iid, reviewerUsernames: $reviewers, operationMode: APPEND }
  ) { errors }
}"#;

pub const REQUEST_CHANGES_MUTATION: &str = r#"mutation($projectPath: ID!, $iid: String!) {
  mergeRequestRequestChanges(input: { projectPath: $projectPath, iid: $iid }) { errors }
}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLabBranchDeletionRefusedReason {
    Open,
    NotAllowed,
    SourceUnavailable,
    DefaultBranch,
    HeadChanged,
}

/// `GitLabBranchDeletionRefusedError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabBranchDeletionRefusedError {
    pub cwd: String,
    pub number: i64,
    pub reason: GitLabBranchDeletionRefusedReason,
}

cli_error!(GitLabBranchDeletionRefusedError, |_| "deleteSourceBranch");

impl GitLabBranchDeletionRefusedError {
    pub fn detail(&self) -> String {
        use GitLabBranchDeletionRefusedReason as Reason;
        match self.reason {
            Reason::Open => format!(
                "Close or merge merge request !{} before deleting its source branch.",
                self.number
            ),
            Reason::NotAllowed => "GitLab does not let you delete this source branch. It may be protected, or you may not be able to push to it.".to_string(),
            Reason::SourceUnavailable => format!(
                "GitLab did not report a source project for merge request !{}.",
                self.number
            ),
            Reason::DefaultBranch => "The source branch is its project's default branch and cannot be deleted here.".to_string(),
            Reason::HeadChanged => {
                "The source branch has new commits and was not deleted.".to_string()
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_their_operation_and_detail() {
        let cwd = || "/w".to_string();
        let refused = GitLabMutationRefusedError {
            cwd: cwd(),
            operation: "requestChanges".into(),
            reasons: vec!["Merge request is locked".into()],
        };
        assert_eq!(
            refused.detail(),
            "GitLab refused it: Merge request is locked"
        );
        assert_eq!(
            refused.message(),
            "GitLab CLI failed in requestChanges: GitLab refused it: Merge request is locked"
        );
        let unreadable = GitLabMergeRequestReadError {
            cwd: cwd(),
            operation: "getDiffRefs".into(),
            cause: "eof".into(),
        };
        assert_eq!(
            unreadable.to_string(),
            "GitLab CLI failed in getDiffRefs: GitLab CLI returned an unreadable getDiffRefs response."
        );
        let oversized = GitLabDiffFileContentsUnavailableError {
            cwd: cwd(),
            path: "a.ts".into(),
            reason: GitLabDiffFileContentsUnavailableReason::Oversized,
        };
        assert_eq!(
            oversized.message(),
            "GitLab CLI failed in getMergeRequestDiffFileContents: The diff file 'a.ts' exceeds the 1 MB expansion limit."
        );
        let open = GitLabBranchDeletionRefusedError {
            cwd: cwd(),
            number: 7,
            reason: GitLabBranchDeletionRefusedReason::Open,
        };
        assert_eq!(
            open.message(),
            "GitLab CLI failed in deleteSourceBranch: Close or merge merge request !7 before deleting its source branch."
        );
    }

    #[test]
    fn reviewer_mutations_name_their_fields() {
        assert!(SET_SELF_AS_REVIEWER_MUTATION.contains("operationMode: APPEND"));
        assert!(REQUEST_CHANGES_MUTATION.contains("mergeRequestRequestChanges"));
    }
}

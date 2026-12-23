#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 307–696: the union of errors, the read bounds, the
//! shapes the CLI returns and the service itself.

use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;

use super::{
    GitLabBranchDeletionRefusedError, GitLabDiffCommitError,
    GitLabDiffCommitParentUnavailableError, GitLabDiffCursorError,
    GitLabDiffFileContentsUnavailableError, GitLabDiffRefsUnavailableError,
    GitLabMergeRequestReadError, GitLabMutationRefusedError, GitLabRevertUnavailableError,
    GitLabViewerUnavailableError,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{
    ExecuteInput, GitLabCli,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::GitLabDiffRefs;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::GitLabMergeRequestListItem;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_messages_graphql_query::GitLabMergeRequestListState;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_conversation_thread::PullRequestConversationThread;
use crate::server_pull_request_provider::PullRequestOmittedFileStat;
use crate::server_source_control_host::SourceControlProcessOutput;

/// `GitLabUnknownLabelError`; its `command` is always `glab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabUnknownLabelError {
    pub cwd: String,
    pub labels: Vec<String>,
}

cli_error!(GitLabUnknownLabelError, |_| "setLabels");

impl GitLabUnknownLabelError {
    pub fn detail(&self) -> String {
        let labels = self
            .labels
            .iter()
            .map(|label| format!("\"{label}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!("The project has no label named {labels}.")
    }
}

macro_rules! cli_errors {
    ($($variant:ident($error:ty)),+ $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum GitLabPullRequestCliError {
            Cli(GitLabCliError),
            $($variant($error)),+
        }

        impl GitLabPullRequestCliError {
            pub fn message(&self) -> String {
                match self {
                    Self::Cli(error) => error.message(),
                    $(Self::$variant(error) => error.message()),+
                }
            }

            pub fn detail(&self) -> String {
                match self {
                    Self::Cli(error) => error.detail().to_string(),
                    $(Self::$variant(error) => error.detail().to_string()),+
                }
            }
        }

        $(impl From<$error> for GitLabPullRequestCliError {
            fn from(error: $error) -> Self {
                Self::$variant(error)
            }
        })+
    };
}

cli_errors!(
    BranchDeletionRefused(GitLabBranchDeletionRefusedError),
    Read(GitLabMergeRequestReadError),
    UnknownLabel(GitLabUnknownLabelError),
    DiffCursor(GitLabDiffCursorError),
    DiffCommit(GitLabDiffCommitError),
    DiffCommitParentUnavailable(GitLabDiffCommitParentUnavailableError),
    DiffFileContentsUnavailable(GitLabDiffFileContentsUnavailableError),
    DiffRefsUnavailable(GitLabDiffRefsUnavailableError),
    RevertUnavailable(GitLabRevertUnavailableError),
    ViewerUnavailable(GitLabViewerUnavailableError),
    MutationRefused(GitLabMutationRefusedError),
);

impl From<GitLabCliError> for GitLabPullRequestCliError {
    fn from(error: GitLabCliError) -> Self {
        Self::Cli(error)
    }
}

impl std::fmt::Display for GitLabPullRequestCliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitLabPullRequestCliError {}

pub const MAX_PAGE_SIZE: usize = 100;
pub const COMMIT_PAGE_SIZE: usize = 100;
pub const MERGE_REQUEST_DIFF_PAGE_SIZE: usize = 30;

pub fn diff_page_size(commit: Option<&str>) -> usize {
    match commit {
        None => MERGE_REQUEST_DIFF_PAGE_SIZE,
        Some(_) => MAX_PAGE_SIZE,
    }
}

pub const CONVERSATION_PAGES: usize = 10;
pub const DIFF_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const DIFF_TIMEOUT_MS: u64 = 60_000;
pub const WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const WITHHELD_FILE_MAX_LINE_LENGTH: usize = 1_000;
pub const DIFF_FILE_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MERGE_REQUEST_LIST_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabDiscussionThreads {
    pub threads: Vec<PullRequestConversationThread>,
    pub diff_refs_by_thread_id: std::collections::HashMap<String, GitLabDiffRefs>,
    pub overview_finding_ids: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabMergeRequestListBatch {
    pub items: Vec<GitLabMergeRequestListItem>,
    pub truncated: bool,
    pub cursor_advance: usize,
    pub resume_after: Option<String>,
    pub list_states: Option<IndexMap<i64, GitLabMergeRequestListState>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabMergeRequestDiffSlice {
    pub patch: String,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub omitted_file_stats: Option<Vec<PullRequestOmittedFileStat>>,
    pub withheld_files_readable: Option<bool>,
}

/// `GitLabCli["Service"]["execute"]`, the one operation of the GitLab CLI the service calls.
pub type Execute = Arc<
    dyn Fn(ExecuteInput) -> BoxFuture<'static, Result<SourceControlProcessOutput, GitLabCliError>>
        + Send
        + Sync,
>;

/// `GitLabPullRequestCli`; its operations are in the sibling modules.
#[derive(Clone)]
pub struct GitLabPullRequestCli {
    pub(super) execute_command: Execute,
}

impl GitLabPullRequestCli {
    pub fn make(execute: Execute) -> Self {
        Self {
            execute_command: execute,
        }
    }

    pub fn layer(gitlab: Arc<GitLabCli>) -> Self {
        Self::make(Arc::new(move |input| {
            let gitlab = gitlab.clone();
            Box::pin(async move { gitlab.execute(input).await })
        }))
    }

    pub(super) async fn execute(
        &self,
        input: ExecuteInput,
    ) -> Result<SourceControlProcessOutput, GitLabPullRequestCliError> {
        Ok((self.execute_command)(input).await?)
    }
}

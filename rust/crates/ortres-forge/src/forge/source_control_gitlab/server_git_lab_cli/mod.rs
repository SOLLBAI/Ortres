#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/GitLabCli.ts` lines 1–302 (part 1 of 4).
//!
//! Shared constants, error types, and setup types: `DEFAULT_TIMEOUT_MS`,
//! `isVcsProcessExitError`, `MERGE_REQUEST_LIST_MAX_BYTES`, `decodeJsonArray`,
//! `gitLabCliExecutionErrorContext`, `gitLabCliDecodeErrorContext`,
//! `GitLabCliUnavailableError`, `GitLabCliAuthenticationError`,
//! `GitLabCliRateLimitError`, `GitLabMergeRequestNotFoundError`,
//! `GitLabCliCommandError`, `GitLabMergeRequestListDecodeError`,
//! `GitLabMergeRequestDecodeError`, `GitLabRepositoryDecodeError`,
//! `GitLabNamespaceDecodeError`, `GitLabMergeRequestBodyReadError`,
//! `GitLabCliError`, `GitLabMergeRequestSummary`, `GitLabRepositoryCloneUrls`.
//! Depends on the `HostProcess` (#1944), `SourceControlHost` (#1991),
//! `SourceControlProvider` (#1992), core `definition` (#2000/#2129/#2130), and
//! `gitLabMergeRequests` (#2141) ports; the remaining declarations
//! (lines 303–920) belong to parts 2–4.

pub mod git_lab_cli;
pub mod namespace_id;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

// GitLab allows ~1M-character descriptions; glab's JSON escaping (`\u003c`) can grow one sixfold.
pub const MERGE_REQUEST_LIST_MAX_BYTES: usize = 8_000_000;

/// `decodeJsonArray` (`Schema.decodeUnknownExit(Schema.fromJsonString(Schema.Array(Schema.Unknown)))`).
pub fn decode_json_array(json: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let items = value
        .as_array()
        .ok_or_else(|| "expected an array".to_string())?;
    Ok(items.clone())
}

/// Context carried by execution-tagged errors (`gitLabCliExecutionErrorContext`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionContext {
    pub operation: &'static str,
    pub command: &'static str,
    pub cwd: String,
    pub cause: Option<String>,
}

/// Context carried by decode-tagged errors (`gitLabCliDecodeErrorContext`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeContext {
    pub command: &'static str,
    pub cwd: String,
    pub cause: Option<String>,
}

/// `VcsError` (fields this part reads: `_tag` + `failureKind`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VcsError {
    #[serde(rename = "_tag", default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(
        rename = "failureKind",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub failure_kind: Option<String>,
    #[serde(rename = "timeoutMs", default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

pub fn is_vcs_process_exit_error(error: &VcsError) -> bool {
    // `Schema.is(VcsProcessExitError)`.
    error.tag.as_deref() == Some("VcsProcessExitError")
}

fn message(operation: &str, detail: &str) -> String {
    format!("GitLab CLI failed in {operation}: {detail}")
}

/// `GitLabCliUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabCliUnavailableError {
    pub context: ExecutionContext,
}

impl GitLabCliUnavailableError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI (`glab`) is required but not available on PATH."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `GitLabCliAuthenticationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabCliAuthenticationError {
    pub context: ExecutionContext,
}

impl GitLabCliAuthenticationError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI is not authenticated. Run `glab auth login` and retry."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `GitLabCliRateLimitError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabCliRateLimitError {
    pub context: ExecutionContext,
}

impl GitLabCliRateLimitError {
    pub fn detail(&self) -> &'static str {
        "GitLab API rate limit exceeded."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `GitLabMergeRequestNotFoundError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestNotFoundError {
    pub context: ExecutionContext,
    pub reference: String,
}

impl GitLabMergeRequestNotFoundError {
    pub fn detail(&self) -> String {
        format!(
            "Merge request {} was not found. Check the MR number or URL and try again.",
            self.reference
        )
    }
    pub fn message(&self) -> String {
        message("execute", &self.detail())
    }

    pub fn from_vcs_error(
        context: ExecutionContext,
        reference: &str,
        error: &VcsError,
    ) -> GitLabCliError {
        if is_vcs_process_exit_error(error) && error.failure_kind.as_deref() == Some("not-found") {
            return GitLabCliError::NotFound(GitLabMergeRequestNotFoundError {
                context,
                reference: reference.to_string(),
            });
        }
        GitLabCliCommandError::from_vcs_error(context, error)
    }
}

/// `GitLabCliTimeoutError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabCliTimeoutError {
    pub context: ExecutionContext,
    pub timeout_ms: u64,
}

impl GitLabCliTimeoutError {
    pub fn detail(&self) -> String {
        format!("GitLab CLI command timed out after {}ms.", self.timeout_ms)
    }
    pub fn message(&self) -> String {
        message(self.context.operation, &self.detail())
    }
}

/// `GitLabCliCommandError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabCliCommandError {
    pub context: ExecutionContext,
    pub user_facing_detail: Option<String>,
}

impl GitLabCliCommandError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI command failed."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }

    pub fn from_vcs_error(context: ExecutionContext, error: &VcsError) -> GitLabCliError {
        match error.tag.as_deref() {
            Some("VcsProcessSpawnError") => {
                GitLabCliError::Unavailable(GitLabCliUnavailableError { context })
            }
            Some("VcsProcessTimeoutError") => GitLabCliError::Timeout(GitLabCliTimeoutError {
                context,
                timeout_ms: error.timeout_ms.unwrap_or(30_000),
            }),
            Some("VcsProcessExitError") => match error.failure_kind.as_deref() {
                Some("authentication") => {
                    GitLabCliError::Authentication(GitLabCliAuthenticationError { context })
                }
                Some("rate-limited") => {
                    GitLabCliError::RateLimit(GitLabCliRateLimitError { context })
                }
                _ => GitLabCliError::Command(GitLabCliCommandError {
                    context,
                    user_facing_detail: None,
                }),
            },
            _ => GitLabCliError::Command(GitLabCliCommandError {
                context,
                user_facing_detail: None,
            }),
        }
    }
}

/// `GitLabMergeRequestListDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestListDecodeError {
    pub context: DecodeContext,
}

impl GitLabMergeRequestListDecodeError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI returned invalid MR list JSON."
    }
    pub fn message(&self) -> String {
        message("listMergeRequests", self.detail())
    }
}

/// `GitLabMergeRequestDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestDecodeError {
    pub context: DecodeContext,
    pub reference: String,
}

impl GitLabMergeRequestDecodeError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI returned invalid merge request JSON."
    }
    pub fn message(&self) -> String {
        message("getMergeRequest", self.detail())
    }
}

/// `GitLabRepositoryDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabRepositoryDecodeError {
    pub context: DecodeContext,
    pub operation: &'static str,
    pub repository: Option<String>,
}

impl GitLabRepositoryDecodeError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI returned invalid repository JSON."
    }
    pub fn message(&self) -> String {
        message(self.operation, self.detail())
    }
}

/// `GitLabNamespaceDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabNamespaceDecodeError {
    pub context: DecodeContext,
    pub namespace_path: String,
}

impl GitLabNamespaceDecodeError {
    pub fn detail(&self) -> &'static str {
        "GitLab CLI returned invalid namespace JSON."
    }
    pub fn message(&self) -> String {
        message("createRepository", self.detail())
    }
}

/// `GitLabMergeRequestBodyReadError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestBodyReadError {
    pub context: ExecutionContext,
}

impl GitLabMergeRequestBodyReadError {
    pub fn detail(&self) -> &'static str {
        "The merge request description could not be read."
    }
    pub fn message(&self) -> String {
        message("createMergeRequest", self.detail())
    }
}

/// `GitLabCliError` (`Schema.Union`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitLabCliError {
    Unavailable(GitLabCliUnavailableError),
    Authentication(GitLabCliAuthenticationError),
    RateLimit(GitLabCliRateLimitError),
    NotFound(GitLabMergeRequestNotFoundError),
    Timeout(GitLabCliTimeoutError),
    Command(GitLabCliCommandError),
    ListDecode(GitLabMergeRequestListDecodeError),
    MergeRequestDecode(GitLabMergeRequestDecodeError),
    RepositoryDecode(GitLabRepositoryDecodeError),
    NamespaceDecode(GitLabNamespaceDecodeError),
    BodyRead(GitLabMergeRequestBodyReadError),
}

impl GitLabCliError {
    pub fn detail(&self) -> String {
        match self {
            Self::Unavailable(error) => error.detail().to_string(),
            Self::Authentication(error) => error.detail().to_string(),
            Self::RateLimit(error) => error.detail().to_string(),
            Self::NotFound(error) => error.detail(),
            Self::Timeout(error) => error.detail(),
            Self::Command(error) => error.detail().to_string(),
            Self::ListDecode(error) => error.detail().to_string(),
            Self::MergeRequestDecode(error) => error.detail().to_string(),
            Self::RepositoryDecode(error) => error.detail().to_string(),
            Self::NamespaceDecode(error) => error.detail().to_string(),
            Self::BodyRead(error) => error.detail().to_string(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unavailable(error) => error.message(),
            Self::Authentication(error) => error.message(),
            Self::RateLimit(error) => error.message(),
            Self::NotFound(error) => error.message(),
            Self::Timeout(error) => error.message(),
            Self::Command(error) => error.message(),
            Self::ListDecode(error) => error.message(),
            Self::MergeRequestDecode(error) => error.message(),
            Self::RepositoryDecode(error) => error.message(),
            Self::NamespaceDecode(error) => error.message(),
            Self::BodyRead(error) => error.message(),
        }
    }

    pub fn tag(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "GitLabCliUnavailableError",
            Self::Authentication(_) => "GitLabCliAuthenticationError",
            Self::RateLimit(_) => "GitLabCliRateLimitError",
            Self::NotFound(_) => "GitLabMergeRequestNotFoundError",
            Self::Timeout(_) => "GitLabCliTimeoutError",
            Self::Command(_) => "GitLabCliCommandError",
            Self::ListDecode(_) => "GitLabMergeRequestListDecodeError",
            Self::MergeRequestDecode(_) => "GitLabMergeRequestDecodeError",
            Self::RepositoryDecode(_) => "GitLabRepositoryDecodeError",
            Self::NamespaceDecode(_) => "GitLabNamespaceDecodeError",
            Self::BodyRead(_) => "GitLabMergeRequestBodyReadError",
        }
    }

    /// The text for the user, where there is one.
    pub fn user_facing_detail(&self) -> Option<&str> {
        match self {
            Self::Command(error) => error.user_facing_detail.as_deref(),
            _ => None,
        }
    }

    pub fn cause(&self) -> Option<&str> {
        let cause = match self {
            Self::Unavailable(error) => &error.context.cause,
            Self::Authentication(error) => &error.context.cause,
            Self::RateLimit(error) => &error.context.cause,
            Self::NotFound(error) => &error.context.cause,
            Self::Timeout(error) => &error.context.cause,
            Self::Command(error) => &error.context.cause,
            Self::ListDecode(error) => &error.context.cause,
            Self::MergeRequestDecode(error) => &error.context.cause,
            Self::RepositoryDecode(error) => &error.context.cause,
            Self::NamespaceDecode(error) => &error.context.cause,
            Self::BodyRead(error) => &error.context.cause,
        };
        cause.as_deref()
    }
}

impl std::fmt::Display for GitLabCliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitLabCliError {}

/// `GitLabMergeRequestSummary` (lines 280–295).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabMergeRequestSummary {
    pub number: i64,
    pub title: String,
    pub url: String,
    #[serde(rename = "baseRefName")]
    pub base_ref_name: String,
    #[serde(rename = "headRefName")]
    pub head_ref_name: String,
    #[serde(rename = "headSha", default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(rename = "isDraft", default, skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(rename = "closedAt", default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<Option<String>>,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Option<String>>,
    #[serde(rename = "updatedAt", default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<String>>,
    #[serde(
        rename = "isCrossRepository",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub is_cross_repository: Option<bool>,
    #[serde(
        rename = "headRepositoryNameWithOwner",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_repository_name_with_owner: Option<Option<String>>,
    #[serde(
        rename = "headRepositoryOwnerLogin",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_repository_owner_login: Option<Option<String>>,
}

/// `GitLabRepositoryCloneUrls` (lines 297–301).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabRepositoryCloneUrls {
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
    pub url: String,
    #[serde(rename = "sshUrl")]
    pub ssh_url: String,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn context() -> ExecutionContext {
        ExecutionContext {
            operation: "execute",
            command: "glab",
            cwd: "/ws".to_string(),
            cause: None,
        }
    }

    fn vcs(tag: &str, kind: Option<&str>) -> VcsError {
        VcsError {
            tag: Some(tag.to_string()),
            failure_kind: kind.map(str::to_string),
            timeout_ms: None,
        }
    }

    // TS: "surfaces a friendly error when the merge request is not found" (part-1 error mapping)
    #[test]
    fn not_found_errors_map_to_the_friendly_variant() {
        let error = GitLabMergeRequestNotFoundError::from_vcs_error(
            context(),
            "42",
            &vcs("VcsProcessExitError", Some("not-found")),
        );
        assert_eq!(error.tag(), "GitLabMergeRequestNotFoundError");
        assert_eq!(
            error.detail(),
            "Merge request 42 was not found. Check the MR number or URL and try again."
        );
        assert_eq!(
            error.message(),
            "GitLab CLI failed in execute: Merge request 42 was not found. Check the MR number or URL and try again."
        );
        let other = GitLabMergeRequestNotFoundError::from_vcs_error(
            context(),
            "42",
            &vcs("VcsProcessExitError", Some("command-failed")),
        );
        assert_eq!(other.tag(), "GitLabCliCommandError");
    }

    // TS: "preserves rate-limit failures as a distinct error" + authentication/spawn mapping
    #[test]
    fn vcs_errors_map_by_tag_and_failure_kind() {
        assert_eq!(
            GitLabCliCommandError::from_vcs_error(context(), &vcs("VcsProcessSpawnError", None))
                .tag(),
            "GitLabCliUnavailableError"
        );
        assert_eq!(
            GitLabCliCommandError::from_vcs_error(
                context(),
                &vcs("VcsProcessExitError", Some("authentication")),
            )
            .tag(),
            "GitLabCliAuthenticationError"
        );
        assert_eq!(
            GitLabCliCommandError::from_vcs_error(
                context(),
                &vcs("VcsProcessExitError", Some("rate-limited")),
            )
            .tag(),
            "GitLabCliRateLimitError"
        );
        for (tag, kind) in [
            ("VcsProcessExitError", Some("not-found")),
            ("VcsProcessExitError", Some("command-failed")),
            ("VcsProcessExitError", None),
            ("VcsProcessOutputLimitError", None),
            ("VcsRepositoryDetectionError", None),
        ] {
            assert_eq!(
                GitLabCliCommandError::from_vcs_error(context(), &vcs(tag, kind)).tag(),
                "GitLabCliCommandError",
                "{tag} {kind:?}"
            );
        }
        let timed_out = GitLabCliCommandError::from_vcs_error(
            context(),
            &VcsError {
                tag: Some("VcsProcessTimeoutError".to_string()),
                failure_kind: None,
                timeout_ms: Some(30_000),
            },
        );
        assert_eq!(timed_out.tag(), "GitLabCliTimeoutError");
        assert_eq!(
            timed_out.detail(),
            "GitLab CLI command timed out after 30000ms."
        );
        assert_eq!(
            timed_out.message(),
            "GitLab CLI failed in execute: GitLab CLI command timed out after 30000ms."
        );
        let rate_limited = GitLabCliCommandError::from_vcs_error(
            context(),
            &vcs("VcsProcessExitError", Some("rate-limited")),
        );
        assert_eq!(rate_limited.detail(), "GitLab API rate limit exceeded.");
        let unavailable =
            GitLabCliCommandError::from_vcs_error(context(), &vcs("VcsProcessSpawnError", None));
        assert_eq!(
            unavailable.detail(),
            "GitLab CLI (`glab`) is required but not available on PATH."
        );
        let auth = GitLabCliCommandError::from_vcs_error(
            context(),
            &vcs("VcsProcessExitError", Some("authentication")),
        );
        assert_eq!(
            auth.detail(),
            "GitLab CLI is not authenticated. Run `glab auth login` and retry."
        );
    }

    #[test]
    fn decode_error_details_and_messages() {
        let decode_context = DecodeContext {
            command: "glab",
            cwd: "/ws".to_string(),
            cause: None,
        };
        let list = GitLabCliError::ListDecode(GitLabMergeRequestListDecodeError {
            context: decode_context.clone(),
        });
        assert_eq!(list.detail(), "GitLab CLI returned invalid MR list JSON.");
        assert_eq!(
            list.message(),
            "GitLab CLI failed in listMergeRequests: GitLab CLI returned invalid MR list JSON."
        );
        let decoded = GitLabCliError::MergeRequestDecode(GitLabMergeRequestDecodeError {
            context: decode_context.clone(),
            reference: "42".to_string(),
        });
        assert_eq!(
            decoded.message(),
            "GitLab CLI failed in getMergeRequest: GitLab CLI returned invalid merge request JSON."
        );
        let repo = GitLabCliError::RepositoryDecode(GitLabRepositoryDecodeError {
            context: decode_context.clone(),
            operation: "getRepositoryCloneUrls",
            repository: Some("group/project".to_string()),
        });
        assert_eq!(
            repo.message(),
            "GitLab CLI failed in getRepositoryCloneUrls: GitLab CLI returned invalid repository JSON."
        );
        let namespace = GitLabCliError::NamespaceDecode(GitLabNamespaceDecodeError {
            context: decode_context.clone(),
            namespace_path: "group".to_string(),
        });
        assert_eq!(
            namespace.message(),
            "GitLab CLI failed in createRepository: GitLab CLI returned invalid namespace JSON."
        );
        let body = GitLabCliError::BodyRead(GitLabMergeRequestBodyReadError { context: context() });
        assert_eq!(
            body.detail(),
            "The merge request description could not be read."
        );
        assert_eq!(
            body.message(),
            "GitLab CLI failed in createMergeRequest: The merge request description could not be read."
        );
    }

    #[test]
    fn json_array_decode_and_vcs_predicate() {
        assert_eq!(decode_json_array("[1,2]").expect("list").len(), 2);
        assert!(decode_json_array("{}").is_err());
        assert!(decode_json_array("oops").is_err());
        assert!(is_vcs_process_exit_error(&vcs("VcsProcessExitError", None)));
        assert!(!is_vcs_process_exit_error(&vcs(
            "VcsProcessTimeoutError",
            None
        )));
        assert!(!is_vcs_process_exit_error(&VcsError::default()));
        assert_eq!(DEFAULT_TIMEOUT_MS, 30_000);
        assert_eq!(MERGE_REQUEST_LIST_MAX_BYTES, 8_000_000);
    }

    #[test]
    fn summary_and_clone_url_shapes() {
        let summary: GitLabMergeRequestSummary = serde_json::from_str(
            r#"{"number":42,"title":"Ship","url":"https://gitlab.example.test/g/p/-/merge_requests/42","baseRefName":"main","headRefName":"feat/x","state":"open","isDraft":false}"#,
        )
        .expect("summary");
        assert_eq!(summary.number, 42);
        assert_eq!(summary.base_ref_name, "main");
        assert_eq!(summary.head_sha, None);
        let urls: GitLabRepositoryCloneUrls = serde_json::from_str(
            r#"{"nameWithOwner":"group/project","url":"https://gitlab.example.test/group/project.git","sshUrl":"git@gitlab.example.test:group/project.git"}"#,
        )
        .expect("urls");
        assert_eq!(urls.name_with_owner, "group/project");
        assert_eq!(urls.ssh_url, "git@gitlab.example.test:group/project.git");
    }
}

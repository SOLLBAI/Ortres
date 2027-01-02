#![allow(dead_code)]

//! Port of `packages/source-control-core/src/server/PullRequestProvider.ts` lines 1–305.
//!
//! The contract types used by these shared declarations are not generated in `ortres-types`; the
//! local mirrors below follow the shapes in `packages/contracts/src/pullRequest.ts`.

pub mod provider_diff_file_contents;

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestProviderError {
    pub provider: String,
    pub operation: String,
    pub reason: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<f64>,
    /// Why the host would not return a repository and what to change, in the reader's terms.
    /// Shown beside that repository in the list; `detail` is about the failed call instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl PullRequestProviderError {
    pub fn message(&self) -> String {
        format!(
            "{} failed in {}: {}",
            self.provider, self.operation, self.detail
        )
    }
}

impl fmt::Display for PullRequestProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PullRequestProviderError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestWatchFingerprint {
    pub status: String,
    pub remarks: String,
    /// True when `status` changes with every check and mergeability change, so pending work needs
    /// no detail read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covers_detail: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestProviderFailure {
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_hint: Option<String>,
}

// Contract mirrors (not generated in `ortres-types`).

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestStackMembership {
    pub number: i64,
    pub position: i64,
    pub size: i64,
    pub base: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestActor {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestLabel {
    pub name: String,
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCheck {
    pub name: String,
    pub status: String,
    pub description: Option<String>,
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestMergeCapabilities {
    pub merge: bool,
    pub squash: bool,
    pub rebase: bool,
    #[serde(rename = "fast-forward", skip_serializing_if = "Option::is_none")]
    pub fast_forward: Option<bool>,
    #[serde(rename = "mergeTrainsEnabled", skip_serializing_if = "Option::is_none")]
    pub merge_trains_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestViewerPermissions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_rebase: Option<bool>,
    pub actions: Vec<String>,
    pub comment: bool,
    pub resolve: bool,
    pub verdicts: Vec<String>,
    pub request_reviewers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_methods: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_change_request: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_edits: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestMergeQueueEntry {
    pub state: String,
    pub position: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestMergeQueueRemoval {
    pub id: String,
    pub removed_at: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestOmittedFileStat {
    pub path: String,
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReaction {
    pub content: String,
    pub count: i64,
    pub actors: Vec<String>,
    pub viewer_has_reacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestThreadComment {
    pub id: String,
    pub author: Option<PullRequestActor>,
    pub body: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<PullRequestReaction>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_edit: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestComment {
    pub id: String,
    pub kind: String,
    pub author: Option<PullRequestActor>,
    pub body: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    pub review_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<PullRequestReaction>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_edit: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<i64>,
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestThreadComment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_comments_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_resolve: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestOverviewThread {
    pub id: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestThreadComment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_comments_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_resolve: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCommit {
    pub oid: String,
    pub message_headline: String,
    pub committed_date: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<PullRequestActor>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<PullRequestStackMembership>,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<String>,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_required: Option<bool>,
    pub additions: i64,
    pub deletions: i64,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    pub updated_at: String,
    pub review_request_logins: Vec<String>,
    /// Absent where the host's listing does not name them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<PullRequestActor>>,
    pub labels: Vec<PullRequestLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_state: Option<String>,
    /// Absent where the host has no private change requests or names no visibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestSummary {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub head_branch: String,
    pub base_branch: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<PullRequestActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mergeability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_required: Option<bool>,
    /// Null means no stack; absent means not requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<PullRequestStackMembership>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// Absent means the read did not report auto-merge state, not that it is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_method: Option<String>,
    /// Set while the pull request waits in the host's merge queue; it also counts as auto-merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<PullRequestMergeQueueEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestStackLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub number: i64,
    pub head_branch: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestStack {
    pub id: String,
    pub number: i64,
    pub url: String,
    pub base: String,
    pub layers: Vec<ProviderChangeRequestStackLayer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestPage {
    pub items: Vec<ProviderChangeRequest>,
    pub truncated: bool,
    /// Offset-paged hosts must include malformed raw rows in their advance count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_advance: Option<i64>,
    /// Where a host that can only page from the top carries on: an opaque position past the last
    /// row delivered, handed back as the cursor's `resumeAfter`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<String>,
    pub continues: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderListCursor {
    /// Inclusive boundary: equal-time rows can span pages and must not be skipped.
    pub updated_before: String,
    pub delivered: i64,
    /// Rows already handed over at `updatedBefore`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<String>,
}

/// One search spans several repositories, so the rows seen at the boundary name theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAcrossListCursor {
    pub updated_before: String,
    pub delivered: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<Vec<ProviderRepositoryNumber>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRepositoryNumber {
    pub repository: String,
    pub number: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBatchedChangeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<PullRequestStackMembership>,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<String>,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_required: Option<bool>,
    pub additions: i64,
    pub deletions: i64,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    pub updated_at: String,
    pub review_request_logins: Vec<String>,
    /// Absent where the host's listing does not name them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<PullRequestActor>>,
    pub labels: Vec<PullRequestLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBatchedChangeRequestPage {
    pub items: Vec<ProviderBatchedChangeRequest>,
    pub truncated: bool,
    /// Repositories asked about that the page cannot vouch for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<Vec<String>>,
}

/// A check as the change request's checks name it, with its host-specific identity when available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCheckReference {
    pub name: String,
    pub url: Option<String>,
    /// Opaque provider identity obtained from the host, not from the caller or the display URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCheckLog {
    pub name: String,
    pub url: Option<String>,
    /// Null when the host holds no log for this check; `detail` says why.
    pub log: Option<String>,
    pub truncated: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCheckRerun {
    pub name: String,
    pub rerun: bool,
    pub detail: Option<String>,
}

static JOB_ID_PATTERNS: LazyLock<[Option<Regex>; 2]> = LazyLock::new(|| {
    [
        Regex::new(r"\/runs\/\d+\/jobs?\/(\d+)(?:[/?#]|$)").ok(),
        Regex::new(r"^https:\/\/[^/]+\/[^/]+\/[^/]+\/runs\/(\d+)(?:[/?#]|$)").ok(),
    ]
});

/// The job id of a GitHub Actions check run, from its run link or its job link.
pub fn git_hub_actions_job_id(url: Option<&str>) -> Option<String> {
    let url = url?;
    let patterns = &*JOB_ID_PATTERNS;
    if let Some(pattern) = patterns[0].as_ref()
        && let Some(captures) = pattern.captures(url)
        && let Some(job_id) = captures.get(1)
    {
        return Some(job_id.as_str().to_owned());
    }
    if let Some(pattern) = patterns[1].as_ref()
        && let Some(captures) = pattern.captures(url)
        && let Some(job_id) = captures.get(1)
    {
        return Some(job_id.as_str().to_owned());
    }
    None
}

/// Keeps one minified or progress-bar line from filling the agent's context.
pub const LOG_TAIL_MAX_CHARS: usize = 32_000;

/// The last `lines` lines of a log, where a failure usually is.
pub fn tail_log_lines(text: &str, lines: usize) -> (String, bool) {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let all: Vec<&str> = text.split('\n').collect();
    let start = if lines == 0 {
        0
    } else {
        all.len().saturating_sub(lines)
    };
    let log = all[start..].join("\n");
    let units: Vec<u16> = log.encode_utf16().collect();
    if units.len() > LOG_TAIL_MAX_CHARS {
        let start_unit = units.len() - LOG_TAIL_MAX_CHARS;
        (String::from_utf16_lossy(&units[start_unit..]), true)
    } else {
        (log, all.len() > lines)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestStat {
    pub repository: String,
    pub number: i64,
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<PullRequestStackMembership>,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<String>,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_required: Option<bool>,
    pub additions: i64,
    pub deletions: i64,
    pub created_at: String,
    pub updated_at: String,
    pub review_request_logins: Vec<String>,
    pub labels: Vec<PullRequestLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_can_modify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub body: String,
    pub changed_files: i64,
    pub merged_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<PullRequestActor>,
    pub closed_at: Option<String>,
    pub reviewers: Vec<PullRequestActor>,
    pub checks: Vec<PullRequestCheck>,
    pub merge_capabilities: PullRequestMergeCapabilities,
    pub viewer_permissions: PullRequestViewerPermissions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_comparison: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind_by: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_method: Option<String>,
    /// Set while the pull request waits in the host's merge queue; it also counts as auto-merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<PullRequestMergeQueueEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_threads_block_merge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_approvals_required: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_queue_removal: Option<PullRequestMergeQueueRemoval>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChangeRequestActivity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<PullRequestActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<PullRequestActor>>,
    pub comments: Vec<PullRequestComment>,
    pub comment_count: i64,
    pub comments_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_threads_truncated: Option<bool>,
    pub review_threads: Vec<PullRequestReviewThread>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview_threads: Option<Vec<PullRequestOverviewThread>>,
    pub commits: Vec<PullRequestCommit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<PullRequestReaction>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiffSlice {
    pub patch: String,
    /// Content was omitted within this slice.
    pub truncated: bool,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted_file_stats: Option<Vec<PullRequestOmittedFileStat>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withheld_files_readable: Option<bool>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn listed_row() -> serde_json::Value {
        serde_json::json!({
            "number": 7, "title": "Change", "url": "https://example.test/7", "author": null,
            "headBranch": "feature", "baseBranch": "main", "state": "open", "isDraft": false,
            "mergeability": "unknown", "additions": 1, "deletions": 2,
            "createdAt": "2026-07-01T00:00:00Z", "updatedAt": "2026-07-02T00:00:00Z",
            "reviewRequestLogins": [], "labels": []
        })
    }

    // PullRequestProvider.ts:110
    #[test]
    fn a_row_without_assignees_leaves_the_key_out() {
        let row: ProviderChangeRequest = serde_json::from_value(listed_row()).unwrap();
        assert_eq!(row.assignees, None);
        let sent = serde_json::to_value(&row).unwrap();
        assert!(sent.get("assignees").is_none());
    }

    // PullRequestProvider.ts:110
    #[test]
    fn a_rows_assignees_are_passed_on() {
        let mut listed = listed_row();
        let assignees = serde_json::json!([{ "login": "julius", "name": null, "avatarUrl": null }]);
        listed["assignees"] = assignees.clone();
        let row: ProviderChangeRequest = serde_json::from_value(listed).unwrap();
        let sent = serde_json::to_value(&row).unwrap();
        assert_eq!(sent["assignees"], assignees);
    }

    #[test]
    fn git_hub_actions_job_id_reads_job_and_run_links() {
        assert_eq!(git_hub_actions_job_id(None), None);
        assert_eq!(
            git_hub_actions_job_id(Some(
                "https://github.com/owner/repo/actions/runs/123/jobs/456"
            )),
            Some("456".to_owned())
        );
        assert_eq!(
            git_hub_actions_job_id(Some("https://github.com/owner/repo/runs/789")),
            Some("789".to_owned())
        );
        assert_eq!(
            git_hub_actions_job_id(Some(
                "https://github.com/owner/repo/runs/123/jobs/456?check_suite_focus=true"
            )),
            Some("456".to_owned())
        );
        assert_eq!(
            git_hub_actions_job_id(Some("https://github.com/owner/repo/runs/789#step")),
            Some("789".to_owned())
        );
        assert_eq!(
            git_hub_actions_job_id(Some("https://example.com/owner/repo/actions/runs/789")),
            None
        );
        assert_eq!(git_hub_actions_job_id(Some("not a url")), None);
    }

    #[test]
    fn tail_log_lines_keeps_requested_tail_and_reports_truncation() {
        assert_eq!(
            tail_log_lines("one\ntwo\nthree\n", 2),
            ("two\nthree".to_owned(), true)
        );
        assert_eq!(
            tail_log_lines("one\ntwo\nthree\n", 3),
            ("one\ntwo\nthree".to_owned(), false)
        );
        assert_eq!(
            tail_log_lines("one\ntwo\nthree\n", 5),
            ("one\ntwo\nthree".to_owned(), false)
        );
        assert_eq!(tail_log_lines("only\n", 1), ("only".to_owned(), false));
    }

    #[test]
    fn tail_log_lines_caps_the_log_length() {
        assert_eq!(LOG_TAIL_MAX_CHARS, 32_000);
        let long = format!("a{}b", "x".repeat(LOG_TAIL_MAX_CHARS));
        let (log, truncated) = tail_log_lines(&long, 1);
        assert!(truncated);
        assert_eq!(log.encode_utf16().count(), LOG_TAIL_MAX_CHARS);
        assert!(log.ends_with('b'));
        assert!(!log.starts_with('a'));

        let lines = (0..=LOG_TAIL_MAX_CHARS)
            .map(|_| "x")
            .collect::<Vec<_>>()
            .join("\n");
        let (log, truncated) = tail_log_lines(&lines, usize::MAX);
        assert!(truncated);
        assert_eq!(log.len(), LOG_TAIL_MAX_CHARS);
    }

    #[test]
    fn error_message_matches_driver_error_shape() {
        let error = PullRequestProviderError {
            provider: "github".to_owned(),
            operation: "list".to_owned(),
            reason: "failed".to_owned(),
            detail: "boom".to_owned(),
            retry_at: None,
            access_hint: None,
            cause: None,
        };
        assert_eq!(error.message(), "github failed in list: boom");
        assert_eq!(error.to_string(), "github failed in list: boom");
    }
}

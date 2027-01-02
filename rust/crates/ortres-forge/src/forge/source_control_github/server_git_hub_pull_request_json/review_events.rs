#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 306–621 (part 2 of 5).
//!
//! Declarations: `REVIEW_EVENTS`, `gitHubReviewPosition`, `buildReviewSubmission`,
//! `GitHubPullRequestListItem`, `GitHubPullRequestDetail`, `GitHubWorkflowRunApproval`,
//! `GitHubPullRequestHead`, `GitHubPullRequestActivity`, `nextCursorOf`,
//! `toPullRequestViewerFields`, `toActor`, `RequestedTeamFields`, `toRequestedTeam`,
//! `toCommitActor`, `toGraphqlCommitActor`, `toState`, `toMergeability`, `toMergeMethod`,
//! `toPullRequestActionSummary`, `toReviewDecisionWithReviews`, plus `toReviewDecision`,
//! `toLabels`, `toReviewRequestLogins`, `hasTeamReviewRequest`, `toCheckStatus`.
//! Part 1 (`server_git_hub_pull_request_json.rs`, #2136) holds the shared
//! schemas; the `@ortres/contracts` PR types are not in `ortres-types` yet, so
//! the fields this part returns are modelled locally.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `REVIEW_EVENTS`.
pub const REVIEW_EVENTS: [(&str, &str); 3] = [
    ("comment", "COMMENT"),
    ("approve", "APPROVE"),
    ("request-changes", "REQUEST_CHANGES"),
];

pub fn review_event(verdict: &str) -> Option<&'static str> {
    REVIEW_EVENTS
        .iter()
        .find(|(key, _)| *key == verdict)
        .map(|(_, event)| *event)
}

/// `PullRequestReviewPosition`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PullRequestReviewPosition {
    #[serde(rename = "added")]
    Added {
        #[serde(rename = "newLine")]
        new_line: u64,
    },
    #[serde(rename = "deleted")]
    Deleted {
        #[serde(rename = "oldLine")]
        old_line: u64,
    },
    #[serde(rename = "context")]
    Context {
        #[serde(rename = "oldLine")]
        old_line: u64,
        #[serde(rename = "newLine")]
        new_line: u64,
        side: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitHubReviewLine {
    pub line: u64,
    pub side: &'static str,
}

pub fn git_hub_review_position(position: &PullRequestReviewPosition) -> GitHubReviewLine {
    match position {
        PullRequestReviewPosition::Added { new_line } => GitHubReviewLine {
            line: *new_line,
            side: "RIGHT",
        },
        PullRequestReviewPosition::Deleted { old_line } => GitHubReviewLine {
            line: *old_line,
            side: "LEFT",
        },
        PullRequestReviewPosition::Context {
            old_line,
            new_line,
            side,
        } => {
            if side == "left" {
                GitHubReviewLine {
                    line: *old_line,
                    side: "LEFT",
                }
            } else {
                GitHubReviewLine {
                    line: *new_line,
                    side: "RIGHT",
                }
            }
        }
    }
}

/// `PullRequestReviewCommentDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewCommentDraft {
    pub path: String,
    pub position: PullRequestReviewPosition,
    #[serde(
        rename = "startPosition",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub start_position: Option<PullRequestReviewPosition>,
    pub body: String,
}

/// `ReviewSubmissionSchema` body entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewSubmissionComment {
    pub path: String,
    #[serde(rename = "start_line", skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(rename = "start_side", skip_serializing_if = "Option::is_none")]
    pub start_side: Option<String>,
    pub line: u64,
    pub side: String,
    pub body: String,
}

/// `ReviewSubmissionSchema`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewSubmission {
    #[serde(rename = "commit_id", default, skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
    pub event: String,
    pub body: String,
    pub comments: Vec<ReviewSubmissionComment>,
}

pub fn build_review_submission(
    verdict: &str,
    body: &str,
    comments: &[PullRequestReviewCommentDraft],
    expected_head_sha: Option<&str>,
) -> ReviewSubmission {
    ReviewSubmission {
        commit_id: expected_head_sha.map(str::to_string),
        event: review_event(verdict).unwrap_or("COMMENT").to_string(),
        body: body.to_string(),
        comments: comments
            .iter()
            .map(|comment| {
                let end = git_hub_review_position(&comment.position);
                let start = comment.start_position.as_ref().map(git_hub_review_position);
                // GitHub refuses a start that is the end itself, so a one-line range is sent as one line.
                let ranged =
                    start.is_some_and(|start| start.line != end.line || start.side != end.side);
                ReviewSubmissionComment {
                    path: comment.path.clone(),
                    start_line: if ranged { start.map(|s| s.line) } else { None },
                    start_side: if ranged {
                        start.map(|s| s.side.to_string())
                    } else {
                        None
                    },
                    line: end.line,
                    side: end.side.to_string(),
                    body: comment.body.clone(),
                }
            })
            .collect(),
    }
}

/// `PullRequestActor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
}

/// `PullRequestLabel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestLabel {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

/// `PullRequestStackMembership` (opaque here).
pub type PullRequestStackMembership = Value;

/// `PullRequestState`.
pub type PullRequestState = String;
/// `PullRequestMergeability`.
pub type PullRequestMergeability = String;
/// `PullRequestReviewDecision`.
pub type PullRequestReviewDecision = String;
/// `PullRequestChecksState`.
pub type PullRequestChecksState = String;
/// `PullRequestMergeMethod`.
pub type PullRequestMergeMethod = String;
/// `PullRequestCheckStatus`.
pub type PullRequestCheckStatus = String;
/// `PullRequestComment` / `PullRequestCommit` / `PullRequestCheck` (opaque here).
pub type PullRequestComment = Value;
pub type PullRequestCommit = Value;
pub type PullRequestCheck = Value;

/// `GitHubPullRequestListItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitHubPullRequestListItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<PullRequestStackMembership>,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    #[serde(rename = "headBranch")]
    pub head_branch: String,
    #[serde(rename = "baseBranch")]
    pub base_branch: String,
    pub state: PullRequestState,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    pub mergeability: PullRequestMergeability,
    #[serde(rename = "reviewDecision")]
    pub review_decision: Option<PullRequestReviewDecision>,
    pub additions: u64,
    pub deletions: u64,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "reviewRequestLogins")]
    pub review_request_logins: Vec<String>,
    #[serde(rename = "hasTeamReviewRequest")]
    pub has_team_review_request: bool,
    pub labels: Vec<PullRequestLabel>,
    #[serde(rename = "checksState")]
    pub checks_state: Option<PullRequestChecksState>,
}

/// `GitHubPullRequestDetail`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitHubPullRequestDetail {
    #[serde(flatten)]
    pub list_item: GitHubPullRequestListItem,
    #[serde(
        rename = "isCrossRepository",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub is_cross_repository: Option<bool>,
    #[serde(rename = "headRepositoryOwner")]
    pub head_repository_owner: Option<String>,
    #[serde(
        rename = "headRepositoryNameWithOwner",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_repository_name_with_owner: Option<Option<String>>,
    #[serde(rename = "headSha", default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<Option<String>>,
    pub body: String,
    #[serde(rename = "changedFiles")]
    pub changed_files: u64,
    #[serde(rename = "mergedAt")]
    pub merged_at: Option<String>,
    #[serde(rename = "closedAt")]
    pub closed_at: Option<String>,
    pub checks: Vec<PullRequestCheck>,
    #[serde(
        rename = "autoMergeEnabled",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_merge_enabled: Option<bool>,
    #[serde(
        rename = "autoMergeMethod",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_merge_method: Option<PullRequestMergeMethod>,
    #[serde(
        rename = "mergeQueue",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_queue: Option<crate::server_pull_request_provider::PullRequestMergeQueueEntry>,
}

/// `GitHubWorkflowRunApproval`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubWorkflowRunApproval {
    pub id: u64,
    pub name: String,
    pub url: Option<String>,
}

/// `GitHubPullRequestHead`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubPullRequestHead {
    pub number: u64,
    #[serde(rename = "headSha")]
    pub head_sha: String,
    #[serde(
        rename = "isCrossRepository",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub is_cross_repository: Option<bool>,
    #[serde(rename = "headRepositoryOwner")]
    pub head_repository_owner: Option<String>,
}

/// `GitHubPullRequestActivity`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitHubPullRequestActivity {
    pub author: Option<PullRequestActor>,
    pub comments: Vec<PullRequestComment>,
    pub commits: Vec<PullRequestCommit>,
    pub truncated: bool,
}

/// `PageInfoFields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageInfoFields {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

/// GitHub returns endCursor even on the last page; hasNextPage is authoritative.
pub fn next_cursor_of(page_info: Option<&PageInfoFields>) -> Option<String> {
    match page_info {
        Some(info) if info.has_next_page => trimmed(info.end_cursor.as_deref()),
        _ => None,
    }
}

/// Defer unknown update access to the host; unknown authorship grants no author actions.
pub fn to_pull_request_viewer_fields(
    viewer_can_update: Option<bool>,
    viewer_did_author: Option<bool>,
) -> (bool, bool) {
    (
        viewer_can_update != Some(false),
        viewer_did_author == Some(true),
    )
}

/// `ActorFields`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActorFields {
    pub login: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub typename: Option<String>,
}

pub fn to_actor(raw: Option<&ActorFields>) -> Option<PullRequestActor> {
    let raw = raw?;
    let login = trimmed(raw.login.as_deref())?;
    Some(PullRequestActor {
        login,
        name: trimmed(raw.name.as_deref()),
        avatar_url: trimmed(raw.avatar_url.as_deref()),
        is_bot: if raw.typename.as_deref() == Some("Bot") {
            Some(true)
        } else {
            None
        },
    })
}

/// `RequestedTeamFields`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RequestedTeamFields {
    pub combined_slug: Option<String>,
    pub team_name: Option<String>,
    pub team_avatar_url: Option<String>,
}

/// org/slug avoids collisions with user logins and verdicts.
pub fn to_requested_team(raw: Option<&RequestedTeamFields>) -> Option<PullRequestActor> {
    let raw = raw?;
    let login = trimmed(raw.combined_slug.as_deref())?;
    Some(PullRequestActor {
        login,
        name: trimmed(raw.team_name.as_deref()),
        avatar_url: trimmed(raw.team_avatar_url.as_deref()),
        is_bot: None,
    })
}

/// Unlinked commit signatures have no login; preserve name/email so co-authors remain visible.
pub fn to_commit_actor(
    login: Option<&str>,
    name: Option<&str>,
    email: Option<&str>,
) -> Option<PullRequestActor> {
    let login = trimmed(login)
        .or_else(|| trimmed(name))
        .or_else(|| trimmed(email))?;
    Some(PullRequestActor {
        login,
        name: trimmed(name),
        avatar_url: None,
        is_bot: None,
    })
}

pub fn to_graphql_commit_actor(
    name: Option<&str>,
    avatar_url: Option<&str>,
    user_login: Option<&str>,
) -> Option<PullRequestActor> {
    let login = trimmed(user_login).or_else(|| trimmed(name))?;
    Some(PullRequestActor {
        login,
        name: trimmed(name),
        avatar_url: trimmed(avatar_url),
        is_bot: None,
    })
}

pub fn to_state(state: Option<&str>, merged_at: Option<&str>) -> PullRequestState {
    if trimmed(merged_at).is_some() {
        return "merged".to_string();
    }
    match state.unwrap_or("").trim().to_uppercase().as_str() {
        "MERGED" => "merged".to_string(),
        "CLOSED" => "closed".to_string(),
        _ => "open".to_string(),
    }
}

pub fn to_mergeability(value: Option<&str>) -> PullRequestMergeability {
    match value.unwrap_or("").trim().to_uppercase().as_str() {
        "MERGEABLE" => "mergeable".to_string(),
        "CONFLICTING" => "conflicting".to_string(),
        _ => "unknown".to_string(),
    }
}

pub fn to_merge_method(value: Option<&str>) -> Option<PullRequestMergeMethod> {
    match value.unwrap_or("").trim().to_uppercase().as_str() {
        "MERGE" => Some("merge".to_string()),
        "SQUASH" => Some("squash".to_string()),
        "REBASE" => Some("rebase".to_string()),
        _ => None,
    }
}

/// `PullRequestActionSummary` (fields this part reads).
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestActionSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub state: Option<String>,
    pub is_draft: bool,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub author: Option<ActorFields>,
    pub head_ref_oid: String,
    pub auto_merge_request: Option<AutoMergeRequest>,
    pub is_in_merge_queue: Option<bool>,
    pub merge_queue_entry: Option<crate::server_git_hub_pull_request_json::MergeQueueEntryFields>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMergeRequest {
    pub merge_method: Option<String>,
}

/// `ProviderChangeRequestSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderChangeRequestSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    #[serde(rename = "headBranch")]
    pub head_branch: String,
    #[serde(rename = "baseBranch")]
    pub base_branch: String,
    pub state: PullRequestState,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(rename = "closedAt", default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    pub author: Option<PullRequestActor>,
    #[serde(rename = "headSha")]
    pub head_sha: String,
    #[serde(rename = "autoMergeEnabled")]
    pub auto_merge_enabled: bool,
    #[serde(
        rename = "autoMergeMethod",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_merge_method: Option<PullRequestMergeMethod>,
    #[serde(
        rename = "mergeQueue",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_queue: Option<crate::server_pull_request_provider::PullRequestMergeQueueEntry>,
}

pub fn to_pull_request_action_summary(
    raw: Option<&PullRequestActionSummary>,
) -> Option<ProviderChangeRequestSummary> {
    let raw = raw?;
    let auto_merge_method = raw
        .auto_merge_request
        .as_ref()
        .and_then(|request| to_merge_method(request.merge_method.as_deref()));
    Some(ProviderChangeRequestSummary {
        number: raw.number,
        title: raw.title.clone(),
        url: raw.url.clone(),
        head_branch: raw.head_ref_name.clone(),
        base_branch: raw.base_ref_name.clone(),
        state: to_state(raw.state.as_deref(), raw.merged_at.as_deref()),
        is_draft: raw.is_draft,
        updated_at: raw.updated_at.clone(),
        merged_at: trimmed(raw.merged_at.as_deref()),
        closed_at: trimmed(raw.closed_at.as_deref()),
        author: to_actor(raw.author.as_ref()),
        head_sha: raw.head_ref_oid.clone(),
        auto_merge_enabled: raw.auto_merge_request.is_some() || raw.is_in_merge_queue == Some(true),
        auto_merge_method,
        merge_queue: crate::server_git_hub_pull_request_json::merge_queue_entry(
            raw.is_in_merge_queue,
            raw.merge_queue_entry.as_ref(),
        ),
    })
}

/// `LatestReviewFields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestReviewFields {
    pub state: Option<String>,
    pub is_minimized: bool,
}

/**
 * Prefer GitHub's reviewDecision; only use latest reviews when it is absent (e.g. bot approvals).
 * A review a maintainer hid casts no verdict.
 */
pub fn to_review_decision_with_reviews(
    value: Option<&str>,
    reviews: Option<&[LatestReviewFields]>,
) -> Option<PullRequestReviewDecision> {
    let summarized = to_review_decision(value);
    if summarized.as_deref() == Some("approved")
        || summarized.as_deref() == Some("changes-requested")
    {
        return summarized;
    }
    let states: std::collections::HashSet<String> = reviews
        .unwrap_or(&[])
        .iter()
        .filter(|review| !review.is_minimized)
        .map(|review| review.state.as_deref().unwrap_or("").trim().to_uppercase())
        .collect();
    if states.contains("CHANGES_REQUESTED") {
        return Some("changes-requested".to_string());
    }
    if summarized.is_none() && states.contains("APPROVED") {
        return Some("approved".to_string());
    }
    summarized
}

pub fn to_review_decision(value: Option<&str>) -> Option<PullRequestReviewDecision> {
    match value.unwrap_or("").trim().to_uppercase().as_str() {
        "APPROVED" => Some("approved".to_string()),
        "CHANGES_REQUESTED" => Some("changes-requested".to_string()),
        "REVIEW_REQUIRED" => Some("review-required".to_string()),
        _ => None,
    }
}

/// `LabelFields`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelFields {
    pub name: Option<String>,
    pub color: Option<String>,
    pub description: Option<String>,
}

pub fn to_labels(raw: Option<&[LabelFields]>) -> Vec<PullRequestLabel> {
    raw.unwrap_or(&[])
        .iter()
        .filter_map(|label| {
            trimmed(label.name.as_deref()).map(|name| PullRequestLabel {
                name,
                color: trimmed(label.color.as_deref()),
                description: trimmed(label.description.as_deref()),
            })
        })
        .collect()
}

/// `ReviewRequestFields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequestFields {
    pub login: Option<String>,
    pub slug: Option<String>,
    pub name: Option<String>,
}

pub fn to_review_request_logins(raw: Option<&[ReviewRequestFields]>) -> Vec<String> {
    raw.unwrap_or(&[])
        .iter()
        .filter_map(|request| trimmed(request.login.as_deref()))
        .collect()
}

pub fn has_team_review_request(raw: Option<&[ReviewRequestFields]>) -> bool {
    raw.unwrap_or(&[]).iter().any(|request| {
        trimmed(request.login.as_deref()).is_none()
            && (trimmed(request.slug.as_deref()).is_some()
                || trimmed(request.name.as_deref()).is_some())
    })
}

/// `CheckFields`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckFields {
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub state: Option<String>,
}

pub fn to_check_status(raw: &CheckFields) -> PullRequestCheckStatus {
    let status = raw.status.as_deref().map(|s| s.trim().to_uppercase());
    if let Some(status) = &status
        && status != "COMPLETED"
        && !status.is_empty()
    {
        return "pending".to_string();
    }
    match raw
        .conclusion
        .as_deref()
        .or(raw.state.as_deref())
        .unwrap_or("")
        .trim()
        .to_uppercase()
        .as_str()
    {
        "SUCCESS" => "success".to_string(),
        "ACTION_REQUIRED" => "action-required".to_string(),
        "FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" => "failure".to_string(),
        "CANCELLED" => "cancelled".to_string(),
        "SKIPPED" => "skipped".to_string(),
        "PENDING" | "EXPECTED" => "pending".to_string(),
        _ => "neutral".to_string(),
    }
}

fn trimmed(value: Option<&str>) -> Option<String> {
    let value = value?.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    });
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS buildReviewSubmission cases (part 2 slice)
    #[test]
    fn builds_review_submissions_with_ranged_lines() {
        let submission = build_review_submission(
            "comment",
            "Looks good",
            &[
                PullRequestReviewCommentDraft {
                    path: "src/lib.rs".to_string(),
                    position: PullRequestReviewPosition::Added { new_line: 10 },
                    start_position: None,
                    body: "hi".to_string(),
                },
                PullRequestReviewCommentDraft {
                    path: "src/lib.rs".to_string(),
                    position: PullRequestReviewPosition::Added { new_line: 12 },
                    start_position: Some(PullRequestReviewPosition::Added { new_line: 10 }),
                    body: "range".to_string(),
                },
                PullRequestReviewCommentDraft {
                    path: "src/lib.rs".to_string(),
                    position: PullRequestReviewPosition::Deleted { old_line: 3 },
                    start_position: Some(PullRequestReviewPosition::Deleted { old_line: 3 }),
                    body: "one line".to_string(),
                },
            ],
            Some("abc123"),
        );
        assert_eq!(submission.commit_id.as_deref(), Some("abc123"));
        assert_eq!(submission.event, "COMMENT");
        assert_eq!(submission.comments.len(), 3);
        assert_eq!(submission.comments[0].start_line, None);
        assert_eq!(submission.comments[0].line, 10);
        assert_eq!(submission.comments[0].side, "RIGHT");
        assert_eq!(submission.comments[1].start_line, Some(10));
        assert_eq!(submission.comments[1].start_side.as_deref(), Some("RIGHT"));
        assert_eq!(
            submission.comments[2].start_line, None,
            "same-line range collapses"
        );
        assert_eq!(submission.comments[2].side, "LEFT");

        let approved = build_review_submission("approve", "", &[], None);
        assert_eq!(approved.event, "APPROVE");
        assert_eq!(approved.commit_id, None);
        let changes = build_review_submission("request-changes", "", &[], None);
        assert_eq!(changes.event, "REQUEST_CHANGES");
    }

    #[test]
    fn review_positions_map_by_kind_and_side() {
        assert_eq!(
            git_hub_review_position(&PullRequestReviewPosition::Added { new_line: 5 }),
            GitHubReviewLine {
                line: 5,
                side: "RIGHT"
            }
        );
        assert_eq!(
            git_hub_review_position(&PullRequestReviewPosition::Deleted { old_line: 4 }),
            GitHubReviewLine {
                line: 4,
                side: "LEFT"
            }
        );
        assert_eq!(
            git_hub_review_position(&PullRequestReviewPosition::Context {
                old_line: 4,
                new_line: 5,
                side: "left".to_string(),
            }),
            GitHubReviewLine {
                line: 4,
                side: "LEFT"
            }
        );
        assert_eq!(
            git_hub_review_position(&PullRequestReviewPosition::Context {
                old_line: 4,
                new_line: 5,
                side: "right".to_string(),
            }),
            GitHubReviewLine {
                line: 5,
                side: "RIGHT"
            }
        );
    }

    // TS toState / toMergeability / toMergeMethod / review-decision cases (part 2 slice)
    #[test]
    fn state_mergeability_and_methods_map_like_github() {
        assert_eq!(
            to_state(Some("OPEN"), Some("2026-01-01T00:00:00Z")),
            "merged"
        );
        assert_eq!(to_state(Some("MERGED"), None), "merged");
        assert_eq!(to_state(Some("CLOSED"), None), "closed");
        assert_eq!(to_state(Some("open"), None), "open");
        assert_eq!(to_state(None, None), "open");

        assert_eq!(to_mergeability(Some("MERGEABLE")), "mergeable");
        assert_eq!(to_mergeability(Some(" conflicting ")), "conflicting");
        assert_eq!(to_mergeability(Some("DIRTY")), "unknown");
        assert_eq!(to_mergeability(None), "unknown");

        assert_eq!(to_merge_method(Some("MERGE")).as_deref(), Some("merge"));
        assert_eq!(to_merge_method(Some("squash")).as_deref(), Some("squash"));
        assert_eq!(to_merge_method(Some("REBASE")).as_deref(), Some("rebase"));
        assert_eq!(to_merge_method(Some("UNKNOWN")), None);

        assert_eq!(
            to_review_decision(Some("APPROVED")).as_deref(),
            Some("approved")
        );
        assert_eq!(
            to_review_decision(Some("changes_requested")).as_deref(),
            Some("changes-requested")
        );
        assert_eq!(
            to_review_decision(Some("REVIEW_REQUIRED")).as_deref(),
            Some("review-required")
        );
        assert_eq!(to_review_decision(None), None);
    }

    #[test]
    fn review_decision_prefers_github_then_latest_reviews() {
        let approved = vec![LatestReviewFields {
            state: Some("APPROVED".to_string()),
            is_minimized: false,
        }];
        let requested = vec![LatestReviewFields {
            state: Some("CHANGES_REQUESTED".to_string()),
            is_minimized: false,
        }];
        assert_eq!(
            to_review_decision_with_reviews(Some("APPROVED"), Some(requested.as_slice()))
                .as_deref(),
            Some("approved")
        );
        assert_eq!(
            to_review_decision_with_reviews(None, Some(approved.as_slice())).as_deref(),
            Some("approved")
        );
        assert_eq!(
            to_review_decision_with_reviews(None, Some(requested.as_slice())).as_deref(),
            Some("changes-requested")
        );
        assert_eq!(
            to_review_decision_with_reviews(Some("REVIEW_REQUIRED"), Some(approved.as_slice()))
                .as_deref(),
            Some("review-required")
        );
        let hidden = vec![LatestReviewFields {
            state: Some("APPROVED".to_string()),
            is_minimized: true,
        }];
        assert_eq!(
            to_review_decision_with_reviews(None, Some(hidden.as_slice())),
            None
        );
        assert_eq!(to_review_decision_with_reviews(None, None), None);
    }

    #[test]
    fn actors_labels_and_requests_trim_and_filter() {
        let actor = to_actor(Some(&ActorFields {
            login: Some(" octocat ".to_string()),
            name: Some(" The Octocat ".to_string()),
            avatar_url: Some(" https://example.test/a.png ".to_string()),
            typename: Some("Bot".to_string()),
        }))
        .expect("actor");
        assert_eq!(actor.login, "octocat");
        assert_eq!(actor.name.as_deref(), Some("The Octocat"));
        assert_eq!(
            actor.avatar_url.as_deref(),
            Some("https://example.test/a.png")
        );
        assert_eq!(actor.is_bot, Some(true));
        assert_eq!(to_actor(None), None);
        assert_eq!(to_actor(Some(&ActorFields::default())), None);

        let team = to_requested_team(Some(&RequestedTeamFields {
            combined_slug: Some("acme/platform".to_string()),
            team_name: Some("Platform".to_string()),
            team_avatar_url: None,
        }))
        .expect("team");
        assert_eq!(team.login, "acme/platform");
        assert_eq!(to_requested_team(None), None);

        let commit_actor =
            to_commit_actor(None, Some("Ada"), Some("ada@example.test")).expect("commit actor");
        assert_eq!(commit_actor.login, "Ada");
        assert_eq!(commit_actor.avatar_url, None);
        let graphql_actor =
            to_graphql_commit_actor(None, Some("https://example.test/a.png"), Some("ada"))
                .expect("graphql actor");
        assert_eq!(graphql_actor.login, "ada");

        let labels = to_labels(Some(&[
            LabelFields {
                name: Some(" bug ".to_string()),
                color: Some("#f00".to_string()),
                description: None,
            },
            LabelFields::default(),
        ]));
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].name, "bug");

        let requests = vec![
            ReviewRequestFields {
                login: Some("octocat".to_string()),
                slug: None,
                name: None,
            },
            ReviewRequestFields {
                login: None,
                slug: Some("platform".to_string()),
                name: None,
            },
        ];
        assert_eq!(to_review_request_logins(Some(&requests)), ["octocat"]);
        assert!(has_team_review_request(Some(&requests)));
        assert!(!has_team_review_request(None));
    }

    #[test]
    fn viewer_fields_cursor_and_check_status() {
        assert_eq!(to_pull_request_viewer_fields(None, None), (true, false));
        assert_eq!(
            to_pull_request_viewer_fields(Some(false), Some(true)),
            (false, true)
        );
        assert_eq!(
            to_pull_request_viewer_fields(Some(true), Some(false)),
            (true, false)
        );

        let page = PageInfoFields {
            has_next_page: true,
            end_cursor: Some("cursor-1".to_string()),
        };
        assert_eq!(next_cursor_of(Some(&page)).as_deref(), Some("cursor-1"));
        let last = PageInfoFields {
            has_next_page: false,
            end_cursor: Some("cursor-1".to_string()),
        };
        assert_eq!(next_cursor_of(Some(&last)), None);
        assert_eq!(next_cursor_of(None), None);

        assert_eq!(
            to_check_status(&CheckFields {
                status: Some("IN_PROGRESS".to_string()),
                conclusion: None,
                state: None,
            }),
            "pending"
        );
        assert_eq!(
            to_check_status(&CheckFields {
                status: Some("COMPLETED".to_string()),
                conclusion: Some("SUCCESS".to_string()),
                state: None,
            }),
            "success"
        );
        assert_eq!(
            to_check_status(&CheckFields {
                status: Some("COMPLETED".to_string()),
                conclusion: Some("FAILURE".to_string()),
                state: None,
            }),
            "failure"
        );
        assert_eq!(
            to_check_status(&CheckFields {
                status: None,
                conclusion: None,
                state: Some("PENDING".to_string()),
            }),
            "pending"
        );
        assert_eq!(to_check_status(&CheckFields::default()), "neutral");
    }

    #[test]
    fn action_summary_maps_auto_merge() {
        let summary = to_pull_request_action_summary(Some(&PullRequestActionSummary {
            number: 42,
            title: "Ship it".to_string(),
            url: "https://github.com/acme/web/pull/42".to_string(),
            head_ref_name: "feat/x".to_string(),
            base_ref_name: "main".to_string(),
            state: Some("OPEN".to_string()),
            is_draft: false,
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            merged_at: None,
            closed_at: None,
            author: Some(ActorFields {
                login: Some("octocat".to_string()),
                name: None,
                avatar_url: None,
                typename: None,
            }),
            head_ref_oid: "abc123".to_string(),
            auto_merge_request: Some(AutoMergeRequest {
                merge_method: Some("SQUASH".to_string()),
            }),
            is_in_merge_queue: None,
            merge_queue_entry: None,
        }))
        .expect("summary");
        assert_eq!(summary.number, 42);
        assert_eq!(summary.head_branch, "feat/x");
        assert!(summary.auto_merge_enabled);
        assert_eq!(summary.auto_merge_method.as_deref(), Some("squash"));
        assert_eq!(summary.author.expect("author").login, "octocat");
        assert_eq!(to_pull_request_action_summary(None), None);
    }
}

#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 621–931 (part 3 of 5).
//!
//! Declarations: `UNSET_TIMESTAMP`, `STILL_RUNNING`, `realTimestamp`,
//! `isNamelessCheck`, `PULL_REQUEST_EVENTS`, `toCheckEntries`, `rollupChecksState`,
//! `toChecks`, `isReviewVerdict`, `RemarkFields`, `toComments`, `toCommits`,
//! `toListItem`, `DetailFields`, `toDetail`, `decodeUnknownList`. Part 1
//! (`server_git_hub_pull_request_json.rs`, #2136) holds the shared schemas;
//! part 2 (`review_events.rs`) holds the actor/state/label mappers this part
//! reuses. The `dedupeChecks`/`rollupCheckStatuses` helpers from
//! `pullRequestChecks` (#1998) are reimplemented locally here.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::server_pull_request_checks as checks;

// Part-2 mapper types (`review_events.rs`, #2203) are not on this branch's base,
// so the shared shapes this part reads are modelled locally below.
mod shared {
    use serde::{Deserialize, Serialize};

    /// `ActorFields`.
    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ActorFields {
        pub login: Option<String>,
        pub name: Option<String>,
        #[serde(rename = "avatarUrl")]
        pub avatar_url: Option<String>,
        #[serde(rename = "__typename")]
        pub typename: Option<String>,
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

    /// `LabelFields`.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct LabelFields {
        pub name: Option<String>,
        pub color: Option<String>,
        pub description: Option<String>,
    }

    /// `LatestReviewFields`.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct LatestReviewFields {
        pub state: Option<String>,
        pub is_minimized: bool,
    }

    /// `ReviewRequestFields`.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct ReviewRequestFields {
        pub login: Option<String>,
        pub slug: Option<String>,
        pub name: Option<String>,
    }

    /// `CheckFields` (part-2 shape; see `unset_timestamp::CheckFields` alias below).
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct CheckFields {
        pub status: Option<String>,
        pub conclusion: Option<String>,
        pub state: Option<String>,
        pub name: Option<String>,
        pub context: Option<String>,
    }

    pub type PullRequestCheckStatus = String;
    pub type PullRequestState = String;
    pub type PullRequestMergeability = String;
    pub type PullRequestReviewDecision = String;
    pub type PullRequestChecksState = String;
    pub type PullRequestMergeMethod = String;

    /// `GitHubPullRequestListItem`.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct GitHubPullRequestListItem {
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub assignees: Option<Vec<PullRequestActor>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub stack: Option<crate::server_pull_request_provider::PullRequestStackMembership>,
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
        pub checks: Vec<super::PullRequestCheck>,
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

    pub fn trimmed(value: Option<&str>) -> Option<String> {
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

    pub fn to_review_decision(value: Option<&str>) -> Option<PullRequestReviewDecision> {
        match value.unwrap_or("").trim().to_uppercase().as_str() {
            "APPROVED" => Some("approved".to_string()),
            "CHANGES_REQUESTED" => Some("changes-requested".to_string()),
            "REVIEW_REQUIRED" => Some("review-required".to_string()),
            _ => None,
        }
    }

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
}

pub use shared::{
    ActorFields, CheckFields, GitHubPullRequestDetail, GitHubPullRequestListItem, LabelFields,
    LatestReviewFields, PullRequestActor, PullRequestCheckStatus, ReviewRequestFields,
    has_team_review_request, to_actor, to_check_status, to_commit_actor, to_labels,
    to_merge_method, to_mergeability, to_review_decision_with_reviews, to_review_request_logins,
    to_state,
};

/// GitHub's sentinel for timestamps not reached yet.
pub const UNSET_TIMESTAMP: &str = "0001-01-01T00:00:00Z";

pub const STILL_RUNNING: &str = "9999-12-31T23:59:59Z";

pub fn real_timestamp(value: Option<&str>) -> Option<String> {
    let at = trimmed(value)?;
    if at == UNSET_TIMESTAMP {
        None
    } else {
        Some(at)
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

pub fn is_nameless_check(raw: &CheckFields) -> bool {
    trimmed(raw.name.as_deref()).is_none() && trimmed(raw.context.as_deref()).is_none()
}

pub const PULL_REQUEST_EVENTS: [&str; 2] = ["pull_request", "pull_request_target"];

/// `WorkflowRunFields`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRunFields {
    pub workflow_id: String,
    pub event: String,
    pub run_number: u64,
}

/// One mapped check plus its dedupe keys (`toCheckEntries` return shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckEntry {
    pub check: PullRequestCheck,
    pub workflow_name: Option<String>,
    pub at: Option<String>,
}

/// `PullRequestCheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: PullRequestCheckStatus,
    pub description: Option<String>,
    pub url: Option<String>,
    pub required: Option<bool>,
}

/// `CheckFields` extended with the fields this part reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RichCheckFields {
    pub name: Option<String>,
    pub context: Option<String>,
    pub description: Option<String>,
    pub details_url: Option<String>,
    pub target_url: Option<String>,
    pub workflow_name: Option<String>,
    pub completed_at: Option<String>,
    pub started_at: Option<String>,
    pub is_required: Option<bool>,
    pub base: CheckFields,
    pub workflow_run: Option<WorkflowRunFields>,
}

/**
 * Unfinished runs outrank finished runs of the same check across push/PR workflows. A newer pull
 * request run of a workflow supersedes the older one's cancelled checks, whose names can differ
 * (an unexpanded matrix). Other events can run one commit in different scopes (a branch and a
 * tag, dispatch inputs), so their runs replace nothing.
 */
pub fn to_check_entries(raw: Option<&[RichCheckFields]>) -> Vec<CheckEntry> {
    let raw = raw.unwrap_or(&[]);
    let lineage_of = |run: &WorkflowRunFields| format!("{} {}", run.workflow_id, run.event);
    let mut newest_run_number: HashMap<String, u64> = HashMap::new();
    let mut note = |key: &str, run_number: u64| {
        let current = newest_run_number.get(key).copied();
        if current.is_none_or(|value| run_number > value) {
            newest_run_number.insert(key.to_string(), run_number);
        }
    };
    for check in raw {
        let Some(run) = &check.workflow_run else {
            continue;
        };
        if !PULL_REQUEST_EVENTS.contains(&run.event.as_str()) {
            continue;
        }
        note(&lineage_of(run), run.run_number);
        note(
            &format!(
                "{} {}",
                lineage_of(run),
                trimmed(check.name.as_deref()).unwrap_or_default()
            ),
            run.run_number,
        );
    }
    raw.iter()
        .filter_map(|check| {
            let name =
                trimmed(check.name.as_deref()).or_else(|| trimmed(check.context.as_deref()))?;
            let status = to_check_status(&check.base);
            let run = check.workflow_run.as_ref();
            if status == "cancelled"
                && let Some(run) = run
            {
                // Branch protection names required checks, so only a newer same-name check replaces one.
                let replaced_by = if check.is_required == Some(true) {
                    format!("{} {}", lineage_of(run), name)
                } else {
                    lineage_of(run)
                };
                let newest = newest_run_number
                    .get(&replaced_by)
                    .copied()
                    .unwrap_or(run.run_number);
                if run.run_number < newest {
                    return None;
                }
            }
            Some(CheckEntry {
                check: PullRequestCheck {
                    name,
                    status: status.clone(),
                    description: trimmed(check.description.as_deref()),
                    url: trimmed(check.details_url.as_deref())
                        .or_else(|| trimmed(check.target_url.as_deref())),
                    required: check.is_required,
                },
                workflow_name: trimmed(check.workflow_name.as_deref()),
                at: if status == "pending" {
                    Some(STILL_RUNNING.to_string())
                } else {
                    real_timestamp(check.completed_at.as_deref())
                        .or_else(|| real_timestamp(check.started_at.as_deref()))
                },
            })
        })
        .collect()
}

/// `dedupeChecks` from `pullRequestChecks`, whose check carries neither `required` nor anything
/// else to find an entry by, so each one travels with its index in place of the URL.
fn dedupe_checks(entries: Vec<CheckEntry>) -> Vec<PullRequestCheck> {
    let keyed: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            (
                checks::PullRequestCheck {
                    name: entry.check.name.clone(),
                    status: entry.check.status.clone(),
                    description: None,
                    url: Some(index.to_string()),
                    native_id: None,
                },
                entry.workflow_name.clone(),
                entry.at.clone(),
                None,
            )
        })
        .collect();
    checks::dedupe_checks(&keyed)
        .into_iter()
        .filter_map(|kept| {
            let entry = entries.get(kept.url?.parse::<usize>().ok()?)?;
            Some(PullRequestCheck {
                name: kept.name,
                ..entry.check.clone()
            })
        })
        .collect()
}

pub fn rollup_checks_state(raw: Option<&[RichCheckFields]>) -> Option<String> {
    let mut statuses: Vec<String> = to_checks(raw).iter().map(|c| c.status.clone()).collect();
    statuses.extend(
        raw.unwrap_or(&[])
            .iter()
            .filter(|check| is_nameless_check(&check.base))
            .map(|check| to_check_status(&check.base)),
    );
    checks::rollup_check_statuses(&statuses)
}

pub fn to_checks(raw: Option<&[RichCheckFields]>) -> Vec<PullRequestCheck> {
    dedupe_checks(to_check_entries(raw))
}

pub fn is_review_verdict(review_state: Option<&str>) -> bool {
    matches!(
        review_state.unwrap_or("").trim().to_uppercase().as_str(),
        "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
    )
}

/// `RemarkFields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemarkFields {
    pub id: String,
    pub last_edited_at: Option<String>,
    pub author: Option<ActorFields>,
    pub body: String,
    pub url: Option<String>,
    pub is_minimized: bool,
    pub created_at: String,
}

/// `PullRequestComment` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedPullRequestComment {
    pub id: String,
    pub kind: String,
    pub author: Option<PullRequestActor>,
    pub body: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "editedAt")]
    pub edited_at: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    #[serde(rename = "reviewState")]
    pub review_state: Option<String>,
}

/// `PullRequestCommit` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedPullRequestCommit {
    pub oid: String,
    #[serde(rename = "messageHeadline")]
    pub message_headline: String,
    #[serde(rename = "committedDate")]
    pub committed_date: String,
    pub authors: Vec<PullRequestActor>,
}

// Hidden (minimized) remarks are left out, as github.com collapses them: a maintainer marked them
// spam, off-topic, or outdated, and they should not reach readers or agents.
pub fn to_comments(
    comments: &[RemarkFields],
    reviews: &[RemarkFields],
    review_states: &[(Option<String>, Option<String>)],
) -> Vec<MappedPullRequestComment> {
    let issue_comments: Vec<MappedPullRequestComment> = comments
        .iter()
        .filter(|comment| !comment.is_minimized)
        .map(|comment| MappedPullRequestComment {
            id: comment.id.clone(),
            kind: "issue-comment".to_string(),
            author: to_actor(comment.author.as_ref()),
            body: comment.body.clone(),
            created_at: comment.created_at.clone(),
            edited_at: comment.last_edited_at.clone(),
            url: trimmed(comment.url.as_deref()),
            path: None,
            review_state: None,
        })
        .collect();
    // Bodiless COMMENTED reviews only hold line comments read separately.
    let review_comments: Vec<MappedPullRequestComment> = reviews
        .iter()
        .zip(review_states.iter())
        .filter_map(|(review, (state, submitted_at))| {
            let submitted = trimmed(submitted_at.as_deref())?;
            let review_state = trimmed(state.as_deref());
            if review.is_minimized {
                return None;
            }
            if review.body.trim().is_empty() && !is_review_verdict(review_state.as_deref()) {
                return None;
            }
            Some(MappedPullRequestComment {
                id: review.id.clone(),
                kind: "review".to_string(),
                author: to_actor(review.author.as_ref()),
                body: review.body.clone(),
                created_at: submitted,
                edited_at: review.last_edited_at.clone(),
                url: trimmed(review.url.as_deref()),
                path: None,
                review_state,
            })
        })
        .collect();
    let mut all = issue_comments;
    all.extend(review_comments);
    all.sort_by(|left, right| left.created_at.cmp(&right.created_at));
    all
}

/// `PullRequestCommit` author input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitAuthorFields {
    pub email: Option<String>,
    pub login: Option<String>,
    pub name: Option<String>,
}

pub fn to_commits(
    commits: &[(String, String, String, Vec<CommitAuthorFields>)],
) -> Vec<MappedPullRequestCommit> {
    commits
        .iter()
        .map(|(oid, headline, date, authors)| MappedPullRequestCommit {
            oid: oid.clone(),
            message_headline: headline.clone(),
            committed_date: date.clone(),
            authors: authors
                .iter()
                .filter_map(|author| {
                    to_commit_actor(
                        author.login.as_deref(),
                        author.name.as_deref(),
                        author.email.as_deref(),
                    )
                })
                .collect(),
        })
        .collect()
}

/// `ListItemFields` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ListItemFields {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: Option<ActorFields>,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub state: Option<String>,
    pub merged_at: Option<String>,
    pub is_draft: Option<bool>,
    pub mergeable: Option<String>,
    pub review_decision: Option<String>,
    pub latest_reviews: Option<Vec<LatestReviewFields>>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub review_requests: Option<Vec<ReviewRequestFields>>,
    pub labels: Option<Vec<LabelFields>>,
    pub status_check_rollup: Option<Vec<RichCheckFields>>,
    pub assignees: Option<Vec<ActorFields>>,
    pub stack: Option<crate::server_pull_request_provider::PullRequestStackMembership>,
}

pub fn to_list_item(raw: &ListItemFields) -> GitHubPullRequestListItem {
    GitHubPullRequestListItem {
        number: raw.number,
        title: raw.title.clone(),
        url: raw.url.clone(),
        author: to_actor(raw.author.as_ref()),
        head_branch: raw.head_ref_name.clone(),
        base_branch: raw.base_ref_name.clone(),
        state: to_state(raw.state.as_deref(), raw.merged_at.as_deref()),
        is_draft: raw.is_draft.unwrap_or(false),
        mergeability: to_mergeability(raw.mergeable.as_deref()),
        review_decision: to_review_decision_with_reviews(
            raw.review_decision.as_deref(),
            raw.latest_reviews.as_deref(),
        ),
        additions: raw.additions.unwrap_or(0) as u64,
        deletions: raw.deletions.unwrap_or(0) as u64,
        created_at: raw.created_at.clone(),
        updated_at: raw.updated_at.clone(),
        review_request_logins: to_review_request_logins(raw.review_requests.as_deref()),
        assignees: raw.assignees.as_ref().map(|assignees| {
            assignees
                .iter()
                .filter_map(|assignee| to_actor(Some(assignee)))
                .collect()
        }),
        stack: raw.stack.clone(),
        has_team_review_request: has_team_review_request(raw.review_requests.as_deref()),
        labels: to_labels(raw.labels.as_deref()),
        checks_state: rollup_checks_state(raw.status_check_rollup.as_deref()),
    }
}

/// `DetailFields` extends `ListItemFields`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DetailFields {
    pub base: ListItemFields,
    pub is_cross_repository: Option<bool>,
    pub head_repository_owner_login: Option<String>,
    pub head_ref_oid: Option<String>,
    pub body: Option<String>,
    pub changed_files: Option<u64>,
    pub closed_at: Option<String>,
    pub auto_merge_request: Option<Option<String>>,
    pub is_in_merge_queue: Option<bool>,
    pub merge_queue_entry: Option<crate::server_git_hub_pull_request_json::MergeQueueEntryFields>,
}

pub fn to_detail(raw: &DetailFields) -> GitHubPullRequestDetail {
    let auto_merge_method = raw
        .auto_merge_request
        .as_ref()
        .and_then(|request| to_merge_method(request.as_deref()));
    GitHubPullRequestDetail {
        list_item: to_list_item(&raw.base),
        is_cross_repository: raw.is_cross_repository,
        head_repository_owner: trimmed(raw.head_repository_owner_login.as_deref()),
        head_repository_name_with_owner: None,
        head_sha: Some(trimmed(raw.head_ref_oid.as_deref())),
        body: raw.body.clone().unwrap_or_default(),
        changed_files: raw.changed_files.unwrap_or(0),
        merged_at: trimmed(raw.base.merged_at.as_deref()),
        closed_at: trimmed(raw.closed_at.as_deref()),
        checks: to_checks(raw.base.status_check_rollup.as_deref()),
        auto_merge_enabled: raw
            .auto_merge_request
            .as_ref()
            .map(|_| raw.auto_merge_request.is_some() || raw.is_in_merge_queue == Some(true)),
        auto_merge_method,
        merge_queue: crate::server_git_hub_pull_request_json::merge_queue_entry(
            raw.is_in_merge_queue,
            raw.merge_queue_entry.as_ref(),
        ),
    }
}

/// `decodeUnknownList` (`decodeJsonResult(Schema.Array(Schema.Unknown))`).
pub fn decode_unknown_list(json: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let items = value
        .as_array()
        .ok_or_else(|| "expected an array".to_string())?;
    Ok(items.clone())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn check(
        name: Option<&str>,
        status: Option<&str>,
        conclusion: Option<&str>,
    ) -> RichCheckFields {
        RichCheckFields {
            name: name.map(str::to_string),
            context: name.map(str::to_string),
            base: CheckFields {
                status: status.map(str::to_string),
                conclusion: conclusion.map(str::to_string),
                state: None,
                name: name.map(str::to_string),
                context: name.map(str::to_string),
            },
            ..Default::default()
        }
    }

    #[test]
    fn timestamps_treat_the_unset_sentinel_as_missing() {
        assert_eq!(
            real_timestamp(Some("2026-01-01T00:00:00Z")).as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(real_timestamp(Some("0001-01-01T00:00:00Z")), None);
        assert_eq!(real_timestamp(Some("  ")), None);
        assert_eq!(real_timestamp(None), None);
        assert_eq!(UNSET_TIMESTAMP, "0001-01-01T00:00:00Z");
        assert_eq!(STILL_RUNNING, "9999-12-31T23:59:59Z");
    }

    #[test]
    fn nameless_checks_are_detected_for_rollup() {
        assert!(is_nameless_check(&CheckFields::default()));
        assert!(!is_nameless_check(&CheckFields {
            name: Some("ci".to_string()),
            ..Default::default()
        }));
        assert!(!is_nameless_check(&CheckFields {
            context: Some("ci".to_string()),
            ..Default::default()
        }));
    }

    #[test]
    fn cancelled_checks_are_superseded_by_newer_pull_runs() {
        let run = |number: u64| WorkflowRunFields {
            workflow_id: "7".to_string(),
            event: "pull_request".to_string(),
            run_number: number,
        };
        let old = RichCheckFields {
            workflow_run: Some(run(1)),
            ..check(Some("test (matrix)"), Some("COMPLETED"), Some("CANCELLED"))
        };
        let new = RichCheckFields {
            workflow_run: Some(run(2)),
            ..check(Some("success"), Some("COMPLETED"), Some("SUCCESS"))
        };
        let entries = to_check_entries(Some(&[old, new]));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].check.name, "success");

        let required_old = RichCheckFields {
            is_required: Some(true),
            workflow_run: Some(run(1)),
            ..check(Some("required"), Some("COMPLETED"), Some("CANCELLED"))
        };
        let required_new = RichCheckFields {
            is_required: Some(true),
            workflow_run: Some(run(2)),
            ..check(Some("required"), Some("COMPLETED"), Some("SUCCESS"))
        };
        let entries = to_check_entries(Some(&[required_old, required_new]));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].check.name, "required");
        assert_eq!(entries[0].check.status, "success");
    }

    #[test]
    fn pending_checks_sort_last_via_still_running() {
        let mut pending = check(Some("build"), Some("IN_PROGRESS"), None);
        pending.started_at = Some("2026-01-01T00:00:00Z".to_string());
        let entries = to_check_entries(Some(&[pending]));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].at.as_deref(), Some("9999-12-31T23:59:59Z"));
        assert_eq!(entries[0].check.status, "pending");

        let finished = check(Some("test"), Some("COMPLETED"), Some("SUCCESS"));
        let mut finished = finished;
        finished.completed_at = Some("0001-01-01T00:00:00Z".to_string());
        finished.started_at = Some("2026-01-01T00:05:00Z".to_string());
        let entries = to_check_entries(Some(&[finished]));
        assert_eq!(entries[0].at.as_deref(), Some("2026-01-01T00:05:00Z"));
    }

    #[test]
    fn comments_skip_minimized_and_bodiless_non_verdict_reviews() {
        let author = Some(ActorFields {
            login: Some("octocat".to_string()),
            ..Default::default()
        });
        let comments = vec![RemarkFields {
            id: "c1".to_string(),
            last_edited_at: None,
            author: author.clone(),
            body: "hi".to_string(),
            url: None,
            is_minimized: false,
            created_at: "2026-01-01T01:00:00Z".to_string(),
        }];
        let reviews = vec![
            RemarkFields {
                id: "r1".to_string(),
                last_edited_at: None,
                author: author.clone(),
                body: String::new(),
                url: None,
                is_minimized: false,
                created_at: String::new(),
            },
            RemarkFields {
                id: "r2".to_string(),
                last_edited_at: None,
                author,
                body: "ship it".to_string(),
                url: None,
                is_minimized: true,
                created_at: String::new(),
            },
        ];
        let states = vec![
            (
                Some("COMMENTED".to_string()),
                Some("2026-01-01T02:00:00Z".to_string()),
            ),
            (
                Some("APPROVED".to_string()),
                Some("2026-01-01T03:00:00Z".to_string()),
            ),
        ];
        let mapped = to_comments(&comments, &reviews, &states);
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0].kind, "issue-comment");
        assert!(is_review_verdict(Some("approved")));
        assert!(is_review_verdict(Some("DISMISSED")));
        assert!(!is_review_verdict(Some("COMMENTED")));
        assert!(!is_review_verdict(None));
    }

    #[test]
    fn list_item_and_detail_mapper_shapes() {
        let fields = ListItemFields {
            number: 42,
            title: "Ship it".to_string(),
            url: "https://github.com/acme/web/pull/42".to_string(),
            head_ref_name: "feat/x".to_string(),
            base_ref_name: "main".to_string(),
            state: Some("OPEN".to_string()),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-02T00:00:00Z".to_string(),
            ..Default::default()
        };
        let item = to_list_item(&fields);
        assert_eq!(item.number, 42);
        assert_eq!(item.state, "open");
        assert_eq!(item.checks_state, None);
        assert!(item.labels.is_empty());

        let detail = DetailFields {
            base: fields,
            body: Some("Body".to_string()),
            changed_files: Some(3),
            head_ref_oid: Some("abc123".to_string()),
            auto_merge_request: Some(Some("SQUASH".to_string())),
            ..Default::default()
        };
        let mapped = to_detail(&detail);
        assert_eq!(mapped.body, "Body");
        assert_eq!(mapped.changed_files, 3);
        assert_eq!(mapped.head_sha, Some(Some("abc123".to_string())));
        assert_eq!(mapped.auto_merge_enabled, Some(true));
        assert_eq!(mapped.auto_merge_method.as_deref(), Some("squash"));
    }

    #[test]
    fn unknown_list_decode_requires_an_array() {
        assert_eq!(decode_unknown_list("[1,2]").expect("list").len(), 2);
        assert!(decode_unknown_list("{}").is_err());
        assert!(decode_unknown_list("oops").is_err());
    }

    #[test]
    fn commits_map_authors_through_commit_actor() {
        let commits = to_commits(&[(
            "abc".to_string(),
            "Ship".to_string(),
            "2026-01-01T00:00:00Z".to_string(),
            vec![CommitAuthorFields {
                email: Some("ada@example.test".to_string()),
                login: None,
                name: Some("Ada".to_string()),
            }],
        )]);
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].authors[0].login, "Ada");
        assert_eq!(commits[0].oid, "abc");
    }
}

#![allow(dead_code)]
//! Port of packages/source-control-forgejo/src/server/forgejoPullRequestJson.ts 295 lines
//! Declarations: ForgejoUser, ForgejoLabel, ForgejoRepository, Branch, ForgejoPullRequest, ForgejoComment, ForgejoReview, ForgejoReviewComment, ForgejoCommit, ForgejoStatus, ForgejoReaction, forgejoActor, forgejoChangeRequest, forgejoComment, forgejoReview, forgejoReviewThread, forgejoCommit, forgejoCheckStatus, forgejoChecks, FORGEJO_REACTIONS, forgejoReactions

use serde::{Deserialize, Serialize};

use crate::server_pull_request_checks::{PullRequestCheck, dedupe_checks};
use crate::server_pull_request_utils::to_iso_utc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoUser {
    pub login: String,
    pub full_name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoLabel {
    pub id: i64,
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoRepository {
    pub full_name: String,
    pub permissions: Option<ForgejoRepositoryPermissions>,
    pub archived: Option<bool>,
    pub allow_merge_commits: Option<bool>,
    pub allow_squash_merge: Option<bool>,
    pub allow_rebase: Option<bool>,
    pub allow_fast_forward_only_merge: Option<bool>,
    pub allow_rebase_update: Option<bool>,
    pub default_delete_branch_after_merge: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoRepositoryPermissions {
    pub push: bool,
    pub admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Branch {
    #[serde(rename = "ref")]
    pub ref_field: String,
    pub label: Option<String>,
    pub sha: String,
    pub repo: Option<ForgejoRepository>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTeamOrganization {
    pub username: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTeam {
    pub name: Option<String>,
    pub organization: Option<ForgejoTeamOrganization>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoPullRequest {
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub html_url: String,
    pub user: Option<ForgejoUser>,
    pub state: String,
    pub draft: Option<bool>,
    pub flow: Option<i64>,
    pub merged: bool,
    pub mergeable: Option<bool>,
    pub is_locked: Option<bool>,
    pub head: Branch,
    pub base: Branch,
    pub merge_base: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub merged_by: Option<ForgejoUser>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub changed_files: Option<i64>,
    pub comments: Option<i64>,
    pub labels: Option<Vec<ForgejoLabel>>,
    pub requested_reviewers: Option<Vec<ForgejoUser>>,
    pub requested_reviewers_teams: Option<Vec<Option<ForgejoTeam>>>,
    pub assignees: Option<Vec<ForgejoUser>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTimelineEvent {
    #[serde(rename = "type")]
    pub kind: String,
}

/// `forgejoAutoMergeScheduled`: Forgejo works auto merge from the pull request's timeline; the
/// latest `auto_merge_scheduled` event toggles it, and no later cancel event can disable it because
/// cancelling removes that event.
pub fn forgejo_auto_merge_scheduled(events: &[ForgejoTimelineEvent]) -> bool {
    for event in events.iter().rev() {
        if event.kind == "auto_merge_cancelled" {
            return false;
        }
        if event.kind == "auto_merge_scheduled" {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoComment {
    pub id: i64,
    pub body: String,
    pub user: Option<ForgejoUser>,
    pub created_at: String,
    pub updated_at: Option<String>,
    pub html_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoReview {
    pub id: i64,
    pub body: String,
    pub user: Option<ForgejoUser>,
    pub state: String,
    pub dismissed: Option<bool>,
    pub submitted_at: String,
    pub html_url: Option<String>,
    pub comments_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoReviewComment {
    pub id: i64,
    pub body: String,
    pub user: Option<ForgejoUser>,
    pub created_at: String,
    pub updated_at: Option<String>,
    pub html_url: Option<String>,
    pub path: String,
    pub position: i64,
    pub original_position: i64,
    pub commit_id: String,
    pub original_commit_id: String,
    pub resolver: Option<ForgejoUser>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoCommitAuthor {
    pub message: String,
    pub committer: ForgejoCommitCommitter,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoCommitCommitter {
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoCommitParent {
    pub sha: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoCommitStats {
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoCommit {
    pub sha: String,
    pub author: Option<ForgejoUser>,
    pub commit: ForgejoCommitAuthor,
    pub parents: Vec<ForgejoCommitParent>,
    pub stats: Option<ForgejoCommitStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoStatus {
    pub id: Option<i64>,
    pub context: String,
    pub status: String,
    pub description: Option<String>,
    pub target_url: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoReaction {
    pub content: String,
    pub user: Option<ForgejoUser>,
}

#[derive(Debug, Clone)]
pub struct PullRequestActor {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// TS `text || null`: Forgejo sends "" for what is not set.
fn non_empty(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.is_empty()).map(str::to_owned)
}

pub fn forgejo_actor(user: Option<&ForgejoUser>) -> Option<PullRequestActor> {
    let user = user?;
    if user.login.is_empty() {
        return None;
    }
    Some(PullRequestActor {
        login: user.login.clone(),
        // TS `|| null`: Forgejo sends "" for an unset full name.
        name: user.full_name.clone().filter(|name| !name.is_empty()),
        avatar_url: user.avatar_url.clone().filter(|url| !url.is_empty()),
    })
}

/// `forgejoTeamActor`: a team review request is named by its organization and team name.
pub fn forgejo_team_actor(team: Option<&ForgejoTeam>) -> Option<PullRequestActor> {
    let team = team?;
    let name = team.name.as_deref().filter(|name| !name.is_empty())?;
    let organization = team
        .organization
        .as_ref()
        .and_then(|organization| organization.username.as_deref())
        .filter(|username| !username.is_empty());
    Some(PullRequestActor {
        login: match organization {
            Some(organization) => format!("{organization}/{name}"),
            None => name.to_owned(),
        },
        name: Some(name.to_owned()),
        avatar_url: team
            .organization
            .as_ref()
            .and_then(|organization| organization.avatar_url.clone())
            .filter(|url| !url.is_empty()),
    })
}

pub fn forgejo_head_branch(pr: &ForgejoPullRequest) -> String {
    // Port of forgejoHeadBranch from forgejoPullRequests.ts
    let ref_field = &pr.head.ref_field;
    let label = pr.head.label.as_deref();
    let repo = pr.head.repo.as_ref();
    let flow = pr.flow;
    match label {
        Some(label) if ref_field.starts_with("refs/pull/") && repo.is_some() && flow != Some(1) => {
            label.to_string()
        }
        _ => ref_field.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct ProviderChangeRequest {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    pub base_branch: String,
    pub head_repository_name_with_owner: Option<String>,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    pub additions: i64,
    pub deletions: i64,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub review_request_logins: Vec<String>,
    pub assignees: Vec<PullRequestActor>,
    pub labels: Vec<ForgejoLabelMapped>,
}

#[derive(Debug, Clone)]
pub struct ForgejoLabelMapped {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

pub fn forgejo_change_request(pr: &ForgejoPullRequest) -> ProviderChangeRequest {
    let author = forgejo_actor(pr.user.as_ref());
    let head_branch = forgejo_head_branch(pr);
    let base_branch = pr.base.ref_field.clone();
    let head_repo = pr.head.repo.as_ref().map(|r| r.full_name.clone());
    let state = if pr.merged {
        "merged".to_string()
    } else if pr.state == "closed" {
        "closed".to_string()
    } else {
        "open".to_string()
    };
    let is_draft = pr.draft.unwrap_or_else(|| {
        // /^(?:\[WIP\]|WIP:)/i.test(pr.title) - case-insensitive, avoid regex unwrap
        let title = pr.title.trim();
        let lower = title.to_lowercase();
        lower.starts_with("[wip]") || lower.starts_with("wip:")
    });
    let mergeability = if pr.mergeable == Some(true) {
        "mergeable"
    } else {
        "unknown"
    }
    .to_string();
    let created_at = to_iso_utc(&pr.created_at);
    let updated_at = to_iso_utc(&pr.updated_at);
    let closed_at = pr.closed_at.as_deref().map(to_iso_utc);
    let merged_at = pr.merged_at.as_deref().map(to_iso_utc);
    let review_request_logins = pr
        .requested_reviewers
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|u| u.login.clone())
        .collect();
    let labels: Vec<ForgejoLabelMapped> = pr
        .labels
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|label| ForgejoLabelMapped {
            name: label.name.clone(),
            color: label.color.clone(),
            description: non_empty(label.description.as_deref()),
        })
        .collect();

    ProviderChangeRequest {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.html_url.clone(),
        author,
        head_branch,
        base_branch,
        head_repository_name_with_owner: head_repo,
        state,
        is_draft,
        mergeability,
        additions: pr.additions.unwrap_or(0),
        deletions: pr.deletions.unwrap_or(0),
        created_at,
        updated_at,
        closed_at,
        merged_at,
        review_request_logins,
        assignees: pr
            .assignees
            .iter()
            .flatten()
            .filter_map(|user| forgejo_actor(Some(user)))
            .collect(),
        labels,
    }
}

#[derive(Debug, Clone)]
pub struct PullRequestComment {
    pub id: String,
    pub kind: String,
    pub author: Option<PullRequestActor>,
    pub body: String,
    pub created_at: String,
    pub edited_at: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    pub review_state: Option<String>,
}

pub fn forgejo_comment(comment: &ForgejoComment) -> PullRequestComment {
    let created_at = to_iso_utc(&comment.created_at);
    let edited_at = comment
        .updated_at
        .as_deref()
        .map(to_iso_utc)
        .filter(|edited| edited != &created_at);
    PullRequestComment {
        id: comment.id.to_string(),
        kind: "issue-comment".to_string(),
        author: forgejo_actor(comment.user.as_ref()),
        body: comment.body.clone(),
        created_at,
        edited_at,
        url: non_empty(comment.html_url.as_deref()),
        path: None,
        review_state: None,
    }
}

pub fn forgejo_review(review: &ForgejoReview) -> PullRequestComment {
    let review_state = if review.dismissed == Some(true) {
        "DISMISSED".to_string()
    } else {
        match review.state.as_str() {
            "REQUEST_CHANGES" => "CHANGES_REQUESTED".to_string(),
            "COMMENT" => "COMMENTED".to_string(),
            other => other.to_string(),
        }
    };
    PullRequestComment {
        id: format!("review:{}", review.id),
        kind: "review".to_string(),
        author: forgejo_actor(review.user.as_ref()),
        body: review.body.clone(),
        created_at: to_iso_utc(&review.submitted_at),
        edited_at: None,
        url: non_empty(review.html_url.as_deref()),
        path: None,
        review_state: Some(review_state),
    }
}

#[derive(Debug, Clone)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<i64>,
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestComment>,
}

pub fn forgejo_review_thread(comment: &ForgejoReviewComment) -> PullRequestReviewThread {
    let old_side = comment.position == 0 && comment.original_position > 0;
    let line = if old_side {
        comment.original_position
    } else {
        comment.position
    };
    PullRequestReviewThread {
        id: comment.id.to_string(),
        path: comment.path.clone(),
        line: if line > 0 { Some(line) } else { None },
        side: if old_side {
            "left".to_string()
        } else {
            "right".to_string()
        },
        is_resolved: comment.resolver.is_some(),
        is_outdated: false,
        comments: vec![forgejo_comment(&ForgejoComment {
            id: comment.id,
            body: comment.body.clone(),
            user: comment.user.clone(),
            created_at: comment.created_at.clone(),
            updated_at: comment.updated_at.clone(),
            html_url: comment.html_url.clone(),
        })],
    }
}

#[derive(Debug, Clone)]
pub struct PullRequestCommit {
    pub oid: String,
    pub message_headline: String,
    pub committed_date: String,
    pub authors: Vec<PullRequestActor>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
}

pub fn forgejo_commit(commit: &ForgejoCommit) -> PullRequestCommit {
    let author = forgejo_actor(commit.author.as_ref());
    let headline = commit
        .commit
        .message
        .split('\n')
        .next()
        .unwrap_or("")
        .to_string();
    PullRequestCommit {
        oid: commit.sha.clone(),
        message_headline: headline,
        committed_date: to_iso_utc(&commit.commit.committer.date),
        authors: author.into_iter().collect(),
        additions: commit.stats.as_ref().map(|s| s.additions),
        deletions: commit.stats.as_ref().map(|s| s.deletions),
    }
}

pub fn forgejo_check_status(state: &str) -> String {
    match state {
        "success" => "success".to_string(),
        "failure" | "error" => "failure".to_string(),
        "skipped" => "skipped".to_string(),
        "warning" => "neutral".to_string(),
        _ => "pending".to_string(),
    }
}

/// The Actions workflow run id in a check's target URL, `/owner/repo/actions/runs/<id>`.
pub fn forgejo_actions_run_id(url: &str) -> Option<String> {
    let path = reqwest::Url::parse(url)
        .ok()
        .map(|parsed| parsed.path().to_owned())
        .unwrap_or_else(|| url.to_owned());
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    segments.windows(3).find_map(|window| {
        (window[0] == "actions"
            && window[1] == "runs"
            && !window[2].is_empty()
            && window[2].chars().all(|c| c.is_ascii_digit()))
        .then(|| window[2].to_owned())
    })
}

pub fn forgejo_checks(statuses: &[ForgejoStatus], pull_request_url: &str) -> Vec<PullRequestCheck> {
    let base = reqwest::Url::parse(pull_request_url).ok();
    let entries: Vec<_> = statuses
        .iter()
        .map(|status| {
            let url = non_empty(status.target_url.as_deref())
                .and_then(|target| Some(base.as_ref()?.join(&target).ok()?.to_string()));
            (
                non_empty(Some(status.context.as_str())).unwrap_or_else(|| "check".to_string()),
                non_empty(status.description.as_deref()),
                url,
                forgejo_check_status(&status.status),
                status.updated_at.clone(),
                status.id,
            )
        })
        .collect();

    // Map to dedupeChecks input: CheckEntry = (PullRequestCheck, Option<workflowName>, Option<at>, Option<sequence>)
    let dedupe_input: Vec<_> = entries
        .into_iter()
        .map(|(name, description, url, status, at, sequence)| {
            (
                PullRequestCheck {
                    name,
                    description,
                    url,
                    status,
                    native_id: None,
                },
                None,
                Some(at),
                sequence,
            )
        })
        .collect();

    dedupe_checks(&dedupe_input)
}

pub const FORGEJO_REACTIONS: &[(&str, &str)] = &[
    ("thumbs-up", "+1"),
    ("thumbs-down", "-1"),
    ("laugh", "laugh"),
    ("hooray", "hooray"),
    ("confused", "confused"),
    ("heart", "heart"),
    ("rocket", "rocket"),
    ("eyes", "eyes"),
];

#[derive(Debug, Clone)]
pub struct PullRequestReaction {
    pub content: String,
    pub count: usize,
    pub actors: Vec<String>,
    pub viewer_has_reacted: bool,
}

pub fn forgejo_reactions(reactions: &[ForgejoReaction], viewer: &str) -> Vec<PullRequestReaction> {
    let mut result = Vec::new();
    for (content, emoji) in FORGEJO_REACTIONS {
        let matching: Vec<&ForgejoReaction> =
            reactions.iter().filter(|r| r.content == *emoji).collect();
        if matching.is_empty() {
            continue;
        }
        let actors: Vec<String> = matching
            .iter()
            .filter_map(|r| {
                r.user.as_ref().and_then(|u| {
                    if u.login == viewer {
                        None
                    } else {
                        Some(u.login.clone())
                    }
                })
            })
            .collect();
        let viewer_has_reacted = matching
            .iter()
            .any(|r| r.user.as_ref().map(|u| u.login == viewer).unwrap_or(false));
        result.push(PullRequestReaction {
            content: content.to_string(),
            count: matching.len(),
            actors,
            viewer_has_reacted,
        });
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn comment_fixture(updated_at: Option<&str>) -> ForgejoComment {
        ForgejoComment {
            id: 29061,
            body: "Performance: five rounds complete".to_string(),
            user: Some(ForgejoUser {
                login: "forgejo-actions".to_string(),
                full_name: None,
                avatar_url: None,
            }),
            created_at: "2026-10-10T19:52:40Z".to_string(),
            updated_at: updated_at.map(|s| s.to_string()),
            html_url: None,
        }
    }

    #[test]
    fn reads_no_edit_from_updated_at_none() {
        let mapped = forgejo_comment(&comment_fixture(None));
        assert_eq!(mapped.created_at, "2026-10-10T19:52:40.000Z");
        assert!(mapped.edited_at.is_none());
    }

    #[test]
    fn reads_no_edit_from_updated_at_same_as_created() {
        let mapped = forgejo_comment(&comment_fixture(Some("2026-10-10T19:52:40Z")));
        assert_eq!(mapped.created_at, "2026-10-10T19:52:40.000Z");
        assert!(mapped.edited_at.is_none());
    }

    #[test]
    fn reads_no_edit_from_updated_at_same_millis() {
        let mapped = forgejo_comment(&comment_fixture(Some("2026-10-10T19:52:40.000Z")));
        assert_eq!(mapped.created_at, "2026-10-10T19:52:40.000Z");
        assert!(mapped.edited_at.is_none());
    }

    #[test]
    fn reads_later_updated_at_as_edit() {
        let mapped = forgejo_comment(&comment_fixture(Some("2026-10-10T20:04:50Z")));
        assert_eq!(mapped.id, "29061");
        assert_eq!(mapped.author.as_ref().unwrap().login, "forgejo-actions");
        assert_eq!(
            mapped.edited_at,
            Some("2026-10-10T20:04:50.000Z".to_string())
        );
    }

    fn pr_fixture(head: Branch, flow: Option<i64>) -> ForgejoPullRequest {
        ForgejoPullRequest {
            number: 7,
            title: "Merged feature".to_string(),
            body: None,
            html_url: "https://forgejo.test/maria/project/pulls/7".to_string(),
            user: None,
            state: "closed".to_string(),
            draft: None,
            flow,
            merged: true,
            mergeable: None,
            is_locked: None,
            head,
            base: Branch {
                ref_field: "main".to_string(),
                label: Some("main".to_string()),
                sha: "base".to_string(),
                repo: None,
            },
            merge_base: None,
            created_at: "2026-10-10T19:52:40Z".to_string(),
            updated_at: "2026-10-12T00:00:00Z".to_string(),
            closed_at: Some("2026-10-12T00:00:00Z".to_string()),
            merged_at: Some("2026-10-12T00:00:00Z".to_string()),
            merge_commit_sha: None,
            merged_by: None,
            additions: None,
            deletions: None,
            changed_files: None,
            comments: None,
            labels: None,
            requested_reviewers: None,
            requested_reviewers_teams: None,
            assignees: None,
        }
    }

    // forgejoPullRequestJson.ts:154
    #[test]
    fn passes_on_who_a_pull_request_is_assigned_to() {
        let head = Branch {
            ref_field: "feature".to_string(),
            label: None,
            sha: "head".to_string(),
            repo: None,
        };
        let mut pr = pr_fixture(head, None);
        assert!(forgejo_change_request(&pr).assignees.is_empty());
        pr.assignees = serde_json::from_value(serde_json::json!([{ "login": "maria" }])).unwrap();
        let logins: Vec<String> = forgejo_change_request(&pr)
            .assignees
            .into_iter()
            .map(|actor| actor.login)
            .collect();
        assert_eq!(logins, vec!["maria".to_string()]);
    }

    #[test]
    fn reads_deleted_head_branch_from_its_label() {
        let head = Branch {
            ref_field: "refs/pull/7/head".to_string(),
            label: Some("feature".to_string()),
            sha: "head".to_string(),
            repo: Some(ForgejoRepository {
                full_name: "maria/project".to_string(),
                permissions: None,
                archived: None,
                allow_merge_commits: None,
                allow_squash_merge: None,
                allow_rebase: None,
                allow_fast_forward_only_merge: None,
                allow_rebase_update: None,
                default_delete_branch_after_merge: None,
            }),
        };
        assert_eq!(
            forgejo_change_request(&pr_fixture(head.clone(), Some(0))).head_branch,
            "feature"
        );
        // A deleted fork leaves no repository to say whose `feature` that was.
        let head_no_repo = Branch {
            repo: None,
            ..head.clone()
        };
        assert_eq!(
            forgejo_change_request(&pr_fixture(head_no_repo, Some(0))).head_branch,
            "refs/pull/7/head"
        );
        // An AGit label is a `user/topic` name, not a branch.
        let head_agit = Branch {
            label: Some("alice/topic".to_string()),
            ..head
        };
        assert_eq!(
            forgejo_change_request(&pr_fixture(head_agit, Some(1))).head_branch,
            "refs/pull/7/head"
        );
    }

    #[test]
    fn keeps_the_ref_when_server_sends_no_label() {
        let head = Branch {
            ref_field: "feature".to_string(),
            label: None,
            sha: "head".to_string(),
            repo: None,
        };
        assert_eq!(
            forgejo_change_request(&pr_fixture(head, None)).head_branch,
            "feature"
        );
    }

    #[test]
    fn reads_request_changes_with_dismissed_as_dismissed() {
        let review = ForgejoReview {
            id: 8,
            body: "".to_string(),
            user: Some(ForgejoUser {
                login: "maria".to_string(),
                full_name: None,
                avatar_url: None,
            }),
            state: "REQUEST_CHANGES".to_string(),
            dismissed: Some(false),
            submitted_at: "2026-10-10T19:52:40Z".to_string(),
            html_url: None,
            comments_count: 0,
        };
        let mapped = forgejo_review(&review);
        assert_eq!(mapped.review_state, Some("CHANGES_REQUESTED".to_string()));
    }

    #[test]
    fn reads_request_changes_dismissed_as_dismissed() {
        let review = ForgejoReview {
            id: 8,
            body: "".to_string(),
            user: Some(ForgejoUser {
                login: "maria".to_string(),
                full_name: None,
                avatar_url: None,
            }),
            state: "REQUEST_CHANGES".to_string(),
            dismissed: Some(true),
            submitted_at: "2026-10-10T19:52:40Z".to_string(),
            html_url: None,
            comments_count: 0,
        };
        let mapped = forgejo_review(&review);
        assert_eq!(mapped.review_state, Some("DISMISSED".to_string()));
    }

    #[test]
    fn reads_approved_dismissed_as_dismissed() {
        let review = ForgejoReview {
            id: 8,
            body: "".to_string(),
            user: Some(ForgejoUser {
                login: "maria".to_string(),
                full_name: None,
                avatar_url: None,
            }),
            state: "APPROVED".to_string(),
            dismissed: Some(true),
            submitted_at: "2026-10-10T19:52:40Z".to_string(),
            html_url: None,
            comments_count: 0,
        };
        let mapped = forgejo_review(&review);
        assert_eq!(mapped.review_state, Some("DISMISSED".to_string()));
    }

    #[test]
    fn forgejo_actor_maps_login_and_names() {
        let user = ForgejoUser {
            login: "maria".to_string(),
            full_name: Some("Maria".to_string()),
            avatar_url: Some("https://example.com/avatar".to_string()),
        };
        let actor = forgejo_actor(Some(&user)).unwrap();
        assert_eq!(actor.login, "maria");
        assert_eq!(actor.name, Some("Maria".to_string()));
        assert_eq!(
            actor.avatar_url,
            Some("https://example.com/avatar".to_string())
        );
        assert!(forgejo_actor(None).is_none());
        let empty_user = ForgejoUser {
            login: "".to_string(),
            full_name: None,
            avatar_url: None,
        };
        assert!(forgejo_actor(Some(&empty_user)).is_none());
        let unnamed = ForgejoUser {
            login: "maria".to_string(),
            full_name: Some(String::new()),
            avatar_url: Some(String::new()),
        };
        let actor = forgejo_actor(Some(&unnamed)).unwrap();
        assert_eq!((actor.name, actor.avatar_url), (None, None));
    }

    #[test]
    fn forgejo_change_request_state_and_draft_and_mergeability() {
        let mut pr = pr_fixture(
            Branch {
                ref_field: "feature".to_string(),
                label: None,
                sha: "head".to_string(),
                repo: None,
            },
            None,
        );
        pr.state = "open".to_string();
        pr.merged = false;
        pr.title = "[WIP] my feature".to_string();
        let cr = forgejo_change_request(&pr);
        assert_eq!(cr.state, "open");
        assert!(cr.is_draft);
        assert_eq!(cr.mergeability, "unknown");
        pr.mergeable = Some(true);
        let cr2 = forgejo_change_request(&pr);
        assert_eq!(cr2.mergeability, "mergeable");
        pr.merged = true;
        let cr3 = forgejo_change_request(&pr);
        assert_eq!(cr3.state, "merged");
    }

    #[test]
    fn forgejo_check_status_maps() {
        assert_eq!(forgejo_check_status("success"), "success");
        assert_eq!(forgejo_check_status("failure"), "failure");
        assert_eq!(forgejo_check_status("error"), "failure");
        assert_eq!(forgejo_check_status("skipped"), "skipped");
        assert_eq!(forgejo_check_status("warning"), "neutral");
        assert_eq!(forgejo_check_status("pending"), "pending");
        assert_eq!(forgejo_check_status("unknown"), "pending");
    }

    #[test]
    fn forgejo_review_thread_side_and_resolved() {
        let comment = ForgejoReviewComment {
            id: 1,
            body: "comment".to_string(),
            user: None,
            created_at: "2024-01-01T00:00:00Z".to_string(),
            updated_at: None,
            html_url: None,
            path: "src/main.rs".to_string(),
            position: 0,
            original_position: 10,
            commit_id: "abc".to_string(),
            original_commit_id: "def".to_string(),
            resolver: Some(ForgejoUser {
                login: "maria".to_string(),
                full_name: None,
                avatar_url: None,
            }),
        };
        let thread = forgejo_review_thread(&comment);
        assert_eq!(thread.side, "left");
        assert_eq!(thread.line, Some(10));
        assert!(thread.is_resolved);
        assert!(!thread.is_outdated);
    }

    #[test]
    fn forgejo_commit_headline_split() {
        let commit = ForgejoCommit {
            sha: "abc123".to_string(),
            author: Some(ForgejoUser {
                login: "maria".to_string(),
                full_name: None,
                avatar_url: None,
            }),
            commit: ForgejoCommitAuthor {
                message: "First line\nSecond line".to_string(),
                committer: ForgejoCommitCommitter {
                    date: "2024-01-01T00:00:00Z".to_string(),
                },
            },
            parents: vec![],
            stats: Some(ForgejoCommitStats {
                additions: 10,
                deletions: 2,
            }),
        };
        let mapped = forgejo_commit(&commit);
        assert_eq!(mapped.oid, "abc123");
        assert_eq!(mapped.message_headline, "First line");
        assert_eq!(mapped.additions, Some(10));
    }

    #[test]
    fn forgejo_reactions_groups_and_viewer() {
        let reactions = vec![
            ForgejoReaction {
                content: "+1".to_string(),
                user: Some(ForgejoUser {
                    login: "viewer".to_string(),
                    full_name: None,
                    avatar_url: None,
                }),
            },
            ForgejoReaction {
                content: "+1".to_string(),
                user: Some(ForgejoUser {
                    login: "other".to_string(),
                    full_name: None,
                    avatar_url: None,
                }),
            },
            ForgejoReaction {
                content: "laugh".to_string(),
                user: Some(ForgejoUser {
                    login: "other".to_string(),
                    full_name: None,
                    avatar_url: None,
                }),
            },
        ];
        let grouped = forgejo_reactions(&reactions, "viewer");
        let thumbs_up = grouped.iter().find(|r| r.content == "thumbs-up").unwrap();
        assert_eq!(thumbs_up.count, 2);
        assert_eq!(thumbs_up.actors, vec!["other".to_string()]);
        assert!(thumbs_up.viewer_has_reacted);
        let laugh = grouped.iter().find(|r| r.content == "laugh").unwrap();
        assert_eq!(laugh.count, 1);
    }
}

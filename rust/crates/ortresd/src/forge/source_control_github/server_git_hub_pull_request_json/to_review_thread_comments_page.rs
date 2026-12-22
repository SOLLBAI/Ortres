#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 1550–1850.

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};

use super::to_pull_request_activity_page::{ThreadCommentNode, ViewerLogin, to_thread_comment};
use super::{
    ActorFields, Connection, LabelNode, NodeId, PullRequestResult, ReviewRequestNode,
    connection_cursor, nodes_of,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestLabelCandidate, PullRequestLabelCandidateList, PullRequestReviewerCandidate,
    PullRequestReviewerCandidateList,
};
use crate::server_pull_request_provider::{
    PullRequestLabel, PullRequestMergeCapabilities, PullRequestThreadComment,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCommentsNode {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub pull_request: Option<NodeId>,
    pub comments: Option<Connection<ThreadCommentNode>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewThreadCommentsResult {
    pub viewer: Option<ViewerLogin>,
    pub repository: Option<PullRequestResult<NodeId>>,
    pub node: Option<ThreadCommentsNode>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubReviewThreadCommentsPage {
    pub belongs_to_pull_request: bool,
    pub comments: Vec<PullRequestThreadComment>,
    pub hidden_count: usize,
    pub next_cursor: Option<String>,
}

/// `toReviewThreadCommentsPage`.
pub fn to_review_thread_comments_page(
    result: &ReviewThreadCommentsResult,
) -> GitHubReviewThreadCommentsPage {
    let viewer = trimmed(
        result
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.login.as_deref()),
    );
    let thread = result
        .node
        .as_ref()
        .filter(|node| node.typename == "PullRequestReviewThread");
    let pull_request_id = result
        .repository
        .as_ref()
        .and_then(|repository| repository.pull_request.as_ref())
        .map(|pull_request| pull_request.id.as_str());
    let connection = thread.and_then(|thread| thread.comments.as_ref());
    let loaded: Vec<_> = nodes_of(connection).collect();
    let comments: Vec<_> = loaded
        .iter()
        .filter(|comment| !comment.is_minimized)
        .map(|comment| to_thread_comment(comment, viewer.as_deref()))
        .collect();
    GitHubReviewThreadCommentsPage {
        belongs_to_pull_request: pull_request_id.is_some()
            && pull_request_id
                == thread
                    .and_then(|thread| thread.pull_request.as_ref())
                    .map(|owner| owner.id.as_str()),
        hidden_count: loaded.len() - comments.len(),
        comments,
        next_cursor: connection_cursor(connection),
    }
}

/// `GitHubRepositoryAccess`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepositoryAccess {
    pub merge_capabilities: PullRequestMergeCapabilities,
    pub auto_merge_allowed: bool,
    pub can_write: bool,
}

/// States in which `gh pr merge --auto` merges at once instead of arming auto-merge.
pub const IMMEDIATELY_MERGEABLE: [&str; 3] = ["CLEAN", "HAS_HOOKS", "UNSTABLE"];

/// GitHub answers null only to a GitHub App installation, and no API says what an installation may
/// do, so null is granted. `None` is an absent permission; `Some(None)` is GitHub's null.
pub fn to_can_write(viewer_permission: Option<Option<&str>>) -> bool {
    match viewer_permission {
        Some(None) => true,
        None => false,
        Some(Some(permission)) => matches!(
            js_trim(permission).to_uppercase().as_str(),
            "ADMIN" | "MAINTAIN" | "WRITE"
        ),
    }
}

/// `toCanTriage`.
pub fn to_can_triage(viewer_permission: Option<Option<&str>>) -> bool {
    viewer_permission
        .flatten()
        .is_some_and(|permission| js_trim(permission).to_uppercase() == "TRIAGE")
        || to_can_write(viewer_permission)
}

/// `GitHubBaseComparison`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubBaseComparison {
    pub behind_by: Option<i64>,
    pub viewer_can_update: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidatesPullRequest {
    pub author: Option<ActorFields>,
    pub review_requests: Option<Connection<ReviewRequestNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidatesRepository {
    pub assignable_users: Connection<ActorFields>,
    pub pull_request: Option<CandidatesPullRequest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewerCandidatesResult {
    pub repository: Option<CandidatesRepository>,
}

/// assignableUsers avoids push/read:org requirements. Keep requested outsiders/apps removable.
pub fn to_reviewer_candidates(
    result: &ReviewerCandidatesResult,
    query: Option<&str>,
) -> Option<PullRequestReviewerCandidateList> {
    let repository = result.repository.as_ref()?;
    let pull_request = repository.pull_request.as_ref();
    let author = trimmed(
        pull_request
            .and_then(|pull_request| pull_request.author.as_ref())
            .and_then(|author| author.login.as_deref()),
    );
    // Insertion-ordered, keyed like the TS map: `user <id>` or `team <id>`.
    let mut candidates: Vec<(String, PullRequestReviewerCandidate)> = Vec::new();
    let mut set = |key: String, candidate: PullRequestReviewerCandidate| match candidates
        .iter_mut()
        .find(|(known, _)| *known == key)
    {
        Some(entry) => entry.1 = candidate,
        None => candidates.push((key, candidate)),
    };
    let requests = pull_request.and_then(|pull_request| pull_request.review_requests.as_ref());
    let mut requested_keys = HashSet::new();
    for raw in nodes_of(requests).filter_map(|node| node.requested_reviewer.as_ref()) {
        let slug = trimmed(raw.slug.as_deref());
        let Some(id) = slug.clone().or_else(|| trimmed(raw.login.as_deref())) else {
            continue;
        };
        let kind = if slug.is_none() { "user" } else { "team" };
        // Match reviewer rows' org/slug so requests can be withdrawn.
        let login = if slug.is_none() {
            id.clone()
        } else {
            trimmed(raw.combined_slug.as_deref()).unwrap_or_else(|| id.clone())
        };
        let key = format!("{kind} {id}");
        requested_keys.insert(key.clone());
        set(
            key,
            PullRequestReviewerCandidate {
                is_bot: None,
                login,
                name: trimmed(raw.team_name.as_deref().or(raw.name.as_deref())),
                avatar_url: trimmed(raw.team_avatar_url.as_deref().or(raw.avatar_url.as_deref())),
                id,
                kind: kind.to_owned(),
                is_requested: true,
            },
        );
    }
    let mut host_matches = HashSet::new();
    for node in nodes_of(Some(&repository.assignable_users)) {
        let Some(login) = trimmed(node.login.as_deref()) else {
            continue;
        };
        host_matches.insert(login.clone());
        let key = format!("user {login}");
        if Some(&login) == author.as_ref() || requested_keys.contains(&key) {
            continue;
        }
        set(
            key,
            PullRequestReviewerCandidate {
                is_bot: None,
                id: login.clone(),
                kind: "user".to_owned(),
                login,
                name: trimmed(node.name.as_deref()),
                avatar_url: trimmed(node.avatar_url.as_deref()),
                is_requested: false,
            },
        );
    }
    let searching = query.is_some_and(|query| !js_trim(query).is_empty());
    Some(PullRequestReviewerCandidateList {
        candidates: candidates
            .into_iter()
            .map(|(_, candidate)| candidate)
            .filter(|candidate| {
                !searching || (candidate.kind == "user" && host_matches.contains(&candidate.id))
            })
            .collect(),
        truncated: repository
            .assignable_users
            .page_info
            .as_ref()
            .is_some_and(|info| info.has_next_page == Some(true)),
    })
}

/// `ReviewerRequestSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewerRequest {
    pub reviewers: Vec<String>,
    pub team_reviewers: Vec<String>,
}

/// `buildReviewerRequest`, over `(id, kind)` pairs.
pub fn build_reviewer_request(reviewers: &[(&str, &str)]) -> ReviewerRequest {
    let of_kind = |wanted: &str| {
        reviewers
            .iter()
            .filter(|(_, kind)| *kind == wanted)
            .map(|(id, _)| (*id).to_owned())
            .collect()
    };
    ReviewerRequest {
        reviewers: of_kind("user"),
        team_reviewers: of_kind("team"),
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppliedLabels {
    pub labels: Option<Connection<LabelNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelsRepository {
    pub labels: Option<Connection<LabelNode>>,
    pub pull_request: Option<AppliedLabels>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LabelCandidatesResult {
    pub repository: Option<LabelsRepository>,
}

fn has_next_page(connection: Option<&Connection<LabelNode>>) -> bool {
    connection
        .and_then(|connection| connection.page_info.as_ref())
        .is_some_and(|info| info.has_next_page == Some(true))
}

/// Keep applied labels removable even when absent from the repository page.
pub fn to_label_candidates(
    result: &LabelCandidatesResult,
) -> Option<PullRequestLabelCandidateList> {
    let repository = result.repository.as_ref()?;
    let mut applied: Vec<String> = Vec::new();
    let worn = repository
        .pull_request
        .as_ref()
        .and_then(|pull_request| pull_request.labels.as_ref());
    for name in nodes_of(worn).filter_map(|label| trimmed(Some(&label.name))) {
        if !applied.contains(&name) {
            applied.push(name);
        }
    }
    let mut candidates: Vec<PullRequestLabelCandidate> = Vec::new();
    for node in nodes_of(repository.labels.as_ref()) {
        let Some(name) = trimmed(Some(&node.name)) else {
            continue;
        };
        let candidate = PullRequestLabelCandidate {
            is_applied: applied.contains(&name),
            color: trimmed(node.color.as_deref()),
            description: trimmed(node.description.as_deref()),
            name,
        };
        match candidates
            .iter_mut()
            .find(|known| known.name == candidate.name)
        {
            Some(known) => *known = candidate,
            None => candidates.push(candidate),
        }
    }
    let missing: Vec<PullRequestLabelCandidate> = applied
        .into_iter()
        .filter(|name| !candidates.iter().any(|known| known.name == *name))
        .map(|name| PullRequestLabelCandidate {
            name,
            color: None,
            description: None,
            is_applied: true,
        })
        .collect();
    Some(PullRequestLabelCandidateList {
        candidates: missing.into_iter().chain(candidates).collect(),
        truncated: has_next_page(repository.labels.as_ref()),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepositoryLabelsRepository {
    pub labels: Option<Connection<LabelNode>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepositoryLabelsResult {
    pub repository: Option<RepositoryLabelsRepository>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubRepositoryLabels {
    pub items: Vec<PullRequestLabel>,
    pub truncated: bool,
}

/// `toRepositoryLabels`.
pub fn to_repository_labels(result: &RepositoryLabelsResult) -> Option<GitHubRepositoryLabels> {
    let repository = result.repository.as_ref()?;
    Some(GitHubRepositoryLabels {
        items: nodes_of(repository.labels.as_ref())
            .filter_map(|node| {
                Some(PullRequestLabel {
                    name: trimmed(Some(&node.name))?,
                    color: trimmed(node.color.as_deref()),
                    description: None,
                })
            })
            .collect(),
        truncated: has_next_page(repository.labels.as_ref()),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    fn comments_page(nodes: Value) -> GitHubReviewThreadCommentsPage {
        let result = serde_json::from_value(json!({
            "repository": { "pullRequest": { "id": "PR_1" } },
            "node": {
                "__typename": "PullRequestReviewThread",
                "pullRequest": { "id": "PR_1" },
                "comments": {
                    "pageInfo": { "hasNextPage": false, "endCursor": "Y3Vyc29yOjk" },
                    "nodes": nodes,
                },
            },
        }))
        .unwrap();
        to_review_thread_comments_page(&result)
    }

    #[test]
    fn ends_a_thread_walk_on_the_last_page_counting_what_it_hid() {
        let page = comments_page(json!([
            { "id": "t8", "body": "spam", "createdAt": "2026-07-01T00:00:00Z", "isMinimized": true },
            { "id": "t9", "body": "last", "createdAt": "2026-07-01T00:00:00Z" },
        ]));
        let ids: Vec<_> = page.comments.iter().map(|comment| &comment.id).collect();
        assert_eq!(ids, vec!["t9"]);
        assert_eq!(page.hidden_count, 1);
        assert_eq!(page.next_cursor, None);
        assert!(page.belongs_to_pull_request);
    }

    #[test]
    fn keeps_named_reaction_groups_and_drops_unknown_and_empty_ones() {
        let page = comments_page(json!([{
            "id": "t1", "body": "nice", "createdAt": "2026-07-01T00:00:00Z",
            "reactionGroups": [
                { "content": "THUMBS_UP", "viewerHasReacted": true,
                  "reactors": { "totalCount": 2,
                    "nodes": [{ "login": "julius" }, { "login": "bilal" }] } },
                { "content": "PARTY_PARROT",
                  "reactors": { "totalCount": 1, "nodes": [{ "login": "hubot" }] } },
                { "content": "HEART", "reactors": { "totalCount": 0, "nodes": [] } },
                { "content": "ROCKET", "reactors": { "totalCount": 140,
                    "nodes": [{ "login": "a" }, { "login": "b" }, { "login": "c" }] } },
            ],
        }]));
        assert_eq!(
            serde_json::to_value(&page.comments[0].reactions).unwrap(),
            json!([
                { "content": "thumbs-up", "count": 2, "actors": ["julius", "bilal"],
                  "viewerHasReacted": true },
                { "content": "rocket", "count": 140, "actors": ["a", "b", "c"],
                  "viewerHasReacted": false },
            ])
        );
    }

    #[test]
    fn counts_the_roles_that_can_push_as_write() {
        for permission in ["ADMIN", "MAINTAIN", "WRITE"] {
            assert!(to_can_write(Some(Some(permission))));
        }
        for permission in ["TRIAGE", "READ", "NONE"] {
            assert!(!to_can_write(Some(Some(permission))));
        }
        assert!(!to_can_write(None));
        assert!(to_can_write(Some(None)));
        assert!(to_can_triage(Some(None)));
    }

    #[test]
    fn keeps_a_worn_label_the_repository_no_longer_defines() {
        let result = serde_json::from_value(json!({ "repository": {
            "labels": {
                "pageInfo": { "hasNextPage": false },
                "nodes": [{ "name": "bug", "color": "d73a4a", "description": null }],
            },
            "pullRequest": { "labels": { "nodes": [{ "name": "legacy" }] } },
        } }))
        .unwrap();
        let list = to_label_candidates(&result).unwrap();
        let names: Vec<_> = list
            .candidates
            .iter()
            .map(|label| (label.name.as_str(), label.is_applied))
            .collect();
        assert_eq!(names, vec![("legacy", true), ("bug", false)]);
    }

    fn candidates(repository: Value) -> PullRequestReviewerCandidateList {
        let result = serde_json::from_value(json!({ "repository": repository })).unwrap();
        to_reviewer_candidates(&result, None).unwrap()
    }

    #[test]
    fn leaves_the_author_out_of_the_reviewer_candidates() {
        let list = candidates(json!({
            "assignableUsers": {
                "pageInfo": { "hasNextPage": false },
                "nodes": [
                    { "login": "bilal", "name": null, "avatarUrl": "" },
                    { "login": "octocat", "name": "The Octocat", "avatarUrl": "" },
                ],
            },
            "pullRequest": { "author": { "login": "bilal" }, "reviewRequests": { "nodes": [] } },
        }));
        assert_eq!(
            serde_json::to_value(&list.candidates).unwrap(),
            json!([{ "id": "octocat", "kind": "user", "login": "octocat",
                "name": "The Octocat", "avatarUrl": null, "isRequested": false }])
        );
        assert!(!list.truncated);
    }

    #[test]
    fn keeps_a_requested_team_apart_from_the_people() {
        let list = candidates(json!({
            "assignableUsers": {
                "pageInfo": { "hasNextPage": false },
                "nodes": [{ "login": "octocat", "name": null, "avatarUrl": "" }],
            },
            "pullRequest": { "author": null, "reviewRequests": { "nodes": [
                { "requestedReviewer": { "__typename": "Team", "slug": "reviewers",
                    "combinedSlug": "acme/reviewers", "teamName": "Reviewers",
                    "teamAvatarUrl": null } },
            ] } },
        }));
        assert_eq!(
            serde_json::to_value(&list.candidates).unwrap(),
            json!([
                { "id": "reviewers", "kind": "team", "login": "acme/reviewers",
                  "name": "Reviewers", "avatarUrl": null, "isRequested": true },
                { "id": "octocat", "kind": "user", "login": "octocat", "name": null,
                  "avatarUrl": null, "isRequested": false },
            ])
        );
    }

    #[test]
    fn sends_people_and_teams_in_two_lists() {
        assert_eq!(
            build_reviewer_request(&[
                ("octocat", "user"),
                ("reviewers", "team"),
                ("hubot", "user")
            ]),
            ReviewerRequest {
                reviewers: vec!["octocat".to_owned(), "hubot".to_owned()],
                team_reviewers: vec!["reviewers".to_owned()],
            }
        );
    }
}

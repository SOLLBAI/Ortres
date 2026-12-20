#![allow(dead_code)]
//! Port of packages/source-control-gitcafe/src/server/gitCafePullRequestJson.ts lines 1–305
//! Declarations: Actor, PullState, GitCafePull, GitCafePulls, GitCafePullDetail, CommentCapabilities, GitCafeComment, GitCafeComments, GitCafeReviews, GitCafeCommits, GitCafeLabels, GitCafeActorEntries, GitCafeReactions, GitCafeStack, GitCafeStackEnvelope, GitCafeDiffFile, GitCafeDiffFiles, GitCafeDiff, GitCafeChecks, GitCafePeople, toPeople
//! This file is split into parts that run in parallel. Part 1 (mod.rs) holds shared types and mod lines.

use serde::{Deserialize, Serialize};

fn trim_optional_string(value: Option<&str>) -> Option<String> {
    value.and_then(|v| {
        let t = v.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum Actor {
    #[serde(rename = "local")]
    Local {
        #[serde(rename = "actorId")]
        actor_id: String,
        handle: String,
        #[serde(rename = "displayName")]
        display_name: Option<String>,
        #[serde(rename = "avatarUrl")]
        avatar_url: Option<String>,
        bot: Option<bool>,
    },
    #[serde(rename = "github")]
    Github {
        #[serde(rename = "actorId")]
        actor_id: String,
        login: String,
        #[serde(rename = "avatarUrl")]
        avatar_url: Option<String>,
        #[serde(rename = "accountType")]
        account_type: Option<String>,
        #[serde(rename = "linkedProfile")]
        linked_profile: Option<LinkedProfile>,
    },
    #[serde(rename = "unavailable")]
    Unavailable {
        #[serde(rename = "actorId")]
        actor_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkedProfile {
    pub handle: String,
    #[serde(rename = "actorId")]
    pub actor_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PullState {
    #[serde(rename = "open")]
    Open,
    #[serde(rename = "closed")]
    Closed,
    #[serde(rename = "merged")]
    Merged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafePull {
    pub id: String,
    pub number: i64,
    pub title: String,
    pub state: PullState,
    pub draft: bool,
    #[serde(rename = "sourceBranch")]
    pub source_branch: String,
    #[serde(rename = "targetBranch")]
    pub target_branch: String,
    #[serde(rename = "headOid")]
    pub head_oid: Option<String>,
    pub author: Actor,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    pub version: i64,
    pub reviewers: Option<Vec<ReviewerActor>>,
    pub labels: Option<Vec<Label>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewerActor {
    pub actor: Actor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafePulls {
    pub items: Vec<GitCafePull>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafePullDetail {
    pub id: String,
    pub number: i64,
    pub title: String,
    pub state: PullState,
    pub draft: bool,
    #[serde(rename = "sourceBranch")]
    pub source_branch: String,
    #[serde(rename = "targetBranch")]
    pub target_branch: String,
    #[serde(rename = "headOid")]
    pub head_oid: Option<String>,
    pub author: Actor,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    pub version: i64,
    pub reviewers: Option<Vec<ReviewerActor>>,
    pub labels: Option<Vec<Label>>,
    pub description: Option<String>,
    #[serde(rename = "closedAt")]
    pub closed_at: Option<String>,
    #[serde(rename = "mergedAt")]
    pub merged_at: Option<String>,
    #[serde(rename = "sourceRepo")]
    pub source_repo: Option<SourceRepo>,
    #[serde(rename = "observedBaseOid")]
    pub observed_base_oid: Option<String>,
    #[serde(rename = "mergeRoute")]
    pub merge_route: Option<String>,
    #[serde(rename = "lockedAt")]
    pub locked_at: Option<String>,
    #[serde(rename = "viewerActorId")]
    pub viewer_actor_id: Option<String>,
    #[serde(rename = "mergeResultOid")]
    pub merge_result_oid: Option<String>,
    #[serde(rename = "providerMerge")]
    pub provider_merge: Option<ProviderMerge>,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRepo {
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderMerge {
    #[serde(rename = "mergedAt")]
    pub merged_at: String,
    #[serde(rename = "mergeCommitOid")]
    pub merge_commit_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub comment: bool,
    pub review: bool,
    pub merge: bool,
    pub edit: bool,
    pub moderate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentCapabilities {
    pub edit: bool,
    pub hide: bool,
    pub unhide: bool,
    pub delete: bool,
    pub resolve: bool,
    pub unresolve: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeComment {
    pub id: String,
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub version: Option<i64>,
    pub author: Actor,
    pub body: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub side: Option<String>,
    #[serde(rename = "commitOid")]
    pub commit_oid: Option<String>,
    #[serde(rename = "resolvedAt")]
    pub resolved_at: Option<String>,
    pub capabilities: Option<CommentCapabilities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeComments {
    pub items: Vec<GitCafeComment>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeReviews {
    pub items: Vec<Review>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub author: Actor,
    pub body: Option<String>,
    pub verdict: String,
    #[serde(rename = "dismissedAt")]
    pub dismissed_at: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeCommits {
    pub items: Vec<Commit>,
    pub truncated: bool,
    pub next: Option<String>,
    #[serde(rename = "headOid")]
    pub head_oid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Commit {
    pub oid: String,
    pub summary: String,
    pub time: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeLabels {
    pub items: Vec<LabelItem>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelItem {
    pub id: String,
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeActorEntries {
    pub items: Vec<ActorEntry>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActorEntry {
    pub id: String,
    pub actor: Actor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeReactions {
    pub items: Vec<Reaction>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reaction {
    pub subject: ReactionSubject,
    pub emoji: Emoji,
    pub count: i64,
    #[serde(rename = "viewerReactionId")]
    pub viewer_reaction_id: Option<String>,
    pub reactors: Vec<Actor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactionSubject {
    pub kind: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Emoji {
    #[serde(rename = "unicode")]
    Unicode { value: String },
    #[serde(rename = "custom")]
    Custom { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeStack {
    pub id: String,
    pub number: i64,
    pub revision: i64,
    #[serde(rename = "landingBase")]
    pub landing_base: String,
    pub members: Vec<StackMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackMember {
    #[serde(rename = "pullRequestNumber")]
    pub pull_request_number: i64,
    pub title: String,
    pub state: PullState,
    pub draft: bool,
    #[serde(rename = "sourceBranch")]
    pub source_branch: String,
    #[serde(rename = "headOid")]
    pub head_oid: Option<String>,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeStackEnvelope {
    pub stack: Option<GitCafeStack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeDiffFile {
    pub path: String,
    #[serde(rename = "oldPath")]
    pub old_path: Option<String>,
    pub status: Option<String>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub binary: Option<bool>,
    #[serde(rename = "tooLarge")]
    pub too_large: Option<bool>,
    #[serde(rename = "hunksOmitted")]
    pub hunks_omitted: Option<bool>,
    #[serde(rename = "isSubmodule")]
    pub is_submodule: Option<bool>,
    #[serde(rename = "oldOid")]
    pub old_oid: Option<String>,
    #[serde(rename = "newOid")]
    pub new_oid: Option<String>,
    pub hunks: Option<Vec<Hunk>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hunk {
    #[serde(rename = "oldStart")]
    pub old_start: i64,
    #[serde(rename = "oldLines")]
    pub old_lines: i64,
    #[serde(rename = "newStart")]
    pub new_start: i64,
    #[serde(rename = "newLines")]
    pub new_lines: i64,
    pub lines: Vec<HunkLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HunkLine {
    pub origin: String,
    pub content: String,
}

pub type GitCafeDiffFiles = Vec<GitCafeDiffFile>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeDiff {
    pub items: GitCafeDiffFiles,
    pub truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafeChecks {
    pub items: Vec<Check>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub id: Option<String>,
    pub provider: Option<String>,
    #[serde(rename = "githubApp")]
    pub github_app: Option<String>,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub summary: Option<String>,
    #[serde(rename = "detailsUrl")]
    pub details_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCafePeople {
    pub items: Vec<Person>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub handle: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PullRequestActor {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

pub fn to_people(people: &GitCafePeople, host: &str) -> Vec<PullRequestActor> {
    people
        .items
        .iter()
        .map(|person| {
            let avatar_url = person.avatar_url.as_deref().map(|url| {
                if url.starts_with("http://") || url.starts_with("https://") {
                    url.to_string()
                } else {
                    format!(
                        "https://{host}{}",
                        if url.starts_with('/') {
                            url.to_string()
                        } else {
                            format!("/{url}")
                        }
                    )
                }
            });
            // TS: new URL(person.avatarUrl, `https://${host}`).href – using simple join for avatars that are paths
            // For our port, if avatarUrl is absolute path starting with /, resolve against https://host
            // If it's relative without /, also resolve.
            // Implementation above already handles / case, but TS new URL with base will resolve both.
            // For simplicity, keep as above plus handle case where url is "/avatars/one" -> https://host/avatars/one
            PullRequestActor {
                login: person.handle.clone(),
                name: person.display_name.clone(),
                avatar_url,
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn to_people_maps_handle_and_avatar() {
        let people = GitCafePeople {
            items: vec![
                Person {
                    handle: "alice".to_string(),
                    display_name: Some("Alice".to_string()),
                    avatar_url: Some("/avatars/one".to_string()),
                },
                Person {
                    handle: "bob".to_string(),
                    display_name: None,
                    avatar_url: None,
                },
            ],
            next: None,
        };
        let actors = to_people(&people, "git.cafe");
        assert_eq!(actors[0].login, "alice");
        assert_eq!(actors[0].name, Some("Alice".to_string()));
        assert_eq!(
            actors[0].avatar_url,
            Some("https://git.cafe/avatars/one".to_string())
        );
        assert_eq!(actors[1].avatar_url, None);
    }

    #[test]
    fn actor_union_deserializes_local_and_github_and_unavailable() {
        let local_json = r#"{"kind":"local","actorId":"act_one","handle":"alice","displayName":null,"avatarUrl":"/avatars/one"}"#;
        let local: Actor = serde_json::from_str(local_json).unwrap();
        match local {
            Actor::Local { handle, .. } => assert_eq!(handle, "alice"),
            _ => panic!("expected local"),
        }
        let github_json =
            r#"{"kind":"github","actorId":"act_github","login":"upstream","avatarUrl":null}"#;
        let github: Actor = serde_json::from_str(github_json).unwrap();
        match github {
            Actor::Github { login, .. } => assert_eq!(login, "upstream"),
            _ => panic!("expected github"),
        }
        let unavailable_json = r#"{"kind":"unavailable","actorId":"act_deleted"}"#;
        let unavailable: Actor = serde_json::from_str(unavailable_json).unwrap();
        match unavailable {
            Actor::Unavailable { actor_id } => assert_eq!(actor_id, "act_deleted"),
            _ => panic!("expected unavailable"),
        }
    }

    #[test]
    fn gitcafe_pull_deserializes() {
        let json = r#"{"id":"pr_one","number":7,"title":"Change","state":"open","draft":true,"sourceBranch":"feature","targetBranch":"main","headOid":"abcdef","author":{"kind":"local","actorId":"act_one","handle":"alice","displayName":null,"avatarUrl":"/avatars/one"},"createdAt":"2026-09-12T12:00:00Z","updatedAt":"2026-09-12T12:00:00Z","version":1}"#;
        let pull: GitCafePull = serde_json::from_str(json).unwrap();
        assert_eq!(pull.id, "pr_one");
        assert_eq!(pull.number, 7);
        assert!(pull.draft);
    }

    #[test]
    fn gitcafe_checks_deserializes() {
        let json = r#"{"items":[{"name":"Check","status":"queued","conclusion":null,"summary":null,"detailsUrl":null}],"next":null}"#;
        let checks: GitCafeChecks = serde_json::from_str(json).unwrap();
        assert_eq!(checks.items[0].name, "Check");
    }

    #[test]
    fn gitcafe_diff_file_statuses() {
        let json = r#"{"path":"file.ts","status":"modified","hunks":[]}"#;
        let diff_file: GitCafeDiffFile = serde_json::from_str(json).unwrap();
        assert_eq!(diff_file.path, "file.ts");
        assert_eq!(diff_file.status, Some("modified".to_string()));
    }
}

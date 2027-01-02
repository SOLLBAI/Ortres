#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts`
//! lines 1-309 (part 1 of the split; `toChangedFiles` at line 310+ and the
//! decoders that use these schemas are later parts).
//!
//! Schema structs become serde structs with the exact snake_case JSON field
//! names. `TrimmedNonEmptyString` (contracts) is not generated, so
//! `RawCommit.id` decodes as a plain `String` and trims/emptiness is
//! enforced by `decode_raw_commit` below. Contract output types
//! (`PullRequestActor` etc.) are not generated into `ortres-types`, so
//! `GitLabMergeRequestListItem`/`Detail` keep those fields as the small
//! local enums/structs the TS mappings produce, serialized with the same
//! camelCase keys.

pub mod git_lab_merge_request_list_batch;
pub mod git_lab_revert_target;
pub mod merge_messages_graphql_query;
pub mod merge_request_watch_fingerprint_graphql_query;
pub mod server_version_graphql_query;
pub mod to_changed_files;
pub mod to_reactions;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::server_pull_request_utils::trim_optional_string as trimmed;

/// `RawUserSchema` (lines 31-36).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawUser {
    #[serde(default)]
    pub id: Option<i64>,
    pub username: String,
    #[serde(default)]
    pub name: Option<Option<String>>,
    #[serde(default)]
    pub avatar_url: Option<Option<String>>,
}

/// `RawPipelineSchema` (lines 38-44).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawPipeline {
    #[serde(default)]
    pub id: Option<Option<i64>>,
    #[serde(default)]
    pub project_id: Option<Option<i64>>,
    #[serde(default)]
    pub status: Option<Option<String>>,
    #[serde(default)]
    pub web_url: Option<Option<String>>,
    #[serde(default)]
    pub source: Option<Option<String>>,
}

/// `RawTriggerJobSchema` (lines 46-50).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawTriggerJob {
    pub name: String,
    #[serde(default)]
    pub allow_failure: Option<Option<bool>>,
    #[serde(default)]
    pub downstream_pipeline: Option<Option<RawPipeline>>,
}

/// `RawDiffRefs` (lines 52-56).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawDiffRefs {
    pub base_sha: String,
    pub head_sha: String,
    pub start_sha: String,
}

/// `RawMergeRequestDiffRefs` (lines 58-62).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawMergeRequestDiffRefs {
    pub base_sha: Option<String>,
    pub head_sha: Option<String>,
    pub start_sha: Option<String>,
}

/// `RawLabelRefSchema` (lines 65-72). `with_labels_details=true` returns
/// label objects; hosts that ignore it still send names.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum RawLabelRef {
    Name(String),
    Detail {
        name: String,
        #[serde(default)]
        color: Option<Option<String>>,
        #[serde(default)]
        description: Option<Option<String>>,
    },
}

/// `RawMergeRequestSchema` (lines 74-112).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawMergeRequest {
    pub iid: i64,
    pub title: String,
    pub web_url: String,
    #[serde(default)]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub author: Option<Option<RawUser>>,
    #[serde(default)]
    pub assignees: Option<Option<Vec<RawUser>>>,
    pub source_branch: String,
    pub target_branch: String,
    #[serde(default)]
    pub sha: Option<Option<String>>,
    #[serde(default)]
    pub state: Option<Option<String>>,
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub work_in_progress: Option<bool>,
    #[serde(default)]
    pub detailed_merge_status: Option<Option<String>>,
    #[serde(default)]
    pub merge_status: Option<Option<String>>,
    #[serde(default)]
    pub has_conflicts: Option<Option<bool>>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub merged_at: Option<Option<String>>,
    #[serde(default)]
    pub closed_at: Option<Option<String>>,
    #[serde(default)]
    pub reviewers: Option<Option<Vec<RawUser>>>,
    #[serde(default)]
    pub labels: Option<Option<Vec<RawLabelRef>>>,
    /// GitLab reports "1000+" past its counting limit.
    #[serde(default)]
    pub changes_count: Option<Option<String>>,
    #[serde(default)]
    pub head_pipeline: Option<Option<RawPipeline>>,
    #[serde(default)]
    pub user: Option<Option<RawMergeRequestUser>>,
    #[serde(default)]
    pub merge_when_pipeline_succeeds: Option<Option<bool>>,
    #[serde(default)]
    pub auto_merge_enabled: Option<Option<bool>>,
    #[serde(default)]
    pub squash_on_merge: Option<Option<bool>>,
    #[serde(default)]
    pub squash: Option<Option<bool>>,
    /// Only detail reads with include_diverged_commits_count return this expensive count.
    #[serde(default)]
    pub diverged_commits_count: Option<Option<i64>>,
    #[serde(default)]
    pub source_project_id: Option<Option<i64>>,
    #[serde(default)]
    pub target_project_id: Option<Option<i64>>,
    /// Null on merge requests from the same project, where it means nothing.
    #[serde(default)]
    pub allow_collaboration: Option<Option<bool>>,
    #[serde(default)]
    pub diff_refs: Option<Option<RawMergeRequestDiffRefs>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawMergeRequestUser {
    #[serde(default)]
    pub can_merge: Option<bool>,
}

/// `RawNoteSchema` (lines 114-129).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawNote {
    pub id: i64,
    #[serde(default)]
    pub body: Option<Option<String>>,
    #[serde(default)]
    pub author: Option<Option<RawUser>>,
    pub created_at: String,
    #[serde(default)]
    pub system: Option<bool>,
    #[serde(default)]
    pub r#type: Option<Option<String>>,
    #[serde(default)]
    pub position: Option<Option<RawNotePosition>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawNotePosition {
    #[serde(default)]
    pub new_path: Option<Option<String>>,
    #[serde(default)]
    pub old_path: Option<Option<String>>,
}

/// `RawDiscussionNoteSchema` (lines 131-153).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawDiscussionNote {
    pub id: i64,
    #[serde(default)]
    pub body: Option<Option<String>>,
    #[serde(default)]
    pub author: Option<Option<RawUser>>,
    pub created_at: String,
    #[serde(default)]
    pub system: Option<bool>,
    #[serde(default)]
    pub resolvable: Option<bool>,
    #[serde(default)]
    pub resolved: Option<Option<bool>>,
    #[serde(default)]
    pub position: Option<Option<RawDiscussionNotePosition>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawDiscussionNotePosition {
    #[serde(default)]
    pub position_type: Option<Option<String>>,
    #[serde(default)]
    pub new_path: Option<Option<String>>,
    #[serde(default)]
    pub old_path: Option<Option<String>>,
    #[serde(default)]
    pub new_line: Option<Option<i64>>,
    #[serde(default)]
    pub old_line: Option<Option<i64>>,
    #[serde(default)]
    pub base_sha: Option<Option<String>>,
    #[serde(default)]
    pub start_sha: Option<Option<String>>,
    #[serde(default)]
    pub head_sha: Option<Option<String>>,
}

/// `RawDiscussionSchema` (lines 155-158).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawDiscussion {
    pub id: String,
    #[serde(default)]
    pub notes: Option<Option<Vec<RawDiscussionNote>>>,
}

/// `RawDiffRefsSchema` (lines 160-162).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawDiffRefsEnvelope {
    #[serde(default)]
    pub diff_refs: Option<Option<RawDiffRefs>>,
}

/// `RawRevertTargetSchema` (lines 164-170).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawRevertTarget {
    pub title: String,
    pub state: String,
    pub target_branch: String,
    #[serde(default)]
    pub merge_commit_sha: Option<Option<String>>,
    #[serde(default)]
    pub squash_commit_sha: Option<Option<String>>,
}

/// `RawCommitSchema` (lines 172-188). `id` is `TrimmedNonEmptyString` in
/// TS; enforced in `decode_raw_commit`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawCommit {
    pub id: String,
    #[serde(default)]
    pub title: Option<Option<String>>,
    #[serde(default)]
    pub committed_date: Option<Option<String>>,
    #[serde(default)]
    pub created_at: Option<Option<String>>,
    #[serde(default)]
    pub parent_ids: Option<Vec<String>>,
    #[serde(default)]
    pub author_name: Option<Option<String>>,
    #[serde(default)]
    pub author_email: Option<Option<String>>,
    #[serde(default)]
    pub stats: Option<Option<RawCommitStats>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawCommitStats {
    #[serde(default)]
    pub additions: Option<i64>,
    #[serde(default)]
    pub deletions: Option<i64>,
}

/// Decode a raw commit, enforcing `TrimmedNonEmptyString` on `id`
/// (trimmed, non-empty; the trimmed value is kept).
pub fn decode_raw_commit(value: &Value) -> Option<RawCommit> {
    let mut commit: RawCommit = serde_json::from_value(value.clone()).ok()?;
    commit.id = trimmed(Some(&commit.id))?;
    Some(commit)
}

/// `RawDiffSchema` (lines 190-201).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawDiff {
    pub old_path: String,
    pub new_path: String,
    #[serde(default)]
    pub a_mode: Option<Option<String>>,
    #[serde(default)]
    pub b_mode: Option<Option<String>>,
    #[serde(default)]
    pub new_file: Option<bool>,
    #[serde(default)]
    pub renamed_file: Option<bool>,
    #[serde(default)]
    pub deleted_file: Option<bool>,
    #[serde(default)]
    pub diff: Option<Option<String>>,
    #[serde(default)]
    pub too_large: Option<Option<bool>>,
    #[serde(default)]
    pub collapsed: Option<Option<bool>>,
}

/// `RawViewerSchema` (lines 203-205).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawViewer {
    #[serde(default)]
    pub username: Option<Option<String>>,
}

/// `RawProjectMergeSettingsSchema` (lines 207-210).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawProjectMergeSettings {
    #[serde(default)]
    pub merge_method: Option<Option<String>>,
    #[serde(default)]
    pub squash_option: Option<Option<String>>,
    #[serde(default)]
    pub merge_trains_enabled: Option<Option<bool>>,
}

/// `PullRequestActor` contract fields this part produces (`login`, `name`, `avatarUrl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabActor {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// `PullRequestLabel` contract fields this part produces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitLabLabel {
    pub name: String,
    pub color: Option<String>,
    /// Absent where GitLab sent only the label's name, and null where it has no description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
}

/// `PullRequestState` values.
pub type GitLabPullRequestState = &'static str;
/// `PullRequestMergeability` values.
pub type GitLabPullRequestMergeability = &'static str;

/// `GitLabMergeRequestListItem` (lines 212-229). Contract sub-types the
/// generated types do not cover yet stay local (see module docs).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabMergeRequestListItem {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<GitLabActor>,
    pub head_branch: String,
    pub base_branch: String,
    pub state: GitLabPullRequestState,
    pub is_draft: bool,
    pub mergeability: GitLabPullRequestMergeability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_required: Option<bool>,
    pub additions: i64,
    pub deletions: i64,
    pub created_at: String,
    pub updated_at: String,
    pub review_request_logins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<GitLabActor>>,
    pub labels: Vec<GitLabLabel>,
}

/// `GitLabMergeRequestDetail` (lines 231-258). `checks`/`reviewers` etc.
/// are later-part payloads; the field shapes are fixed here so later parts
/// fill them without redefining the interface.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabMergeRequestDetail {
    #[serde(flatten)]
    pub list_item: GitLabMergeRequestListItem,
    pub body: String,
    pub changed_files: i64,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub reviewers: Vec<GitLabActor>,
    pub checks: Vec<Value>,
    pub viewer_can_merge: bool,
    /// GitLab refuses an immediate merge until every thread is resolved; auto-merge can still arm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_threads_block_merge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer_can_delete_branch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer_can_edit_labels: Option<bool>,
    pub reviewer_ids: Vec<i64>,
    pub reviewer_users: Vec<GitLabReviewerUser>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_method: Option<String>,
    /// Absent means not counted, not up to date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diverged_commits: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_refs: Option<GitLabDiffRefs>,
    /// On a fork the pipeline often belongs to the source project, not the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_pipeline: Option<GitLabHeadPipeline>,
    /// Whether target maintainers may push to the source branch. Only set on merge requests from forks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_can_modify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer_can_edit_maintainer_edits: Option<bool>,
}

/// `PullRequestActor & { readonly id: number }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitLabReviewerUser {
    pub id: i64,
    #[serde(flatten)]
    pub actor: GitLabActor,
}

/// `GitLabDiffRefs` as filled by later parts from `RawMergeRequestDiffRefs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabDiffRefs {
    pub base_sha: String,
    pub head_sha: String,
    pub start_sha: String,
}

/// `{ readonly id: number; readonly projectId: number }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabHeadPipeline {
    pub id: i64,
    pub project_id: i64,
}

/// `toActor` (lines 260-265): trimmed username, `None` when blank.
pub fn to_actor(raw: Option<&RawUser>) -> Option<GitLabActor> {
    let login = trimmed(raw.map(|u| u.username.as_str()))?;
    Some(GitLabActor {
        login,
        name: raw.and_then(|u| {
            u.name
                .as_ref()
                .and_then(|n| n.as_deref())
                .and_then(|n| trimmed(Some(n)))
        }),
        avatar_url: raw.and_then(|u| {
            u.avatar_url
                .as_ref()
                .and_then(|a| a.as_deref())
                .and_then(|a| trimmed(Some(a)))
        }),
    })
}

/// `toState` (lines 267-279).
pub fn to_state(state: Option<&str>, merged_at: Option<&str>) -> GitLabPullRequestState {
    if trimmed(merged_at).is_some() {
        return "merged";
    }
    match state.map(|s| s.trim().to_lowercase()).as_deref() {
        Some("merged") => "merged",
        Some("closed") => "closed",
        _ => "open",
    }
}

/// `toMergeability` (lines 281-293).
pub fn to_mergeability(
    has_conflicts: bool,
    merge_status: Option<&str>,
) -> GitLabPullRequestMergeability {
    if has_conflicts {
        return "conflicting";
    }
    match merge_status.map(|s| s.trim().to_lowercase()).as_deref() {
        Some("can_be_merged") => "mergeable",
        Some("cannot_be_merged") => "conflicting",
        _ => "unknown",
    }
}

/// `MERGE_BLOCKERS`: why GitLab's detailed merge status refuses a merge, in its words.
pub fn merge_blocker(detailed_merge_status: Option<&str>) -> Option<&'static str> {
    let status = detailed_merge_status?.trim().to_lowercase();
    match status.as_str() {
        "blocked_status" => Some("a blocked status must be cleared first"),
        "ci_must_pass" => Some("the pipeline must succeed first"),
        "ci_still_running" => Some("the pipeline is still running"),
        "discussions_not_resolved" => Some("all threads must be resolved first"),
        "draft_status" => Some("this merge request is a draft"),
        "jira_association_missing" => Some("a Jira issue must be linked first"),
        "merge_request_blocked" => Some("another merge request blocks this one"),
        "merge_time" => Some("this merge request cannot be merged yet"),
        "not_approved" => Some("this merge request needs approval first"),
        "not_open" => Some("this merge request is not open"),
        "need_rebase" => Some("this merge request must be rebased first"),
        "requested_changes" => Some("a reviewer requested changes"),
        "security_policy_violations" => Some("a security policy blocks this merge"),
        "status_checks_must_pass" => Some("required status checks must pass first"),
        "title_regex" => Some("the title does not match the required pattern"),
        "unknown" | "unchecked" => Some("GitLab has not finished checking mergeability yet"),
        "user_terms_not_accepted" => Some("the terms must be accepted before merging"),
        _ => None,
    }
}

/// `toLabels` (lines 295-308).
pub fn to_labels(raw: Option<&[RawLabelRef]>) -> Vec<GitLabLabel> {
    let mut out = Vec::new();
    for label in raw.unwrap_or(&[]) {
        match label {
            RawLabelRef::Name(text) => {
                if let Some(name) = trimmed(Some(text)) {
                    out.push(GitLabLabel {
                        name,
                        color: None,
                        description: None,
                    });
                }
            }
            RawLabelRef::Detail {
                name,
                color,
                description,
            } => {
                let Some(name) = trimmed(Some(name)) else {
                    continue;
                };
                out.push(GitLabLabel {
                    name,
                    color: trimmed(color.as_ref().and_then(|c| c.as_deref())),
                    description: Some(trimmed(description.as_ref().and_then(|d| d.as_deref()))),
                });
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw_user() -> RawUser {
        serde_json::from_value(
            json!({"id": 7, "username": "  octocat ", "name": " Mona ", "avatar_url": null}),
        )
        .expect("raw user")
    }

    #[test]
    fn to_actor_trims_and_rejects_blank_login() {
        let actor = to_actor(Some(&raw_user())).expect("actor");
        assert_eq!(actor.login, "octocat");
        assert_eq!(actor.name.as_deref(), Some("Mona"));
        assert!(actor.avatar_url.is_none());
        let blank = RawUser {
            id: None,
            username: "  ".into(),
            name: None,
            avatar_url: None,
        };
        assert!(to_actor(Some(&blank)).is_none());
        assert!(to_actor(None).is_none());
    }

    #[test]
    fn to_state_merged_at_wins_and_case_insensitive() {
        assert_eq!(
            to_state(Some("opened"), Some("2026-01-01T00:00:00Z")),
            "merged"
        );
        assert_eq!(to_state(Some("MERGED"), None), "merged");
        assert_eq!(to_state(Some(" Closed "), None), "closed");
        assert_eq!(to_state(Some("opened"), Some("  ")), "open");
        assert_eq!(to_state(None, None), "open");
    }

    #[test]
    fn to_mergeability_conflicts_win() {
        assert_eq!(to_mergeability(true, Some("can_be_merged")), "conflicting");
        assert_eq!(to_mergeability(false, Some("can_be_merged")), "mergeable");
        assert_eq!(
            to_mergeability(false, Some(" CANNOT_BE_MERGED ")),
            "conflicting"
        );
        assert_eq!(to_mergeability(false, Some("checking")), "unknown");
        assert_eq!(to_mergeability(false, None), "unknown");
    }

    #[test]
    fn to_labels_string_and_detail_and_blank_skip() {
        let labels = vec![
            RawLabelRef::Name(" bug ".into()),
            RawLabelRef::Name("  ".into()),
            RawLabelRef::Detail {
                name: " feat ".into(),
                color: Some(Some(" #fff ".into())),
                description: Some(Some(" desc ".into())),
            },
            RawLabelRef::Detail {
                name: " ".into(),
                color: None,
                description: None,
            },
        ];
        let out = to_labels(Some(&labels));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "bug");
        assert!(out[0].color.is_none());
        assert_eq!(out[1].name, "feat");
        assert_eq!(out[1].color.as_deref(), Some("#fff"));
        assert_eq!(out[1].description, Some(Some("desc".into())));
        assert!(to_labels(None).is_empty());
    }

    #[test]
    fn raw_merge_request_decodes_gitlab_payload() {
        let raw: RawMergeRequest = serde_json::from_value(json!({
            "iid": 42, "title": "T", "web_url": "https://gitlab.example.com/a/b/-/merge_requests/42",
            "source_branch": "feat", "target_branch": "main", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-02T00:00:00Z",
            "labels": ["bug", {"name": "feat", "color": "#00f"}],
            "changes_count": "1000+",
            "diff_refs": {"base_sha": null, "head_sha": "abc", "start_sha": "def"}
        }))
        .expect("raw mr");
        assert_eq!(raw.iid, 42);
        assert_eq!(raw.changes_count, Some(Some("1000+".to_owned())));
        assert_eq!(
            to_labels(raw.labels.as_ref().and_then(|l| l.as_deref())).len(),
            2
        );
        assert_eq!(
            to_state(
                raw.state.as_ref().and_then(|s| s.as_deref()),
                raw.merged_at.as_ref().and_then(|m| m.as_deref())
            ),
            "open"
        );
    }

    #[test]
    fn raw_commit_id_must_be_trimmed_non_empty() {
        let ok = decode_raw_commit(&json!({"id": " abc123 ", "title": "x"})).expect("commit");
        assert_eq!(ok.id, "abc123");
        assert!(decode_raw_commit(&json!({"id": "  "})).is_none());
        assert!(decode_raw_commit(&json!({"title": "x"})).is_none());
    }
}

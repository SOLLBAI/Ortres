#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 920–1219: revert target, notes, commits, the
//! assembled patch, and the award emoji names and page schema.

use serde::Deserialize;
use serde_json::Value;

use super::to_changed_files::{DecodeFailure, decode, entry, required, text};
use super::{
    GitLabDiffRefs, RawDiff, RawNote, RawRevertTarget, decode_raw_commit, to_actor,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::{
    js_trim, quote_git_patch_path,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::{
    PullRequestActor, PullRequestComment, PullRequestCommentKind, PullRequestCommit,
    PullRequestReactionContent,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabRevertTarget {
    pub merged: bool,
    pub title: String,
    pub target_branch: String,
    /// `None` for a fast-forward merge without squash, which records neither SHA.
    pub commit_sha: Option<String>,
}

pub fn decode_revert_target_json(raw: &str) -> Result<GitLabRevertTarget, DecodeFailure> {
    let mr: RawRevertTarget = decode(raw)?;
    Ok(GitLabRevertTarget {
        merged: mr.state == "merged",
        commit_sha: trimmed(text(&mr.merge_commit_sha))
            .or_else(|| trimmed(text(&mr.squash_commit_sha))),
        title: mr.title,
        target_branch: mr.target_branch,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabNotes {
    pub comments: Vec<PullRequestComment>,
    pub raw_count: usize,
}

pub fn decode_notes_json(raw: &str) -> Result<GitLabNotes, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut comments = Vec::new();
    for value in rows.iter().filter_map(entry::<RawNote>) {
        if value.system == Some(true) {
            continue;
        }
        let body = text(&value.body).unwrap_or("").to_string();
        if js_trim(&body).is_empty() {
            continue;
        }
        let is_diff_note = text(&value.r#type).map(js_trim) == Some("DiffNote");
        let position = value.position.as_ref().and_then(Option::as_ref);
        comments.push(PullRequestComment {
            id: value.id.to_string(),
            kind: if is_diff_note {
                PullRequestCommentKind::ReviewComment
            } else {
                PullRequestCommentKind::IssueComment
            },
            author: to_actor(value.author.as_ref().and_then(Option::as_ref)).map(|actor| {
                PullRequestActor {
                    is_bot: None,
                    login: actor.login,
                    name: actor.name,
                    avatar_url: actor.avatar_url,
                }
            }),
            body,
            created_at: value.created_at.clone(),
            edited_at: None,
            url: None,
            path: position
                .and_then(|p| trimmed(text(&p.new_path)).or_else(|| trimmed(text(&p.old_path)))),
            review_state: None,
            reactions: None,
            can_edit: None,
        });
    }
    Ok(GitLabNotes {
        comments,
        raw_count: rows.len(),
    })
}

pub fn decode_commits_json(raw: &str) -> Result<Vec<PullRequestCommit>, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut commits = Vec::new();
    for commit in rows.iter().filter_map(decode_raw_commit) {
        let Some(committed_date) =
            trimmed(text(&commit.committed_date)).or_else(|| trimmed(text(&commit.created_at)))
        else {
            continue;
        };
        let stats = commit.stats.as_ref().and_then(Option::as_ref);
        let author_name = trimmed(text(&commit.author_name));
        let login = author_name
            .clone()
            .or_else(|| trimmed(text(&commit.author_email)));
        commits.push(PullRequestCommit {
            message_headline: text(&commit.title).unwrap_or("").to_string(),
            oid: commit.id.clone(),
            committed_date,
            additions: stats.map(|s| s.additions.unwrap_or(0).max(0)),
            deletions: stats.map(|s| s.deletions.unwrap_or(0).max(0)),
            authors: Some(
                login
                    .map(|login| PullRequestActor {
                        is_bot: None,
                        login,
                        name: author_name,
                        avatar_url: None,
                    })
                    .into_iter()
                    .collect(),
            ),
        });
    }
    commits.reverse();
    Ok(commits)
}

pub fn decode_commit_diff_refs_json(raw: &str) -> Result<Option<GitLabDiffRefs>, DecodeFailure> {
    let value: Value = decode(raw)?;
    let commit = decode_raw_commit(&value).ok_or_else(|| "expected a commit".to_string())?;
    let base_sha = commit
        .parent_ids
        .as_ref()
        .and_then(|parents| parents.first())
        .and_then(|parent| trimmed(Some(parent)));
    let head_sha = trimmed(Some(&commit.id));
    Ok(base_sha
        .zip(head_sha)
        .map(|(base_sha, head_sha)| GitLabDiffRefs {
            start_sha: base_sha.clone(),
            base_sha,
            head_sha,
        }))
}

/// The `---` and `+++` paths of a file's header.
fn diff_header_paths(raw: &RawDiff) -> (String, String) {
    let from = if raw.new_file == Some(true) {
        "/dev/null".to_string()
    } else {
        quote_git_patch_path(&format!("a/{}", raw.old_path))
    };
    let to = if raw.deleted_file == Some(true) {
        "/dev/null".to_string()
    } else {
        quote_git_patch_path(&format!("b/{}", raw.new_path))
    };
    (from, to)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestPatch {
    pub patch: String,
    pub truncated: bool,
    pub raw_count: usize,
    /// Files GitLab sent without their diff because they are too large or collapsed.
    pub withheld_paths: Vec<String>,
}

pub fn decode_merge_request_diffs_json(
    raw: &str,
) -> Result<GitLabMergeRequestPatch, DecodeFailure> {
    decode::<Vec<Value>>(raw).map(|entries| merge_request_patch(&entries))
}

#[derive(Deserialize)]
struct RawMergeRequestChanges {
    changes: Vec<Value>,
    overflow: Option<bool>,
    changes_count: Option<String>,
}

/// Older GitLab instances return all files in a non-paginated merge request wrapper.
pub fn decode_merge_request_changes_json(
    raw: &str,
) -> Result<GitLabMergeRequestPatch, DecodeFailure> {
    let decoded: RawMergeRequestChanges = decode(raw)?;
    let mut patch = merge_request_patch(&decoded.changes);
    patch.truncated = patch.truncated
        || decoded.overflow == Some(true)
        || decoded.changes_count.is_some_and(|c| c.ends_with('+'));
    Ok(patch)
}

fn merge_request_patch(entries: &[Value]) -> GitLabMergeRequestPatch {
    let mut sections = Vec::new();
    let mut withheld_paths = Vec::new();
    let mut truncated = false;
    for row in entries {
        let Some(value) = entry::<RawDiff>(row) else {
            truncated = true;
            continue;
        };
        let hunks = text(&value.diff).unwrap_or("");
        let withheld = value.too_large == Some(Some(true)) || value.collapsed == Some(Some(true));
        if hunks.is_empty() && withheld {
            truncated = true;
            withheld_paths.push(value.new_path.clone());
        }
        let (from, to) = diff_header_paths(&value);
        let mut header = vec![format!(
            "diff --git {} {}",
            quote_git_patch_path(&format!("a/{}", value.old_path)),
            quote_git_patch_path(&format!("b/{}", value.new_path))
        )];
        if value.new_file == Some(true) {
            header.push(format!(
                "new file mode {}",
                text(&value.b_mode).unwrap_or("100644")
            ));
        }
        if value.deleted_file == Some(true) {
            header.push(format!(
                "deleted file mode {}",
                text(&value.a_mode).unwrap_or("100644")
            ));
        }
        if value.renamed_file == Some(true) {
            // GitLab has no similarity score; Pierre needs this header to keep the rename.
            let similarity = if !hunks.is_empty() || withheld {
                0
            } else {
                100
            };
            header.push(format!("similarity index {similarity}%"));
            header.push(format!(
                "rename from {}",
                quote_git_patch_path(&value.old_path)
            ));
            header.push(format!(
                "rename to {}",
                quote_git_patch_path(&value.new_path)
            ));
        }
        header.push(format!("--- {from}"));
        header.push(format!("+++ {to}"));
        let header = header.join("\n");
        sections.push(if hunks.is_empty() {
            header
        } else {
            format!("{header}\n{}\n", hunks.strip_suffix('\n').unwrap_or(hunks))
        });
    }
    GitLabMergeRequestPatch {
        patch: sections.join("\n"),
        truncated,
        raw_count: entries.len(),
        withheld_paths,
    }
}

/// `GITLAB_AWARD_BY_CONTENT`.
pub fn git_lab_award_name(content: PullRequestReactionContent) -> &'static str {
    match content {
        PullRequestReactionContent::ThumbsUp => "thumbsup",
        PullRequestReactionContent::ThumbsDown => "thumbsdown",
        PullRequestReactionContent::Laugh => "laughing",
        PullRequestReactionContent::Hooray => "tada",
        PullRequestReactionContent::Confused => "confused",
        PullRequestReactionContent::Heart => "heart",
        PullRequestReactionContent::Rocket => "rocket",
        PullRequestReactionContent::Eyes => "eyes",
    }
}

/// `CONTENT_BY_GITLAB_AWARD`.
pub(super) fn content_by_gitlab_award(name: &str) -> Option<PullRequestReactionContent> {
    use PullRequestReactionContent as Content;
    [
        Content::ThumbsUp,
        Content::ThumbsDown,
        Content::Laugh,
        Content::Hooray,
        Content::Confused,
        Content::Heart,
        Content::Rocket,
        Content::Eyes,
    ]
    .into_iter()
    .find(|content| git_lab_award_name(*content) == name)
}

pub const AWARD_EMOJI_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!, $cursor: String) {
  currentUser { username }
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      awardEmoji { nodes { name user { username } } }
      notes(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes { id author { username bot } lastEditedAt lastEditedBy { username } resolved awardEmoji { nodes { name user { username } } } }
      }
    }
  }
}"#;

#[derive(Deserialize)]
pub(super) struct RawUsername {
    pub username: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RawAwardNode {
    pub name: Option<String>,
    pub user: Option<RawUsername>,
}

#[derive(Deserialize)]
pub(super) struct RawAwardEmojiNodes {
    pub nodes: Option<Vec<Option<RawAwardNode>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawNotesPageInfo {
    pub has_next_page: Option<bool>,
    pub end_cursor: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RawNoteAuthor {
    pub username: Option<String>,
    pub bot: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawAwardNote {
    pub id: Option<String>,
    pub last_edited_at: Option<String>,
    pub last_edited_by: Option<RawUsername>,
    pub resolved: Option<bool>,
    /// REST note authors carry no bot flag; GraphQL's does.
    pub author: Option<RawNoteAuthor>,
    pub award_emoji: Option<RawAwardEmojiNodes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawAwardNotes {
    pub page_info: Option<RawNotesPageInfo>,
    pub nodes: Vec<Option<RawAwardNote>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawAwardMergeRequest {
    pub award_emoji: Option<RawAwardEmojiNodes>,
    pub notes: Option<RawAwardNotes>,
}

#[derive(Deserialize)]
pub(super) struct RawAwardProject {
    #[serde(rename = "mergeRequest", deserialize_with = "required")]
    pub merge_request: Option<RawAwardMergeRequest>,
}

#[derive(Deserialize)]
pub(super) struct RawAwardEmojiData {
    #[serde(rename = "currentUser")]
    pub current_user: Option<RawUsername>,
    #[serde(deserialize_with = "required")]
    pub project: Option<RawAwardProject>,
}

#[derive(Deserialize)]
pub(super) struct RawAwardEmojiPage {
    pub data: RawAwardEmojiData,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keeps_comments_and_drops_activity_notes() {
        let raw = json!([
            { "id": 1, "body": "assigned to @bilal", "system": true,
              "created_at": "2026-07-01T00:00:00Z" },
            { "id": 2, "body": "Looks good.", "author": { "username": "julius" },
              "created_at": "2026-07-02T00:00:00Z" },
            { "id": 3, "body": "   ", "created_at": "2026-07-03T00:00:00Z" },
        ])
        .to_string();
        let notes = decode_notes_json(&raw).unwrap();
        assert_eq!(notes.comments.len(), 1);
        let comment = &notes.comments[0];
        assert_eq!(comment.id, "2");
        assert_eq!(comment.kind, PullRequestCommentKind::IssueComment);
        assert_eq!(comment.body, "Looks good.");
        assert_eq!(notes.raw_count, 3);
    }

    #[test]
    fn reads_a_line_note_as_a_review_comment_on_its_file() {
        for (position, path) in [
            (
                json!({ "new_path": "src/app.ts", "old_path": "src/old.ts" }),
                "src/app.ts",
            ),
            (
                json!({ "new_path": null, "old_path": "src/old.ts" }),
                "src/old.ts",
            ),
        ] {
            let raw = json!([{
                "id": 7, "type": "DiffNote", "body": "Rename this.",
                "created_at": "2026-07-02T00:00:00Z", "position": position,
            }])
            .to_string();
            let notes = decode_notes_json(&raw).unwrap();
            assert_eq!(
                notes.comments[0].kind,
                PullRequestCommentKind::ReviewComment
            );
            assert_eq!(notes.comments[0].path.as_deref(), Some(path));
        }
    }

    #[test]
    fn falls_back_to_the_creation_timestamp_without_a_commit_date() {
        let raw = json!([{
            "id": "aaa", "created_at": "2026-07-01T00:00:00+08:00",
            "author_name": "Ada Lovelace", "author_email": "ada@example.com",
        }])
        .to_string();
        let commits = decode_commits_json(&raw).unwrap();
        assert_eq!(commits[0].oid, "aaa");
        assert_eq!(commits[0].committed_date, "2026-07-01T00:00:00+08:00");
        let author = &commits[0].authors.as_ref().unwrap()[0];
        assert_eq!(author.login, "Ada Lovelace");
        assert_eq!(author.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(author.avatar_url, None);
    }

    fn patch(entries: Value) -> GitLabMergeRequestPatch {
        decode_merge_request_diffs_json(&entries.to_string()).unwrap()
    }

    #[test]
    fn quotes_literal_backslashes_in_paths() {
        let result = patch(json!([{
            "old_path": r"src\notes.ts", "new_path": r"src\notes.ts",
            "diff": "@@ -1 +1 @@\n-old\n+new",
        }]));
        assert_eq!(
            result.patch,
            [
                r#"diff --git "a/src\\notes.ts" "b/src\\notes.ts""#,
                r#"--- "a/src\\notes.ts""#,
                r#"+++ "b/src\\notes.ts""#,
                "@@ -1 +1 @@",
                "-old",
                "+new",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn preserves_spaces_and_backslashes_in_rename_paths() {
        let result = patch(json!([{
            "old_path": r" old\name.ts ", "new_path": r" new\name.ts ",
            "renamed_file": true, "diff": "",
        }]));
        assert_eq!(
            result.patch,
            [
                r#"diff --git "a/ old\\name.ts " "b/ new\\name.ts ""#,
                "similarity index 100%",
                r#"rename from " old\\name.ts ""#,
                r#"rename to " new\\name.ts ""#,
                r#"--- "a/ old\\name.ts ""#,
                r#"+++ "b/ new\\name.ts ""#,
            ]
            .join("\n")
        );
    }

    #[test]
    fn assembles_a_unified_patch() {
        let result = patch(json!([{
            "old_path": "src/app.ts", "new_path": "src/app.ts",
            "diff": "@@ -1 +1 @@\n-old\n+new\n",
        }]));
        assert_eq!(
            result.patch,
            "diff --git a/src/app.ts b/src/app.ts\n--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1 @@\n-old\n+new\n"
        );
        assert!(!result.truncated);
    }

    #[test]
    fn points_new_and_deleted_files_at_dev_null() {
        let result = patch(json!([
            { "old_path": "src/new.ts", "new_path": "src/new.ts", "new_file": true,
              "b_mode": "100755", "diff": "@@ -0,0 +1 @@\n+hello\n" },
            { "old_path": "src/gone.ts", "new_path": "src/gone.ts", "deleted_file": true,
              "diff": "@@ -1 +0,0 @@\n-bye\n" },
        ]));
        for part in [
            "new file mode 100755",
            "--- /dev/null",
            "deleted file mode 100644",
            "+++ /dev/null",
        ] {
            assert!(result.patch.contains(part), "{part}");
        }
    }

    #[test]
    fn reports_truncation_and_the_file_count() {
        let result = patch(json!([
            { "old_path": "big.bin", "new_path": "big.bin", "diff": "", "too_large": true }
        ]));
        assert!(result.truncated);
        assert!(result.patch.contains("diff --git a/big.bin b/big.bin"));
        assert_eq!(result.withheld_paths, ["big.bin"]);
        let rows: Vec<Value> = (0..3)
            .map(|index| {
                json!({
                    "old_path": format!("src/{index}.ts"),
                    "new_path": format!("src/{index}.ts"),
                    "diff": "@@ -1 +1 @@\n-a\n+b\n",
                })
            })
            .collect();
        let result = patch(json!(rows));
        assert_eq!(result.raw_count, 3);
        assert!(!result.truncated);
        assert!(result.patch.contains("src/2.ts"));
    }
}

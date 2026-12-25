#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 1220–1525: award reactions, repository blobs,
//! source branch and branch reads.

use indexmap::{IndexMap, IndexSet};
use serde::Deserialize;
use serde_json::Value;

use super::git_lab_revert_target::{
    RawAwardEmojiNodes, RawAwardEmojiPage, RawAwardNote, content_by_gitlab_award,
    git_lab_award_name,
};
use super::to_changed_files::{DecodeFailure, decode, entry, required};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::{
    PullRequestReaction, PullRequestReactionContent,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

fn to_reactions(
    nodes: Option<&RawAwardEmojiNodes>,
    viewer: Option<&str>,
) -> Vec<PullRequestReaction> {
    let nodes = nodes.and_then(|n| n.nodes.as_deref()).unwrap_or_default();
    group_awards(
        nodes.iter().flatten().map(|node| {
            (
                node.name.as_deref(),
                node.user.as_ref().and_then(|u| u.username.as_deref()),
            )
        }),
        viewer,
    )
}

/// Awards as `(name, username)`, grouped in the order their content first appears.
fn group_awards<'a>(
    awards: impl Iterator<Item = (Option<&'a str>, Option<&'a str>)>,
    viewer: Option<&str>,
) -> Vec<PullRequestReaction> {
    let normalized_viewer = viewer.map(str::to_lowercase);
    let mut groups: Vec<PullRequestReaction> = Vec::new();
    for (name, user) in awards {
        let Some(content) =
            trimmed(name).and_then(|name| content_by_gitlab_award(&name.to_lowercase()))
        else {
            continue;
        };
        let Some(username) = trimmed(user) else {
            continue;
        };
        let index = match groups.iter().position(|group| group.content == content) {
            Some(index) => index,
            None => {
                groups.push(PullRequestReaction {
                    content,
                    count: 0,
                    actors: Vec::new(),
                    viewer_has_reacted: false,
                });
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        group.count += 1;
        if normalized_viewer.as_deref() == Some(username.to_lowercase().as_str()) {
            group.viewer_has_reacted = true;
        } else {
            group.actors.push(username);
        }
    }
    groups
}

/// Resolving a thread moves lastEditedAt on every note in it; only lastEditedBy marks a text
/// edit, and a resolved note's stamp may be the resolve rather than that edit.
pub(super) fn text_edited_at(
    last_edited_at: Option<&str>,
    last_edited_by: Option<&str>,
    resolved: Option<bool>,
) -> Option<String> {
    let edited_at = trimmed(last_edited_at)?;
    (trimmed(last_edited_by).is_some() && resolved != Some(true)).then_some(edited_at)
}

fn note_id_of(gid: Option<&str>) -> Option<String> {
    let gid = trimmed(gid)?;
    let id = gid.rsplit('/').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabAwardEmojiPage {
    pub reactions: Vec<PullRequestReaction>,
    pub reactions_by_note_id: IndexMap<String, Vec<PullRequestReaction>>,
    pub edited_at_by_note_id: IndexMap<String, String>,
    pub bot_logins: IndexSet<String>,
    pub next_cursor: Option<String>,
}

pub fn decode_award_emoji_json(raw: &str) -> Result<GitLabAwardEmojiPage, DecodeFailure> {
    let data = decode::<RawAwardEmojiPage>(raw)?.data;
    let viewer = trimmed(
        data.current_user
            .as_ref()
            .and_then(|u| u.username.as_deref()),
    );
    let merge_request = data.project.and_then(|p| p.merge_request);
    let mut reactions_by_note_id = IndexMap::new();
    let mut edited_at_by_note_id = IndexMap::new();
    let mut bot_logins = IndexSet::new();
    let (award_emoji, notes) = match merge_request {
        Some(merge_request) => (merge_request.award_emoji, merge_request.notes),
        None => (None, None),
    };
    let (page_info, nodes): (_, Vec<Option<RawAwardNote>>) = match notes {
        Some(notes) => (notes.page_info, notes.nodes),
        None => (None, Vec::new()),
    };
    for node in nodes.into_iter().flatten() {
        let author = node.author.as_ref();
        if let Some(login) = trimmed(author.and_then(|a| a.username.as_deref()))
            && author.and_then(|a| a.bot) == Some(true)
        {
            bot_logins.insert(login);
        }
        let Some(id) = note_id_of(node.id.as_deref()) else {
            continue;
        };
        let reactions = to_reactions(node.award_emoji.as_ref(), viewer.as_deref());
        if !reactions.is_empty() {
            reactions_by_note_id.insert(id.clone(), reactions);
        }
        if let Some(edited_at) = text_edited_at(
            node.last_edited_at.as_deref(),
            node.last_edited_by
                .as_ref()
                .and_then(|u| u.username.as_deref()),
            node.resolved,
        ) {
            edited_at_by_note_id.insert(id, edited_at);
        }
    }
    Ok(GitLabAwardEmojiPage {
        reactions: to_reactions(award_emoji.as_ref(), viewer.as_deref()),
        reactions_by_note_id,
        edited_at_by_note_id,
        bot_logins,
        next_cursor: page_info
            .filter(|p| p.has_next_page == Some(true))
            .and_then(|p| trimmed(p.end_cursor.as_deref())),
    })
}

/// `GitLabAward`: a REST `award_emoji` row.
#[derive(Deserialize)]
pub struct GitLabAward {
    pub id: i64,
    name: Option<String>,
    user: Option<super::git_lab_revert_target::RawUsername>,
}

/// A page of REST `award_emoji`; a row that cannot be read is skipped.
pub fn decode_award_list_json(raw: &str) -> Result<Vec<GitLabAward>, DecodeFailure> {
    decode::<Vec<Value>>(raw).map(|rows| rows.iter().filter_map(entry).collect())
}

pub fn award_reactions(awards: &[GitLabAward], viewer: Option<&str>) -> Vec<PullRequestReaction> {
    group_awards(
        awards.iter().map(|award| {
            (
                award.name.as_deref(),
                award.user.as_ref().and_then(|u| u.username.as_deref()),
            )
        }),
        viewer,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLabOwnAwardId {
    pub id: Option<i64>,
    pub empty: bool,
}

pub fn decode_own_award_id_json(
    raw: &str,
    content: PullRequestReactionContent,
    viewer: &str,
) -> Result<GitLabOwnAwardId, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let name = git_lab_award_name(content);
    let own = rows.iter().filter_map(entry::<GitLabAward>).find(|award| {
        trimmed(award.name.as_deref()).map(|n| n.to_lowercase()) == Some(name.to_string())
            && trimmed(award.user.as_ref().and_then(|u| u.username.as_deref())).as_deref()
                == Some(viewer)
    });
    Ok(GitLabOwnAwardId {
        empty: own.is_none() && rows.is_empty(),
        id: own.map(|award| award.id),
    })
}

pub const REPOSITORY_BLOBS_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $ref: String!, $paths: [String!]!) {
  project(fullPath: $fullPath) {
    repository {
      blobs(ref: $ref, paths: $paths) {
        nodes { path oid }
      }
    }
  }
}"#;

#[derive(Deserialize)]
struct RawBlob {
    path: Option<String>,
    oid: Option<String>,
}

#[derive(Deserialize)]
struct RawBlobs {
    nodes: Option<Vec<Option<RawBlob>>>,
}

#[derive(Deserialize)]
struct RawRepository {
    blobs: Option<RawBlobs>,
}

#[derive(Deserialize)]
struct RawBlobsProject {
    repository: Option<RawRepository>,
}

#[derive(Deserialize)]
struct RawBlobsData {
    #[serde(deserialize_with = "required")]
    project: Option<RawBlobsProject>,
}

#[derive(Deserialize)]
struct RawRepositoryBlobs {
    data: RawBlobsData,
}

/// `None` means unknown, not deleted; preserve viewed marks.
pub fn decode_repository_blobs_json(
    raw: &str,
) -> Result<Option<IndexMap<String, String>>, DecodeFailure> {
    let decoded: RawRepositoryBlobs = decode(raw)?;
    let nodes = decoded
        .data
        .project
        .and_then(|p| p.repository)
        .and_then(|r| r.blobs)
        .and_then(|b| b.nodes);
    Ok(nodes.map(|nodes| {
        nodes
            .into_iter()
            .flatten()
            .filter_map(|node| {
                // Preserve path whitespace so blob-map keys match the caller's exact filenames.
                let path = node.path.filter(|path| !path.is_empty())?;
                Some((path, trimmed(node.oid.as_deref())?))
            })
            .collect()
    }))
}

pub const SOURCE_BRANCH_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      state sourceBranch diffHeadSha
      sourceProject { fullPath }
      userPermissions { removeSourceBranch }
    }
  }
}"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSourceProject {
    full_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSourcePermissions {
    remove_source_branch: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSourceMergeRequest {
    state: String,
    source_branch: String,
    diff_head_sha: Option<String>,
    source_project: Option<RawSourceProject>,
    user_permissions: Option<RawSourcePermissions>,
}

#[derive(Deserialize)]
struct RawSourceBranchProject {
    #[serde(rename = "mergeRequest", deserialize_with = "required")]
    merge_request: Option<RawSourceMergeRequest>,
}

#[derive(Deserialize)]
struct RawSourceBranchData {
    #[serde(deserialize_with = "required")]
    project: Option<RawSourceBranchProject>,
}

#[derive(Deserialize)]
struct RawSourceBranch {
    data: RawSourceBranchData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabSourceBranch {
    pub open: bool,
    pub branch: String,
    pub head_sha: Option<String>,
    /// `None` when the source project is gone or hidden from the viewer, as a deleted fork is.
    pub source_project: Option<String>,
    /// GitLab's own answer: false once the branch is gone, protected, or out of the viewer's reach.
    pub can_delete: bool,
}

pub fn decode_source_branch_json(raw: &str) -> Result<Option<GitLabSourceBranch>, DecodeFailure> {
    let decoded: RawSourceBranch = decode(raw)?;
    let merge_request = decoded.data.project.and_then(|p| p.merge_request);
    Ok(merge_request.map(|mr| GitLabSourceBranch {
        // `locked` is GitLab's transient state while a merge runs, so only these two are settled.
        open: mr.state != "merged" && mr.state != "closed",
        branch: mr.source_branch,
        head_sha: trimmed(mr.diff_head_sha.as_deref()),
        source_project: mr.source_project.map(|p| p.full_path),
        can_delete: mr.user_permissions.and_then(|p| p.remove_source_branch) == Some(true),
    }))
}

#[derive(Deserialize)]
struct RawBranchCommit {
    id: String,
    authored_date: Option<String>,
}

#[derive(Deserialize)]
struct RawBranch {
    default: Option<bool>,
    commit: Option<RawBranchCommit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabBranch {
    pub is_default: bool,
    pub head_sha: Option<String>,
    pub head_authored_date: Option<String>,
}

pub fn decode_branch_json(raw: &str) -> Result<GitLabBranch, DecodeFailure> {
    let branch: RawBranch = decode(raw)?;
    let commit = branch.commit.as_ref();
    Ok(GitLabBranch {
        is_default: branch.default == Some(true),
        head_sha: trimmed(commit.map(|c| c.id.as_str())),
        head_authored_date: trimmed(commit.and_then(|c| c.authored_date.as_deref())),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn page(current_user: &str, awards: Value, notes: Value) -> GitLabAwardEmojiPage {
        let raw = json!({ "data": {
            "currentUser": { "username": current_user },
            "project": { "mergeRequest": {
                "awardEmoji": { "nodes": awards },
                "notes": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": notes,
                },
            } },
        } });
        decode_award_emoji_json(&raw.to_string()).unwrap()
    }

    fn award(name: &str, user: &str) -> Value {
        json!({ "name": name, "user": { "username": user } })
    }

    #[test]
    fn reads_awards_note_awards_and_bot_authors() {
        let result = page(
            "bilal",
            json!([award("thumbsup", "bilal"), award("thumbsup", "julius")]),
            json!([
                { "id": "gid://gitlab/DiffNote/42",
                  "author": { "username": "julius", "bot": false },
                  "awardEmoji": { "nodes": [award("heart", "julius")] } },
                { "id": "gid://gitlab/Note/7",
                  "author": { "username": "project_278964_bot_89f97e2c", "bot": true },
                  "awardEmoji": { "nodes": [award("partyparrot", "bilal")] } },
            ]),
        );
        assert_eq!(
            json!(result.reactions),
            json!([{ "content": "thumbs-up", "count": 2, "actors": ["julius"],
                     "viewerHasReacted": true }])
        );
        assert_eq!(
            json!(result.reactions_by_note_id),
            json!({ "42": [{ "content": "heart", "count": 1, "actors": ["julius"],
                              "viewerHasReacted": false }] })
        );
        assert_eq!(
            result.bot_logins.iter().collect::<Vec<_>>(),
            ["project_278964_bot_89f97e2c"]
        );
        assert_eq!(result.next_cursor, None);
    }

    #[test]
    fn dates_only_a_text_edit_and_matches_the_viewer_without_case() {
        let note = |id: &str, at: &str, by: Value, resolved: bool| json!({ "id": id, "lastEditedAt": at, "lastEditedBy": by, "resolved": resolved });
        let julius = json!({ "username": "julius" });
        let result = page(
            "Bilal",
            json!([award("heart", "bilal"), award("heart", "julius")]),
            json!([
                note(
                    "gid://gitlab/Note/1",
                    "2026-07-02T00:00:00Z",
                    julius.clone(),
                    false
                ),
                note(
                    "gid://gitlab/Note/2",
                    "2026-07-01T00:00:00Z",
                    Value::Null,
                    false
                ),
                note(
                    "gid://gitlab/DiscussionNote/3",
                    "2026-07-03T00:00:00Z",
                    julius,
                    true
                ),
            ]),
        );
        assert_eq!(
            json!(result.edited_at_by_note_id),
            json!({ "1": "2026-07-02T00:00:00Z" })
        );
        assert_eq!(
            json!(result.reactions),
            json!([{ "content": "heart", "count": 2, "actors": ["julius"],
                     "viewerHasReacted": true }])
        );
    }

    #[test]
    fn finds_the_readers_own_award() {
        let raw = json!([
            { "id": 101, "name": "thumbsup", "user": { "username": "julius" } },
            { "id": 102, "name": "thumbsup", "user": { "username": "bilal" } },
        ])
        .to_string();
        assert_eq!(
            decode_own_award_id_json(&raw, PullRequestReactionContent::ThumbsUp, "bilal"),
            Ok(GitLabOwnAwardId {
                id: Some(102),
                empty: false
            })
        );
    }

    fn blobs(data: Value) -> Option<Vec<(String, String)>> {
        decode_repository_blobs_json(&json!({ "data": data }).to_string())
            .unwrap()
            .map(|blobs| blobs.into_iter().collect())
    }

    fn pair(path: &str, oid: &str) -> (String, String) {
        (path.to_string(), oid.to_string())
    }

    #[test]
    fn keys_blobs_by_the_exact_path_and_leaves_out_half_nodes() {
        let project =
            |nodes| json!({ "project": { "repository": { "blobs": { "nodes": nodes } } } });
        assert_eq!(
            blobs(project(json!([
                { "path": "src/a.ts", "oid": null },
                { "path": null, "oid": "bbb222" },
                null,
                { "path": "src/c.ts", "oid": "ccc333" },
            ]))),
            Some(vec![pair("src/c.ts", "ccc333")])
        );
        assert_eq!(
            blobs(project(json!([
                { "path": " leading.ts", "oid": "aaa111" },
                { "path": "trailing.ts ", "oid": "bbb222" },
                { "path": "   ", "oid": "ccc333" },
                { "path": "", "oid": "ddd444" },
            ]))),
            Some(vec![
                pair(" leading.ts", "aaa111"),
                pair("trailing.ts ", "bbb222"),
                pair("   ", "ccc333"),
            ])
        );
        assert_eq!(blobs(json!({ "project": null })), None);
        assert_eq!(blobs(json!({ "project": { "repository": null } })), None);
        assert_eq!(blobs(project(json!([]))), Some(Vec::new()));
    }
}

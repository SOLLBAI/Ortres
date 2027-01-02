#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts`: the shared reads
//! of lines 1–305 and the files patch decoders. The other sections live in the child modules and
//! the sibling `server_git_hub_pull_request_json_*` files.

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_git_hub_pull_request_json/decoding_tests.rs"]
mod decoding_tests;
#[path = "server_git_hub_pull_request_json/rollup_states.rs"]
pub mod rollup_states;
#[path = "server_git_hub_pull_request_json/to_files_patch.rs"]
pub mod to_files_patch;
#[path = "server_git_hub_pull_request_json/to_pull_request_activity_page.rs"]
pub mod to_pull_request_activity_page;
#[path = "server_git_hub_pull_request_json/to_review_thread_comments_page.rs"]
pub mod to_review_thread_comments_page;

use std::fmt;

use ortres_shared::git_patch_path::quote_git_patch_path;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::server_git_hub_pull_request_json_review_events as review_events;
use crate::server_git_hub_pull_request_json_unset_timestamp as unset_timestamp;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReactionContent;
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestMergeQueueEntry, PullRequestOmittedFileStat, PullRequestReaction,
};

/// `MergeQueueEntryFields` as GitHub spells it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeQueueEntryFields {
    pub state: Option<String>,
    pub position: Option<i64>,
}

pub fn to_merge_queue_entry(
    state: Option<&str>,
    position: Option<i64>,
) -> Option<PullRequestMergeQueueEntry> {
    let state = match state? {
        "AWAITING_CHECKS" => "awaiting-checks",
        "LOCKED" => "locked",
        "MERGEABLE" => "mergeable",
        "QUEUED" => "queued",
        "UNMERGEABLE" => "unmergeable",
        _ => return None,
    };
    Some(PullRequestMergeQueueEntry {
        state: state.to_owned(),
        position: u64::try_from(position?).ok()?,
    })
}

pub fn merge_queue_entry(
    is_in_merge_queue: Option<bool>,
    entry: Option<&MergeQueueEntryFields>,
) -> Option<PullRequestMergeQueueEntry> {
    if is_in_merge_queue != Some(true) {
        return None;
    }
    let entry = entry?;
    to_merge_queue_entry(entry.state.as_deref(), entry.position)
}

/// `ActorFields`.
pub use crate::server_git_hub_pull_request_json_unset_timestamp::ActorFields;

/// `PageInfoFields`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfoFields {
    pub has_next_page: Option<bool>,
    pub end_cursor: Option<String>,
}

/// A GraphQL connection as the pull request reads return it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection<T> {
    pub nodes: Option<Vec<Option<T>>>,
    pub page_info: Option<PageInfoFields>,
    pub total_count: Option<i64>,
}

impl<T> Default for Connection<T> {
    fn default() -> Self {
        Self {
            nodes: None,
            page_info: None,
            total_count: None,
        }
    }
}

/// `nodesOf`.
pub fn nodes_of<T>(connection: Option<&Connection<T>>) -> impl Iterator<Item = &T> {
    connection
        .and_then(|connection| connection.nodes.as_deref())
        .unwrap_or_default()
        .iter()
        .flatten()
}

fn next_cursor(page_info: Option<&PageInfoFields>) -> Option<String> {
    let fields = page_info.map(|info| review_events::PageInfoFields {
        has_next_page: info.has_next_page == Some(true),
        end_cursor: info.end_cursor.clone(),
    });
    review_events::next_cursor_of(fields.as_ref())
}

fn connection_cursor<T>(connection: Option<&Connection<T>>) -> Option<String> {
    next_cursor(connection.and_then(|connection| connection.page_info.as_ref()))
}

/// A requested reviewer: a user, a bot, or a team with its name and avatar aliased apart.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestedReviewer {
    #[serde(rename = "__typename")]
    pub typename: Option<String>,
    pub login: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub slug: Option<String>,
    pub combined_slug: Option<String>,
    pub team_name: Option<String>,
    pub team_avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequestNode {
    pub requested_reviewer: Option<RequestedReviewer>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelNode {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

fn contract_actor(actor: unset_timestamp::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: actor.is_bot,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn event_actor(actor: review_events::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: actor.is_bot,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn to_actor(raw: Option<&ActorFields>) -> Option<PullRequestActor> {
    unset_timestamp::to_actor(raw).map(contract_actor)
}

fn to_requested_team(raw: &RequestedReviewer) -> Option<PullRequestActor> {
    raw.combined_slug.as_ref()?;
    review_events::to_requested_team(Some(&review_events::RequestedTeamFields {
        combined_slug: raw.combined_slug.clone(),
        team_name: raw.team_name.clone(),
        team_avatar_url: raw.team_avatar_url.clone(),
    }))
    .map(event_actor)
}

/// `REACTION_CONTENT_BY_GITHUB`.
const REACTION_CONTENT_BY_GITHUB: [(&str, &str); 8] = [
    ("THUMBS_UP", "thumbs-up"),
    ("THUMBS_DOWN", "thumbs-down"),
    ("LAUGH", "laugh"),
    ("HOORAY", "hooray"),
    ("CONFUSED", "confused"),
    ("HEART", "heart"),
    ("ROCKET", "rocket"),
    ("EYES", "eyes"),
];

/// `gitHubReactionContent`, the `GITHUB_REACTION_BY_CONTENT` lookup.
pub fn git_hub_reaction_content(content: PullRequestReactionContent) -> &'static str {
    match content {
        PullRequestReactionContent::ThumbsUp => "THUMBS_UP",
        PullRequestReactionContent::ThumbsDown => "THUMBS_DOWN",
        PullRequestReactionContent::Laugh => "LAUGH",
        PullRequestReactionContent::Hooray => "HOORAY",
        PullRequestReactionContent::Confused => "CONFUSED",
        PullRequestReactionContent::Heart => "HEART",
        PullRequestReactionContent::Rocket => "ROCKET",
        PullRequestReactionContent::Eyes => "EYES",
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Reactor {
    pub login: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionGroup {
    pub content: Option<String>,
    #[serde(default)]
    pub viewer_has_reacted: bool,
    #[serde(default)]
    pub reactors: Connection<Reactor>,
}

/// Keep the viewer in counts, not actors, to avoid duplicating 'You'.
pub fn to_reactions(groups: &[ReactionGroup], viewer: Option<&str>) -> Vec<PullRequestReaction> {
    let normalized_viewer = viewer.map(str::to_lowercase);
    let mut reactions = Vec::new();
    for group in groups {
        let key = js_trim(group.content.as_deref().unwrap_or_default()).to_uppercase();
        let Some((_, content)) = REACTION_CONTENT_BY_GITHUB
            .iter()
            .find(|(github, _)| *github == key)
        else {
            continue;
        };
        let logins: Vec<String> = nodes_of(Some(&group.reactors))
            .filter_map(|node| node.login.as_deref().map(js_trim))
            .filter(|login| !login.is_empty())
            .map(str::to_owned)
            .collect();
        let listed = i64::try_from(logins.len()).unwrap_or(i64::MAX);
        let count = group.reactors.total_count.unwrap_or(0).max(listed);
        if count <= 0 {
            continue;
        }
        let actors = match &normalized_viewer {
            None => logins,
            Some(viewer) => logins
                .into_iter()
                .filter(|login| login.to_lowercase() != *viewer)
                .collect(),
        };
        reactions.push(PullRequestReaction {
            content: (*content).to_owned(),
            count,
            actors,
            viewer_has_reacted: group.viewer_has_reacted,
        });
    }
    reactions
}

/// `RawWorkflowRunsSchema`.
#[derive(Debug, Deserialize)]
struct RawWorkflowRuns {
    workflow_runs: Vec<RawWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct RawWorkflowRun {
    id: u64,
    name: Option<String>,
    html_url: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepositoryResult<T> {
    pub repository: Option<PullRequestResult<T>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestResult<T> {
    pub pull_request: Option<T>,
}

/// The `PullRequestPreview` query's pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewPullRequest {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub is_draft: bool,
    pub created_at: String,
    pub author: Option<ActorFields>,
}

/// `PullRequestPreview` without `projectId` and `repository`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestPreview {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub state: String,
    pub is_draft: bool,
    pub created_at: String,
}

/// `toPullRequestPreview`.
pub fn to_pull_request_preview(
    result: &RepositoryResult<PreviewPullRequest>,
) -> Option<GitHubPullRequestPreview> {
    let pull_request = result.repository.as_ref()?.pull_request.as_ref()?;
    Some(GitHubPullRequestPreview {
        number: pull_request.number,
        title: pull_request.title.clone(),
        url: pull_request.url.clone(),
        author: to_actor(pull_request.author.as_ref()),
        state: unset_timestamp::to_state(Some(&pull_request.state), None),
        is_draft: pull_request.is_draft,
        created_at: pull_request.created_at.clone(),
    })
}

/// Search rejects first > 100 with EXCESSIVE_PAGINATION.
pub const PULL_REQUEST_SEARCH_MAX_ROWS: u32 = 100;

/// `pageRows`.
pub fn page_rows(rows: f64) -> u32 {
    // `max` then `min` keeps the value inside 1..=100.
    rows.trunc()
        .max(1.0)
        .min(f64::from(PULL_REQUEST_SEARCH_MAX_ROWS)) as u32
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeId {
    pub id: String,
}

/// `toPullRequestNodeId`.
pub fn to_pull_request_node_id(result: &RepositoryResult<NodeId>) -> Option<String> {
    Some(
        result
            .repository
            .as_ref()?
            .pull_request
            .as_ref()?
            .id
            .clone(),
    )
}

/// The `PullRequestSubject` query's `node`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectNode {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub id: String,
    pub pull_request: Option<NodeId>,
    pub review_comment_pull_request: Option<NodeId>,
    pub review_pull_request: Option<NodeId>,
    pub thread_pull_request: Option<NodeId>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestSubjectResult {
    pub repository: Option<PullRequestResult<NodeId>>,
    pub node: Option<SubjectNode>,
}

/// `isSubjectOfPullRequest`.
pub fn is_subject_of_pull_request(result: &PullRequestSubjectResult) -> bool {
    let expected = result
        .repository
        .as_ref()
        .and_then(|repository| repository.pull_request.as_ref())
        .map(|pull_request| pull_request.id.as_str());
    let actual = result.node.as_ref().and_then(|node| {
        let owner = match node.typename.as_str() {
            "IssueComment" => &node.pull_request,
            "PullRequestReviewComment" => &node.review_comment_pull_request,
            "PullRequestReview" => &node.review_pull_request,
            "PullRequestReviewThread" => &node.thread_pull_request,
            _ => return Some(node.id.as_str()),
        };
        owner.as_ref().map(|owner| owner.id.as_str())
    });
    expected.is_some() && expected == actual
}

/// `GitHubViewerAccess`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubViewerAccess {
    pub can_write: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_delete_branch: Option<bool>,
    pub can_triage: bool,
    pub can_update: bool,
    pub did_author: bool,
    /// Permitted and update needed; false also covers current branches. Absent if unread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_update_branch: Option<bool>,
    /// Detail-only readiness; omitted by the lightweight action permission read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_merge_now: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeFailure {
    message: String,
}

impl DecodeFailure {
    fn invalid_json(error: serde_json::Error) -> Self {
        Self {
            message: format!("invalid JSON: {error}"),
        }
    }

    fn expected(shape: &str) -> Self {
        Self {
            message: format!("expected {shape}"),
        }
    }
}

impl fmt::Display for DecodeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DecodeFailure {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullRequestFilesPatch {
    pub patch: String,
    pub truncated: bool,
    pub raw_count: usize,
    pub omitted_file_stats: Vec<PullRequestOmittedFileStat>,
}

struct RawPullRequestFile {
    filename: String,
    status: Option<String>,
    previous_filename: Option<String>,
    patch: Option<String>,
    additions: Option<i64>,
    deletions: Option<i64>,
}

fn json_integer(value: &Value) -> Option<i64> {
    let Value::Number(number) = value else {
        return None;
    };
    if let Some(integer) = number.as_i64() {
        return Some(integer);
    }
    if let Some(integer) = number.as_u64() {
        return i64::try_from(integer).ok();
    }
    let float = number.as_f64()?;
    let lower = i64::MIN as f64;
    let upper = -(i64::MIN as f64);
    (float.is_finite() && float.fract() == 0.0 && float >= lower && float < upper)
        .then_some(float as i64)
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn optional_integer(object: &Map<String, Value>, key: &str) -> Result<Option<i64>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => json_integer(value).map(Some).ok_or(()),
    }
}

fn decode_file_entry(entry: &Value) -> Option<RawPullRequestFile> {
    let Value::Object(object) = entry else {
        return None;
    };
    let filename = match object.get("filename") {
        Some(Value::String(filename)) => filename.clone(),
        _ => return None,
    };
    Some(RawPullRequestFile {
        filename,
        status: optional_string(object, "status").ok()?,
        previous_filename: optional_string(object, "previous_filename").ok()?,
        patch: optional_string(object, "patch").ok()?,
        additions: optional_integer(object, "additions").ok()?,
        deletions: optional_integer(object, "deletions").ok()?,
    })
}

fn to_files_patch(entries: &[Value]) -> GitHubPullRequestFilesPatch {
    let mut sections: Vec<String> = Vec::new();
    let mut omitted_file_stats: Vec<PullRequestOmittedFileStat> = Vec::new();
    let mut truncated = false;

    for entry in entries {
        let Some(file) = decode_file_entry(entry) else {
            continue;
        };
        let hunks = file.patch.unwrap_or_default();
        let status = file
            .status
            .as_deref()
            .map(|status| js_trim(status).to_lowercase());
        let additions = file.additions.unwrap_or(0);
        let deletions = file.deletions.unwrap_or(0);
        let changed_lines = i128::from(additions) + i128::from(deletions);

        if hunks.is_empty() && changed_lines > 0 {
            truncated = true;
            omitted_file_stats.push(PullRequestOmittedFileStat {
                path: file.filename.clone(),
                additions,
                deletions,
            });
        }

        let old_path = if status.as_deref() == Some("renamed") {
            file.previous_filename
                .as_deref()
                .filter(|path| !path.is_empty())
                .unwrap_or(&file.filename)
                .to_owned()
        } else {
            file.filename.clone()
        };
        let old_token = quote_git_patch_path(&format!("a/{old_path}"));
        let new_token = quote_git_patch_path(&format!("b/{}", file.filename));
        let mut lines = vec![format!("diff --git {old_token} {new_token}")];

        match status.as_deref() {
            Some("added") => lines.push("new file mode 100644".to_owned()),
            Some("removed") => lines.push("deleted file mode 100644".to_owned()),
            Some("renamed") => {
                let similarity = if !hunks.is_empty() || changed_lines > 0 {
                    0
                } else {
                    100
                };
                lines.push(format!("similarity index {similarity}%"));
                lines.push(format!("rename from {}", quote_git_patch_path(&old_path)));
                lines.push(format!(
                    "rename to {}",
                    quote_git_patch_path(&file.filename)
                ));
            }
            _ => {}
        }

        lines.push(format!(
            "--- {}",
            if status.as_deref() == Some("added") {
                "/dev/null".to_owned()
            } else {
                old_token
            }
        ));
        lines.push(format!(
            "+++ {}",
            if status.as_deref() == Some("removed") {
                "/dev/null".to_owned()
            } else {
                new_token
            }
        ));

        let header = lines.join("\n");
        if hunks.is_empty() {
            sections.push(format!("{header}\n"));
        } else if hunks.ends_with('\n') {
            sections.push(format!("{header}\n{hunks}"));
        } else {
            sections.push(format!("{header}\n{hunks}\n"));
        }
    }

    GitHubPullRequestFilesPatch {
        patch: sections.concat(),
        truncated,
        raw_count: entries.len(),
        omitted_file_stats,
    }
}

fn decode_json(raw: &str) -> Result<Value, DecodeFailure> {
    serde_json::from_str(raw).map_err(DecodeFailure::invalid_json)
}

/// `decodePullRequestFilesJson`.
pub fn decode_pull_request_files_json(
    raw: &str,
) -> Result<GitHubPullRequestFilesPatch, DecodeFailure> {
    let value = decode_json(raw)?;
    let Value::Array(entries) = value else {
        return Err(DecodeFailure::expected("an array"));
    };
    Ok(to_files_patch(&entries))
}

/// `decodeCommitFilesJson`.
pub fn decode_commit_files_json(raw: &str) -> Result<GitHubPullRequestFilesPatch, DecodeFailure> {
    let value = decode_json(raw)?;
    let Value::Object(mut object) = value else {
        return Err(DecodeFailure::expected("an object"));
    };
    let entries = match object.remove("files") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err(DecodeFailure::expected("an array or null for files")),
    };
    Ok(to_files_patch(&entries))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn pull_request_files_preserve_spaces_and_literal_backslashes_in_rename_paths() {
        let raw = serde_json::json!([{
            "previous_filename": r" old\name.ts ",
            "filename": r" new\name.ts ",
            "status": "renamed",
        }])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                r#"diff --git "a/ old\\name.ts " "b/ new\\name.ts ""#,
                "similarity index 100%",
                r#"rename from " old\\name.ts ""#,
                r#"rename to " new\\name.ts ""#,
                r#"--- "a/ old\\name.ts ""#,
                r#"+++ "b/ new\\name.ts ""#,
                "",
            ]
            .join("\n")
        );
        assert!(!result.truncated);
        assert_eq!(result.raw_count, 1);
        assert_eq!(result.omitted_file_stats, Vec::new());
    }

    #[test]
    fn pull_request_files_point_added_left_and_removed_right_at_dev_null() {
        let raw = serde_json::json!([
            {
                "filename": "src/new.ts",
                "status": "added",
                "patch": "@@ -0,0 +1 @@\n+hello",
            },
            {
                "filename": "src/gone.ts",
                "status": "removed",
                "patch": "@@ -1 +0,0 @@\n-bye",
            },
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/new.ts b/src/new.ts",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/src/new.ts",
                "@@ -0,0 +1 @@",
                "+hello",
                "diff --git a/src/gone.ts b/src/gone.ts",
                "deleted file mode 100644",
                "--- a/src/gone.ts",
                "+++ /dev/null",
                "@@ -1 +0,0 @@",
                "-bye",
                "",
            ]
            .join("\n")
        );
        assert!(!result.truncated);
        assert_eq!(result.raw_count, 2);
    }

    #[test]
    fn pull_request_files_name_both_rename_paths_and_count_hunks_against_old_path() {
        let raw = serde_json::json!([{
            "filename": "src/new.ts",
            "status": "renamed",
            "previous_filename": "src/old.ts",
            "patch": "@@ -1 +1 @@\n-old\n+new",
        }])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/old.ts b/src/new.ts",
                "similarity index 0%",
                "rename from src/old.ts",
                "rename to src/new.ts",
                "--- a/src/old.ts",
                "+++ b/src/new.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn pull_request_files_list_hunkless_files_and_report_withheld_stats() {
        let raw = serde_json::json!([
            {
                "filename": "logo.png",
                "status": "modified",
                "additions": 4,
                "deletions": 2,
            },
            {
                "filename": "src/app.ts",
                "status": "modified",
                "additions": 1,
                "deletions": 1,
                "patch": "@@ -1 +1 @@\n-old\n+new",
            },
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert!(result.patch.contains("diff --git a/logo.png b/logo.png"));
        assert!(
            result
                .patch
                .contains("diff --git a/src/app.ts b/src/app.ts")
        );
        assert!(result.truncated);
        assert_eq!(result.raw_count, 2);
        assert_eq!(
            result.omitted_file_stats,
            vec![PullRequestOmittedFileStat {
                path: "logo.png".to_owned(),
                additions: 4,
                deletions: 2,
            }]
        );
    }

    #[test]
    fn pull_request_files_skip_invalid_entries_but_count_them_in_raw_count() {
        let raw = serde_json::json!([
            { "filename": "src/valid.ts", "patch": "@@ -1 +1 @@\n-old\n+new" },
            { "status": "modified" },
            { "filename": "src/bad.ts", "additions": "four" },
            { "filename": "src/also-bad.ts", "status": 4 },
            null,
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/valid.ts b/src/valid.ts",
                "--- a/src/valid.ts",
                "+++ b/src/valid.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new",
                "",
            ]
            .join("\n")
        );
        assert_eq!(result.raw_count, 5);
        assert!(!result.truncated);
    }

    #[test]
    fn pull_request_files_reject_invalid_json_and_non_arrays() {
        assert!(decode_pull_request_files_json("{").is_err());
        assert!(decode_pull_request_files_json("{}").is_err());
    }

    #[test]
    fn commit_files_decode_files_or_empty_for_null_and_missing() {
        let raw = serde_json::json!({
            "files": [{
                "filename": "src/app.ts",
                "status": "added",
                "patch": "@@ -0,0 +1 @@\n+hello",
            }],
            "extra": true,
        })
        .to_string();
        let result = decode_commit_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };
        assert_eq!(
            result.patch,
            [
                "diff --git a/src/app.ts b/src/app.ts",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/src/app.ts",
                "@@ -0,0 +1 @@",
                "+hello",
                "",
            ]
            .join("\n")
        );
        assert_eq!(result.raw_count, 1);

        for raw in ["{}", r#"{"files":null}"#] {
            let result = decode_commit_files_json(raw);
            assert!(result.is_ok());
            let result = match result {
                Ok(result) => result,
                Err(_) => continue,
            };
            assert_eq!(result.patch, "");
            assert_eq!(result.raw_count, 0);
            assert!(!result.truncated);
            assert_eq!(result.omitted_file_stats, Vec::new());
        }
    }

    #[test]
    fn commit_files_reject_invalid_json_and_shapes() {
        assert!(decode_commit_files_json("{").is_err());
        assert!(decode_commit_files_json("[]").is_err());
        assert!(decode_commit_files_json(r#"{"files":{}}"#).is_err());
    }

    #[test]
    fn page_rows_stays_between_one_and_the_search_maximum() {
        assert_eq!(page_rows(0.0), 1);
        assert_eq!(page_rows(2.9), 2);
        assert_eq!(page_rows(500.0), PULL_REQUEST_SEARCH_MAX_ROWS);
    }

    #[test]
    fn subject_belongs_only_to_the_pull_request_that_owns_it() {
        let check = |node: serde_json::Value| {
            let result = serde_json::from_value(serde_json::json!({
                "repository": { "pullRequest": { "id": "PR_1" } },
                "node": node,
            }));
            result.is_ok_and(|result| is_subject_of_pull_request(&result))
        };
        assert!(check(
            serde_json::json!({ "__typename": "PullRequest", "id": "PR_1" })
        ));
        assert!(check(serde_json::json!({
            "__typename": "PullRequestReview", "id": "R_1", "reviewPullRequest": { "id": "PR_1" },
        })));
        assert!(!check(serde_json::json!({
            "__typename": "IssueComment", "id": "IC_1", "pullRequest": null,
        })));
        assert!(!check(serde_json::Value::Null));
    }
}

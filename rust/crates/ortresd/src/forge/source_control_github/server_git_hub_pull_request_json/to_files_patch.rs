#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 1851–2012.
//! `toFilesPatch` itself lives in the parent module with the other files patch decoders.

use serde::{Deserialize, Serialize};

use super::{
    Connection, DecodeFailure, RepositoryResult, connection_cursor, decode_json, nodes_of,
    unset_timestamp,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestStack, ProviderChangeRequestStackLayer,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitHubFileViewed {
    pub path: String,
    pub state: String,
}

/// `GitHubPullRequestFilesViewedPage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullRequestFilesViewedPage {
    pub files: Vec<GitHubFileViewed>,
    pub next_cursor: Option<String>,
}

/// `toFileViewedState`.
fn to_file_viewed_state(raw: &str) -> &'static str {
    match ortres_shared::js_text::js_trim(raw).to_uppercase().as_str() {
        "VIEWED" => "viewed",
        "DISMISSED" => "dismissed",
        _ => "unviewed",
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewedFileNode {
    pub path: String,
    pub viewer_viewed_state: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FilesPullRequest<T> {
    pub files: Option<Connection<T>>,
}

/// `toPullRequestFilesViewedPage`.
pub fn to_pull_request_files_viewed_page(
    result: &RepositoryResult<FilesPullRequest<ViewedFileNode>>,
) -> GitHubPullRequestFilesViewedPage {
    let files = result
        .repository
        .as_ref()
        .and_then(|repository| repository.pull_request.as_ref())
        .and_then(|pull_request| pull_request.files.as_ref());
    GitHubPullRequestFilesViewedPage {
        files: nodes_of(files)
            .filter(|node| !node.path.is_empty())
            .map(|node| GitHubFileViewed {
                path: node.path.clone(),
                state: to_file_viewed_state(&node.viewer_viewed_state).to_owned(),
            })
            .collect(),
        next_cursor: connection_cursor(files),
    }
}

/// `GitHubPullRequestFileStat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubPullRequestFileStat {
    pub path: String,
    pub additions: i64,
    pub deletions: i64,
}

/// `GitHubPullRequestFileStatsPage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullRequestFileStatsPage {
    pub files: Vec<GitHubPullRequestFileStat>,
    pub next_cursor: Option<String>,
}

/// `toPullRequestFileStatsPage`.
pub fn to_pull_request_file_stats_page(
    result: &RepositoryResult<FilesPullRequest<GitHubPullRequestFileStat>>,
) -> GitHubPullRequestFileStatsPage {
    let files = result
        .repository
        .as_ref()
        .and_then(|repository| repository.pull_request.as_ref())
        .and_then(|pull_request| pull_request.files.as_ref());
    GitHubPullRequestFileStatsPage {
        files: nodes_of(files)
            .filter(|file| !file.path.is_empty())
            .cloned()
            .collect(),
        next_cursor: connection_cursor(files),
    }
}

#[derive(Debug, Deserialize)]
struct RawStackHead {
    #[serde(rename = "ref")]
    name: String,
    sha: Option<String>,
}

/// `RawStackPullRequestSchema`.
#[derive(Debug, Deserialize)]
struct RawStackPullRequest {
    title: Option<String>,
    draft: Option<bool>,
    number: i64,
    head: RawStackHead,
    state: Option<String>,
    merged_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawStackId {
    Int(i64),
    Text(String),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawStackBase {
    Name(String),
    Ref {
        #[serde(rename = "ref")]
        name: String,
    },
}

/// `RawStackSchema`.
#[derive(Debug, Deserialize)]
struct RawStack {
    id: Option<RawStackId>,
    number: i64,
    node_id: Option<String>,
    url: String,
    html_url: Option<String>,
    base: RawStackBase,
    pull_requests: Vec<RawStackPullRequest>,
}

/// `decodeStacks`.
fn decode_stacks(raw: &str) -> Result<Vec<RawStack>, DecodeFailure> {
    serde_json::from_value(decode_json(raw)?).map_err(DecodeFailure::invalid_json)
}

/// `GitHubPullRequestStackLayer`.
pub type GitHubPullRequestStackLayer = ProviderChangeRequestStackLayer;
/// `GitHubPullRequestStack`.
pub type GitHubPullRequestStack = ProviderChangeRequestStack;

/// `decodePullRequestStacksJson`.
pub fn decode_pull_request_stacks_json(
    raw: &str,
) -> Result<Option<GitHubPullRequestStack>, DecodeFailure> {
    let Some(stack) = decode_stacks(raw)?.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(GitHubPullRequestStack {
        id: match stack.id {
            Some(RawStackId::Int(id)) => id.to_string(),
            Some(RawStackId::Text(id)) => id,
            None => trimmed(stack.node_id.as_deref()).unwrap_or_else(|| stack.number.to_string()),
        },
        number: stack.number,
        url: trimmed(stack.html_url.as_deref()).unwrap_or(stack.url),
        base: match stack.base {
            RawStackBase::Name(name) | RawStackBase::Ref { name } => name,
        },
        layers: stack
            .pull_requests
            .into_iter()
            .map(|pull_request| GitHubPullRequestStackLayer {
                title: pull_request.title,
                is_draft: pull_request.draft,
                head_sha: pull_request.head.sha,
                number: pull_request.number,
                head_branch: pull_request.head.name,
                state: unset_timestamp::to_state(
                    pull_request.state.as_deref(),
                    pull_request.merged_at.as_deref(),
                ),
            })
            .collect(),
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn treats_an_unknown_viewed_state_as_unread() {
        let result = serde_json::from_value(json!({ "repository": { "pullRequest": { "files": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [{ "path": "src/a.ts", "viewerViewedState": "SOMETHING_NEW" }],
        } } } }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(to_pull_request_files_viewed_page(&result)).unwrap(),
            json!({ "files": [{ "path": "src/a.ts", "state": "unviewed" }], "nextCursor": null })
        );
    }

    #[test]
    fn reads_the_first_stack_with_merged_at_outranking_state() {
        let raw = json!([{
            "id": 42,
            "number": 3,
            "node_id": "STK_kwDO",
            "url": "https://api.github.com/repos/acme/web/stacks/3",
            "base": { "ref": "main", "sha": "abc" },
            "open": true,
            "created_at": "2026-09-01T00:00:00Z",
            "pull_requests": [
                { "number": 10, "head": { "ref": "feat/one" }, "state": "closed",
                  "merged_at": "2026-09-02T00:00:00Z" },
                { "number": 11, "head": { "ref": "feat/two" }, "state": "open", "merged_at": null },
                { "number": 12, "head": { "ref": "feat/three" }, "state": "closed",
                  "merged_at": null },
            ],
        }])
        .to_string();
        let stack = decode_pull_request_stacks_json(&raw).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(stack).unwrap(),
            json!({
                "id": "42",
                "number": 3,
                "url": "https://api.github.com/repos/acme/web/stacks/3",
                "base": "main",
                "layers": [
                    { "number": 10, "headBranch": "feat/one", "state": "merged" },
                    { "number": 11, "headBranch": "feat/two", "state": "open" },
                    { "number": 12, "headBranch": "feat/three", "state": "closed" },
                ],
            })
        );
        assert_eq!(decode_pull_request_stacks_json("[]").unwrap(), None);
    }
}

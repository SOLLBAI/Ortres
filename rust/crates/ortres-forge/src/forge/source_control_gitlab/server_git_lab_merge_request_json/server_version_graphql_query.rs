#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 1867–2205: server version, mutation errors, line
//! counts and the label and maintainer-edit permissions.

use indexmap::IndexMap;
use serde::Deserialize;

use super::merge_messages_graphql_query::safe_integer;
use super::to_changed_files::{DecodeFailure, decode, required};
use super::{GitLabLabel, RawLabelRef, to_labels};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim;

pub const SERVER_VERSION_GRAPHQL_QUERY: &str = "{ metadata { version } }";

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Deserialize)]
struct RawVersion {
    version: Option<String>,
}

#[derive(Deserialize)]
struct RawVersionData {
    metadata: Option<RawVersion>,
}

/// Whether the GraphQL merge request list takes every filter the REST list does: `search` came
/// last, in 17.9. An instance that hides its version keeps REST.
pub fn decode_graphql_list_support_json(raw: &str) -> Result<bool, DecodeFailure> {
    let decoded: Data<RawVersionData> = decode(raw)?;
    let version = decoded.data.metadata.and_then(|m| m.version);
    let version = js_trim(version.as_deref().unwrap_or(""));
    let digits = |text: &str| -> String { text.chars().take_while(char::is_ascii_digit).collect() };
    let major_text = digits(version);
    let Some(rest) = version[major_text.len()..].strip_prefix('.') else {
        return Ok(false);
    };
    let (Ok(major), Ok(minor)) = (major_text.parse::<f64>(), digits(rest).parse::<f64>()) else {
        return Ok(false);
    };
    Ok(major > 17.0 || (major == 17.0 && minor >= 9.0))
}

#[derive(Deserialize)]
struct RawMutationPayload {
    errors: Option<Vec<String>>,
}

/// GitLab answers a refused mutation with HTTP 200 and the reasons in each payload's `errors`.
pub fn decode_mutation_errors_json(raw: &str) -> Result<Vec<String>, DecodeFailure> {
    let decoded: Data<IndexMap<String, Option<RawMutationPayload>>> = decode(raw)?;
    Ok(decoded
        .data
        .into_values()
        .flatten()
        .flat_map(|payload| payload.errors.unwrap_or_default())
        .collect())
}

/// Line counts for merge requests of one project. The REST listing carries no line counts, and
/// reading each diff to count them would cost a request per row, so GraphQL's per-merge-request
/// summary is asked for in one read instead.
pub const MERGE_REQUEST_STATS_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iids: [String!]) {
  project(fullPath: $fullPath) {
    mergeRequests(iids: $iids, first: 100) {
      nodes { iid diffStatsSummary { additions deletions } }
    }
  }
}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct GitLabLineCounts {
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStatsNode {
    iid: String,
    #[serde(deserialize_with = "required")]
    diff_stats_summary: Option<GitLabLineCounts>,
}

#[derive(Deserialize)]
struct RawStatsNodes {
    nodes: Vec<Option<RawStatsNode>>,
}

#[derive(Deserialize)]
struct RawStatsProject {
    #[serde(rename = "mergeRequests", deserialize_with = "required")]
    merge_requests: Option<RawStatsNodes>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "P: Deserialize<'de>"))]
struct ProjectData<P> {
    #[serde(deserialize_with = "required")]
    project: Option<P>,
}

/// The counts by merge request number. A merge request GitLab returned no summary for is left
/// out rather than counted as zero, so its row keeps whatever it already showed.
pub fn decode_merge_request_stats_json(
    raw: &str,
) -> Result<IndexMap<i64, GitLabLineCounts>, DecodeFailure> {
    let decoded: Data<ProjectData<RawStatsProject>> = decode(raw)?;
    let nodes = decoded
        .data
        .project
        .and_then(|p| p.merge_requests)
        .map(|m| m.nodes)
        .unwrap_or_default();
    Ok(nodes
        .into_iter()
        .flatten()
        .filter_map(|node| {
            let iid = safe_integer(&node.iid).filter(|iid| *iid > 0)?;
            Some((iid, node.diff_stats_summary?))
        })
        .collect())
}

/// GitLab lets whoever may change a merge request's metadata set its labels. The labels ride along
/// because GET /merge_requests/:iid ignores `with_labels_details` and so carries no colours.
pub const LABEL_PERMISSION_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      userPermissions { adminMergeRequest }
      labels(first: 100) { nodes { title color description } }
    }
  }
}"#;

#[derive(Deserialize)]
struct RawPermissionLabel {
    title: String,
    color: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
struct RawPermissionLabels {
    nodes: Option<Vec<Option<RawPermissionLabel>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAdmin {
    admin_merge_request: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLabelMergeRequest {
    user_permissions: RawAdmin,
    labels: Option<RawPermissionLabels>,
}

#[derive(Deserialize)]
struct MergeRequestProject<M> {
    #[serde(
        rename = "mergeRequest",
        deserialize_with = "required",
        bound(deserialize = "M: Deserialize<'de>")
    )]
    merge_request: Option<M>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabLabelPermission {
    pub viewer_can_edit_labels: bool,
    pub labels: Option<Vec<GitLabLabel>>,
}

pub fn decode_label_permission_json(raw: &str) -> Result<GitLabLabelPermission, DecodeFailure> {
    let decoded: Data<ProjectData<MergeRequestProject<RawLabelMergeRequest>>> = decode(raw)?;
    let mr = decoded.data.project.and_then(|p| p.merge_request);
    let viewer_can_edit_labels = mr
        .as_ref()
        .is_some_and(|mr| mr.user_permissions.admin_merge_request);
    let labels = mr.and_then(|mr| mr.labels).map(|labels| {
        let refs: Vec<RawLabelRef> = labels
            .nodes
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(|label| RawLabelRef::Detail {
                name: label.title,
                color: Some(label.color),
                description: Some(label.description),
            })
            .collect();
        to_labels(Some(&refs))
    });
    Ok(GitLabLabelPermission {
        viewer_can_edit_labels,
        labels,
    })
}

/// GitLab lets whoever can push to a fork's branch allow maintainer pushes, but once allowed the
/// target's maintainers can push too, so only the author may change it, as on GitHub. GitLab
/// drops the setting unless the source branch is unprotected and neither project is private
/// (`MergeRequest#collaborative_push_possible?`).
pub const MAINTAINER_EDITS_PERMISSION_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  currentUser { username }
  project(fullPath: $fullPath) {
    visibility
    mergeRequest(iid: $iid) {
      author { username }
      userPermissions { pushToSourceBranch }
      sourceBranchProtected
      sourceProject { visibility }
    }
  }
}"#;

#[derive(Deserialize)]
struct RawUsername {
    username: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPush {
    push_to_source_branch: bool,
}

#[derive(Deserialize)]
struct RawVisibility {
    #[serde(deserialize_with = "required")]
    visibility: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEditsMergeRequest {
    #[serde(deserialize_with = "required")]
    author: Option<RawUsername>,
    user_permissions: RawPush,
    source_branch_protected: bool,
    #[serde(deserialize_with = "required")]
    source_project: Option<RawVisibility>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEditsProject {
    #[serde(deserialize_with = "required")]
    visibility: Option<String>,
    #[serde(deserialize_with = "required")]
    merge_request: Option<RawEditsMergeRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEditsData {
    #[serde(deserialize_with = "required")]
    current_user: Option<RawUsername>,
    #[serde(deserialize_with = "required")]
    project: Option<RawEditsProject>,
}

pub fn decode_maintainer_edits_permission_json(raw: &str) -> Result<bool, DecodeFailure> {
    let data = decode::<Data<RawEditsData>>(raw)?.data;
    let is_public_or_internal =
        |visibility: Option<&str>| matches!(visibility, Some("public" | "internal"));
    let (Some(user), Some(project)) = (data.current_user, data.project) else {
        return Ok(false);
    };
    let Some(mr) = project.merge_request else {
        return Ok(false);
    };
    Ok(mr.author.is_some_and(|a| a.username == user.username)
        && mr.user_permissions.push_to_source_branch
        && !mr.source_branch_protected
        && is_public_or_internal(project.visibility.as_deref())
        && is_public_or_internal(mr.source_project.and_then(|p| p.visibility).as_deref()))
}

/// Per-file line counts for one merge request, which the code/tests/generated breakdown sorts.
pub const MERGE_REQUEST_FILE_STATS_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      diffStatsSummary { fileCount }
      diffStats { path additions deletions }
    }
  }
}"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFileCount {
    file_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitLabFileStat {
    pub path: String,
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFileStatsMergeRequest {
    #[serde(deserialize_with = "required")]
    diff_stats_summary: Option<RawFileCount>,
    #[serde(deserialize_with = "required")]
    diff_stats: Option<Vec<GitLabFileStat>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabFileStats {
    pub files: Vec<GitLabFileStat>,
    pub truncated: bool,
}

/// GitLab stops listing files past its diff limits while the summary still counts them all, so a
/// shorter list is reported as truncated rather than as a breakdown that misses lines.
pub fn decode_merge_request_file_stats_json(raw: &str) -> Result<GitLabFileStats, DecodeFailure> {
    let decoded: Data<ProjectData<MergeRequestProject<RawFileStatsMergeRequest>>> = decode(raw)?;
    let mr = decoded.data.project.and_then(|p| p.merge_request);
    let file_count = mr
        .as_ref()
        .and_then(|mr| mr.diff_stats_summary.as_ref())
        .map(|summary| summary.file_count);
    let files = mr.and_then(|mr| mr.diff_stats).unwrap_or_default();
    let truncated = file_count.is_none_or(|count| (files.len() as i64) < count);
    Ok(GitLabFileStats { files, truncated })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_the_counts_by_merge_request_number() {
        let raw = json!({ "data": { "project": { "mergeRequests": { "nodes": [
            { "iid": "7", "diffStatsSummary": { "additions": 12, "deletions": 3 } },
            { "iid": "8", "diffStatsSummary": null },
        ] } } } });
        let stats = decode_merge_request_stats_json(&raw.to_string()).unwrap();
        let counts = GitLabLineCounts {
            additions: 12,
            deletions: 3,
        };
        assert_eq!(stats.into_iter().collect::<Vec<_>>(), [(7, counts)]);
        let hidden = json!({ "data": { "project": null } }).to_string();
        assert!(decode_merge_request_stats_json(&hidden).unwrap().is_empty());
    }

    #[test]
    fn reports_a_short_file_list_as_truncated() {
        let read = |file_count: i64| {
            let raw = json!({ "data": { "project": { "mergeRequest": {
                "diffStatsSummary": { "fileCount": file_count },
                "diffStats": [{ "path": "src/a.ts", "additions": 2, "deletions": 1 }],
            } } } });
            decode_merge_request_file_stats_json(&raw.to_string()).unwrap()
        };
        let file = GitLabFileStat {
            path: "src/a.ts".into(),
            additions: 2,
            deletions: 1,
        };
        assert_eq!(
            read(1),
            GitLabFileStats {
                files: vec![file],
                truncated: false
            }
        );
        assert!(read(2).truncated);
    }

    #[test]
    fn reads_the_version_that_supports_the_graphql_list() {
        for (version, supported) in [
            (Some("17.8.4"), false),
            (Some("17.9.0"), true),
            (Some("19.6.0-pre"), true),
            (None, false),
        ] {
            let raw = json!({ "data": { "metadata": { "version": version } } }).to_string();
            assert_eq!(decode_graphql_list_support_json(&raw), Ok(supported));
        }
    }
}

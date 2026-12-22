#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 1526–1866: merge messages, list states and the
//! GraphQL merge request list.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::to_changed_files::{DecodeFailure, decode, entry, required, to_pipeline_status};
use super::{
    GitLabMergeRequestListItem, RawLabelRef, RawUser, to_actor, to_labels, to_mergeability,
    to_state,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_actor::PullRequestCheckStatus;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::PullRequestChecksState;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_label::PullRequestReviewDecision;
use crate::server_pull_request_utils::trim_optional_string as trimmed;

pub const MERGE_MESSAGES_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) { title squashOnMerge defaultMergeCommitMessage defaultSquashCommitMessage }
  }
}"#;

/// `Schema.optionalKey(Schema.Never)`: the key must not be there.
fn never<'de, D: Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("unexpected `errors`"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMessagesMergeRequest {
    title: Option<String>,
    squash_on_merge: Option<bool>,
    default_merge_commit_message: Option<String>,
    default_squash_commit_message: Option<String>,
}

#[derive(Deserialize)]
struct RawMessagesProject {
    #[serde(rename = "mergeRequest", deserialize_with = "required")]
    merge_request: Option<RawMessagesMergeRequest>,
}

#[derive(Deserialize)]
struct RawMessagesData {
    #[serde(deserialize_with = "required")]
    project: Option<RawMessagesProject>,
}

#[derive(Deserialize)]
struct RawMergeMessages {
    // A field that errored reads as null, which must not pass for an absent template.
    #[serde(default, rename = "errors", deserialize_with = "never")]
    _errors: (),
    data: RawMessagesData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeMessages {
    pub title: Option<String>,
    pub merge: Option<String>,
    pub squash: Option<String>,
    /// GitLab squashes when the project always does or the merge request asks to.
    pub squash_on_merge: bool,
}

/// The messages GitLab would write from the project's merge and squash templates.
pub fn decode_merge_messages_json(raw: &str) -> Result<GitLabMergeMessages, DecodeFailure> {
    let decoded: RawMergeMessages = decode(raw)?;
    let mr = decoded.data.project.and_then(|p| p.merge_request);
    let squash_on_merge = mr.as_ref().and_then(|m| m.squash_on_merge) == Some(true);
    let (title, merge, squash) = match mr {
        Some(mr) => (
            mr.title,
            mr.default_merge_commit_message,
            mr.default_squash_commit_message,
        ),
        None => (None, None, None),
    };
    Ok(GitLabMergeMessages {
        title,
        merge,
        squash,
        squash_on_merge,
    })
}

/// What a listed merge request needs beyond REST: its approval, reviewer and pipeline state.
macro_rules! list_state_graphql_fields {
    () => {
        r#"iid approved approvedBy(first: 1) { nodes { username } }
  reviewers(first: 20) { nodes { username mergeRequestInteraction { reviewState } } }
  headPipeline { status }"#
    };
}

pub const LIST_STATES_GRAPHQL_QUERY: &str = concat!(
    r#"query($fullPath: ID!, $iids: [String!]) {
  metadata { enterprise }
  project(fullPath: $fullPath) {
    mergeRequests(iids: $iids, first: 100) {
      nodes { "#,
    list_state_graphql_fields!(),
    r#" }
    }
  }
}"#
);

#[derive(Deserialize)]
struct RawMetadata {
    enterprise: Option<bool>,
}

#[derive(Deserialize)]
struct RawApprovedBy {
    nodes: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInteraction {
    review_state: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListReviewer {
    username: Option<String>,
    merge_request_interaction: Option<RawInteraction>,
}

#[derive(Deserialize)]
struct RawListReviewers {
    nodes: Option<Vec<Option<RawListReviewer>>>,
}

#[derive(Deserialize)]
struct RawPipelineState {
    status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListStateNode {
    iid: String,
    approved: Option<bool>,
    approved_by: Option<RawApprovedBy>,
    reviewers: Option<RawListReviewers>,
    head_pipeline: Option<RawPipelineState>,
}

#[derive(Deserialize)]
struct RawListStatesNodes {
    nodes: Vec<Option<RawListStateNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListStatesProject {
    merge_requests: Option<RawListStatesNodes>,
}

#[derive(Deserialize)]
struct RawListStatesData {
    metadata: Option<RawMetadata>,
    #[serde(deserialize_with = "required")]
    project: Option<RawListStatesProject>,
}

#[derive(Deserialize)]
struct RawListStates {
    data: RawListStatesData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLabMergeRequestListState {
    /// Outer `None` when the approval state can't be judged.
    pub review_decision: Option<Option<PullRequestReviewDecision>>,
    pub checks_state: Option<PullRequestChecksState>,
}

fn to_checks_state(pipeline_status: Option<&str>) -> Option<PullRequestChecksState> {
    match to_pipeline_status(Some(pipeline_status?)) {
        PullRequestCheckStatus::Success => Some(PullRequestChecksState::Passing),
        PullRequestCheckStatus::Failure | PullRequestCheckStatus::Cancelled => {
            Some(PullRequestChecksState::Failing)
        }
        PullRequestCheckStatus::Pending => Some(PullRequestChecksState::Pending),
        _ => None,
    }
}

/// Only Enterprise Edition holds `approved` to the project's approval rules, so an unapproved
/// merge request there still needs review even when someone, such as a bot, approved it.
/// Community Edition reports `approved` once anyone approves and requires no review.
/// A reviewer asking for changes outranks both, as it does on GitHub.
fn to_list_state(node: &RawListStateNode, enterprise: Option<bool>) -> GitLabMergeRequestListState {
    let checks_state = to_checks_state(
        node.head_pipeline
            .as_ref()
            .and_then(|p| p.status.as_deref()),
    );
    let state = |review_decision| GitLabMergeRequestListState {
        review_decision,
        checks_state,
    };
    let changes_requested = node
        .reviewers
        .as_ref()
        .and_then(|r| r.nodes.as_ref())
        .is_some_and(|nodes| {
            nodes.iter().flatten().any(|reviewer| {
                reviewer
                    .merge_request_interaction
                    .as_ref()
                    .and_then(|i| i.review_state.as_deref())
                    == Some("REQUESTED_CHANGES")
            })
        });
    if changes_requested {
        return state(Some(Some(PullRequestReviewDecision::ChangesRequested)));
    }
    let approvals = node
        .approved_by
        .as_ref()
        .and_then(|a| a.nodes.as_ref())
        .map(Vec::len);
    let (Some(approved), Some(approvals)) = (node.approved, approvals) else {
        return state(None);
    };
    if !approved && approvals == 0 && enterprise.is_none() {
        return state(None);
    }
    state(Some(
        if !approved && (enterprise == Some(true) || approvals > 0) {
            Some(PullRequestReviewDecision::ReviewRequired)
        } else if approvals > 0 {
            Some(PullRequestReviewDecision::Approved)
        } else {
            None
        },
    ))
}

/// `Number(iid)` when it is a safe integer.
pub(super) fn safe_integer(text: &str) -> Option<i64> {
    let text = crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim(text);
    if text.is_empty() {
        return Some(0);
    }
    let number: f64 = text.parse().ok()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

pub fn decode_list_states_json(
    raw: &str,
) -> Result<IndexMap<i64, GitLabMergeRequestListState>, DecodeFailure> {
    let data = decode::<RawListStates>(raw)?.data;
    let enterprise = data.metadata.and_then(|m| m.enterprise);
    let nodes = data
        .project
        .and_then(|p| p.merge_requests)
        .map(|m| m.nodes)
        .unwrap_or_default();
    Ok(nodes
        .iter()
        .flatten()
        .filter_map(|node| Some((safe_integer(&node.iid)?, to_list_state(node, enterprise))))
        .collect())
}

/// The fields a listed merge request needs, so one GraphQL read stands in for REST and states.
pub const LIST_ITEM_GRAPHQL_FIELDS: &str = concat!(
    list_state_graphql_fields!(),
    r#"
  title webUrl state draft createdAt updatedAt mergedAt sourceBranch targetBranch
  conflicts mergeStatusEnum author { username name avatarUrl }
  assignees(first: 10) { nodes { username name avatarUrl } } labels(first: 100) { nodes { title color description } }"#
);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphqlUser {
    username: Option<String>,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct RawGraphqlLabel {
    title: String,
    color: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
struct RawGraphqlLabels {
    nodes: Option<Vec<Option<RawGraphqlLabel>>>,
}

#[derive(Deserialize)]
struct RawGraphqlAssignees {
    nodes: Option<Vec<Option<RawGraphqlUser>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphqlListNode {
    #[serde(flatten)]
    state_fields: RawListStateNode,
    title: String,
    web_url: String,
    state: Option<String>,
    draft: Option<bool>,
    created_at: String,
    updated_at: String,
    merged_at: Option<String>,
    source_branch: String,
    target_branch: String,
    conflicts: Option<bool>,
    merge_status_enum: Option<String>,
    author: Option<RawGraphqlUser>,
    assignees: Option<RawGraphqlAssignees>,
    labels: Option<RawGraphqlLabels>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphqlPageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphqlMergeRequests {
    page_info: RawGraphqlPageInfo,
    nodes: Vec<Value>,
}

// GitLab answers `project: null` for a project the reader cannot see, which REST reports as an error.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphqlProject {
    merge_requests: RawGraphqlMergeRequests,
}

#[derive(Deserialize)]
struct RawGraphqlListData {
    metadata: Option<RawMetadata>,
    project: RawGraphqlProject,
}

#[derive(Deserialize)]
struct RawGraphqlList {
    data: RawGraphqlListData,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabMergeRequestGraphqlPage {
    pub items: Vec<GitLabMergeRequestListItem>,
    pub states: IndexMap<i64, GitLabMergeRequestListState>,
    /// Count before decoding, so a page of rows that fail to decode still moves on.
    pub raw_count: usize,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

pub fn decode_merge_request_graphql_list_json(
    raw: &str,
) -> Result<GitLabMergeRequestGraphqlPage, DecodeFailure> {
    let data = decode::<RawGraphqlList>(raw)?.data;
    let page = data.project.merge_requests;
    let enterprise = data.metadata.and_then(|m| m.enterprise);
    let mut items = Vec::new();
    let mut states = IndexMap::new();
    for node in page.nodes.iter().filter_map(entry::<RawGraphqlListNode>) {
        let Some(number) = safe_integer(&node.state_fields.iid) else {
            continue;
        };
        // GraphQL gives an uploaded avatar as a path on the instance; REST gives a full URL.
        let actor_of = |user: &RawGraphqlUser| {
            let avatar_url = trimmed(user.avatar_url.as_deref()).and_then(|avatar| {
                reqwest::Url::parse(&node.web_url)
                    .and_then(|base| base.join(&avatar))
                    .ok()
                    .map(String::from)
            });
            to_actor(Some(&RawUser {
                id: None,
                username: user.username.clone().unwrap_or_default(),
                name: Some(user.name.clone()),
                avatar_url: Some(avatar_url),
            }))
        };
        let labels: Vec<RawLabelRef> = node
            .labels
            .as_ref()
            .and_then(|l| l.nodes.as_ref())
            .into_iter()
            .flatten()
            .flatten()
            .map(|label| RawLabelRef::Detail {
                name: label.title.clone(),
                color: Some(label.color.clone()),
                description: Some(label.description.clone()),
            })
            .collect();
        items.push(GitLabMergeRequestListItem {
            number,
            title: node.title.clone(),
            url: node.web_url.clone(),
            author: node.author.as_ref().and_then(actor_of),
            head_branch: node.source_branch.clone(),
            base_branch: node.target_branch.clone(),
            state: to_state(node.state.as_deref(), node.merged_at.as_deref()),
            is_draft: node.draft.unwrap_or(false),
            mergeability: to_mergeability(
                node.conflicts == Some(true),
                node.merge_status_enum.as_deref(),
            ),
            rebase_required: None,
            additions: 0,
            deletions: 0,
            created_at: node.created_at.clone(),
            updated_at: node.updated_at.clone(),
            review_request_logins: node
                .state_fields
                .reviewers
                .as_ref()
                .and_then(|r| r.nodes.as_ref())
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|reviewer| trimmed(reviewer.username.as_deref()))
                .collect(),
            assignees: node.assignees.as_ref().map(|assignees| {
                assignees
                    .nodes
                    .iter()
                    .flatten()
                    .flatten()
                    .filter_map(actor_of)
                    .collect()
            }),
            labels: to_labels(Some(&labels)),
        });
        states.insert(number, to_list_state(&node.state_fields, enterprise));
    }
    Ok(GitLabMergeRequestGraphqlPage {
        items,
        states,
        raw_count: page.nodes.len(),
        has_next_page: page.page_info.has_next_page,
        end_cursor: trimmed(page.page_info.end_cursor.as_deref()),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn states_of(
        enterprise: Option<bool>,
        nodes: Value,
    ) -> Vec<(i64, GitLabMergeRequestListState)> {
        let metadata = enterprise.map(|enterprise| json!({ "enterprise": enterprise }));
        let raw = json!({ "data": {
            "metadata": metadata,
            "project": { "mergeRequests": { "nodes": nodes } },
        } });
        decode_list_states_json(&raw.to_string())
            .unwrap()
            .into_iter()
            .collect()
    }

    fn approved_by(usernames: &[&str]) -> Value {
        json!({ "nodes": usernames.iter().map(|u| json!({ "username": u })).collect::<Vec<_>>() })
    }

    #[test]
    fn reads_the_review_decision() {
        use PullRequestReviewDecision::{Approved, ChangesRequested, ReviewRequired};
        type Case<'a> = (
            bool,
            bool,
            &'a [&'a str],
            &'a [&'a str],
            Option<PullRequestReviewDecision>,
        );
        let cases: [Case<'_>; 9] = [
            (true, false, &["GitLabDuo"], &[], Some(ReviewRequired)),
            (true, false, &[], &[], Some(ReviewRequired)),
            (true, true, &["julius"], &[], Some(Approved)),
            (true, true, &[], &[], None),
            (false, true, &["julius"], &[], Some(Approved)),
            (false, false, &[], &[], None),
            (
                true,
                true,
                &["julius"],
                &["APPROVED", "REQUESTED_CHANGES"],
                Some(ChangesRequested),
            ),
            (
                false,
                false,
                &[],
                &["REQUESTED_CHANGES"],
                Some(ChangesRequested),
            ),
            (
                false,
                true,
                &["julius"],
                &["UNREVIEWED", "REVIEWED"],
                Some(Approved),
            ),
        ];
        for (enterprise, approved, by, review_states, decision) in cases {
            let reviewers: Vec<Value> = review_states
                .iter()
                .map(|s| json!({ "mergeRequestInteraction": { "reviewState": s } }))
                .collect();
            let states = states_of(
                Some(enterprise),
                json!([{
                    "iid": "7", "approved": approved, "approvedBy": approved_by(by),
                    "reviewers": { "nodes": reviewers },
                }]),
            );
            let expected = GitLabMergeRequestListState {
                review_decision: Some(decision),
                checks_state: None,
            };
            assert_eq!(states, [(7, expected)]);
        }
    }

    #[test]
    fn reads_the_head_pipeline_as_checks() {
        use PullRequestChecksState::{Failing, Passing, Pending};
        for (status, checks_state) in [
            (Some("SUCCESS"), Some(Passing)),
            (Some("FAILED"), Some(Failing)),
            (Some("CANCELED"), Some(Failing)),
            (Some("RUNNING"), Some(Pending)),
            (Some("WAITING_FOR_RESOURCE"), Some(Pending)),
            (Some("MANUAL"), None),
            (Some("SKIPPED"), None),
            (None, None),
        ] {
            let pipeline = status.map(|status| json!({ "status": status }));
            let states = states_of(
                Some(false),
                json!([{
                    "iid": "7", "approved": false, "approvedBy": approved_by(&[]),
                    "headPipeline": pipeline,
                }]),
            );
            let expected = GitLabMergeRequestListState {
                review_decision: Some(None),
                checks_state,
            };
            assert_eq!(states, [(7, expected)]);
        }
    }

    #[test]
    fn leaves_out_what_it_cannot_key_or_judge() {
        assert!(states_of(Some(true), json!([null, { "iid": "x", "approved": true }])).is_empty());
        let hidden = json!({ "data": { "project": null } }).to_string();
        assert!(decode_list_states_json(&hidden).unwrap().is_empty());
        let unjudged = |checks_state| GitLabMergeRequestListState {
            review_decision: None,
            checks_state,
        };
        assert_eq!(
            states_of(
                None,
                json!([{ "iid": "7", "approved": false, "approvedBy": approved_by(&[]),
                         "headPipeline": { "status": "FAILED" } }])
            ),
            [(7, unjudged(Some(PullRequestChecksState::Failing)))]
        );
        assert_eq!(
            states_of(
                Some(true),
                json!([
                    { "iid": "8", "approved": null, "approvedBy": approved_by(&["julius"]) },
                    { "iid": "9", "approved": true, "approvedBy": null },
                ])
            ),
            [(8, unjudged(None)), (9, unjudged(None))]
        );
    }

    fn graphql(enterprise: bool, project: Value) -> String {
        json!({ "data": { "metadata": { "enterprise": enterprise }, "project": project } })
            .to_string()
    }

    fn row(avatar_url: &str) -> Value {
        json!({
            "iid": "7",
            "title": "Add the merge requests page",
            "webUrl": "https://gitlab.com/acme/web/-/merge_requests/7",
            "state": "opened",
            "createdAt": "2026-07-01T00:00:00Z",
            "updatedAt": "2026-07-02T00:00:00Z",
            "sourceBranch": "feat/page",
            "targetBranch": "main",
            "author": { "username": "bilal", "name": "Bilal", "avatarUrl": avatar_url },
        })
    }

    #[test]
    fn reads_a_row_and_its_review_state_in_one_page() {
        let mut full = row("/uploads/-/system/user/avatar/42/avatar.png?v=1");
        let extra = json!({
            "draft": true,
            "conflicts": true,
            "mergeStatusEnum": "CHECKING",
            "labels": { "nodes": [{ "title": "bug", "color": "#E24329", "description": null }] },
            "approved": false,
            "approvedBy": { "nodes": [] },
            "reviewers": { "nodes": [{ "username": "julius",
                "mergeRequestInteraction": { "reviewState": "REQUESTED_CHANGES" } }] },
            "headPipeline": { "status": "FAILED" },
        });
        for (key, value) in extra.as_object().unwrap() {
            full[key] = value.clone();
        }
        let raw = graphql(
            false,
            json!({ "mergeRequests": {
                "pageInfo": { "hasNextPage": true, "endCursor": "eyJpZCI6IjcifQ" },
                "nodes": [full, { "iid": "8" }],
            } }),
        );
        let page = decode_merge_request_graphql_list_json(&raw).unwrap();
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.number, 7);
        let author = item.author.as_ref().unwrap();
        assert_eq!(author.login, "bilal");
        assert_eq!(
            author.avatar_url.as_deref(),
            Some("https://gitlab.com/uploads/-/system/user/avatar/42/avatar.png?v=1")
        );
        assert_eq!(item.state, "open");
        assert!(item.is_draft);
        assert_eq!(item.mergeability, "conflicting");
        assert_eq!(item.review_request_logins, ["julius"]);
        assert_eq!(item.labels[0].name, "bug");
        assert_eq!(item.labels[0].color.as_deref(), Some("#E24329"));
        assert_eq!(
            page.states.into_iter().collect::<Vec<_>>(),
            [(
                7,
                GitLabMergeRequestListState {
                    review_decision: Some(Some(PullRequestReviewDecision::ChangesRequested)),
                    checks_state: Some(PullRequestChecksState::Failing),
                }
            )]
        );
        assert_eq!(page.raw_count, 2);
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("eyJpZCI6IjcifQ"));
    }

    #[test]
    fn keeps_a_blank_avatar_as_none() {
        for avatar in ["", " "] {
            let raw = graphql(
                false,
                json!({ "mergeRequests": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [row(avatar)],
                } }),
            );
            let page = decode_merge_request_graphql_list_json(&raw).unwrap();
            assert_eq!(page.items[0].author.as_ref().unwrap().avatar_url, None);
        }
    }

    #[test]
    fn fails_on_hidden_projects_and_partial_messages() {
        assert!(decode_merge_request_graphql_list_json(&graphql(true, Value::Null)).is_err());
        let partial = json!({
            "errors": [{ "message": "Internal server error" }],
            "data": { "project": { "mergeRequest": {
                "title": "Add thing", "defaultMergeCommitMessage": null } } },
        });
        assert!(decode_merge_messages_json(&partial.to_string()).is_err());
    }
}

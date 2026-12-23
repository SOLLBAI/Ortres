//! Port of `packages/source-control-github/src/server/gitHubIssueJson.ts`, lines 301-441.
#![allow(dead_code)]

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer};

use super::{
    Actor, Comments, DetailIssue, GitHubIssueDetail, IssueSearchSearchNodesIssue, IssueStatusRead,
    Nodes, Reference, TimelineItem, ViewerIssue, issue_reactions, issue_states,
    planning_statuses_of, previous_cursor_of, to_actor, to_actors, to_comments, to_event_fields,
    to_linked_pull_request, to_planning_state, to_summary, to_viewer_permissions, trimmed,
};
use crate::server_issue_tracker::{
    IssueAssigneeCandidate, IssueCandidates, IssueCommentsPage, IssueEvent, IssueLabelCandidate,
    IssueLinkedPullRequest, IssueTemplate, TrackerIssueSummary,
};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ViewerUser {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetailRepository {
    pub viewer_permission: Option<String>,
    pub issue: Option<DetailIssue>,
}

/// `Issues.IssueDetail.Result`.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueDetailResult {
    pub viewer: Option<ViewerUser>,
    pub repository: Option<IssueDetailRepository>,
}

/// The page of a connection that is read forwards.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NextPageInfo {
    pub has_next_page: bool,
    #[serde(default)]
    pub end_cursor: Option<String>,
}

/// A search hit: an issue, or a kind the search was not asked for.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "__typename")]
pub enum IssueSearchNode {
    Issue(Box<IssueSearchSearchNodesIssue>),
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSearchConnection {
    pub page_info: NextPageInfo,
    pub nodes: Option<Vec<Option<IssueSearchNode>>>,
}

/// `Issues.IssueSearch.Result | Issues.IssueSearchWithStatus.Result`.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueSearchResult {
    pub search: IssueSearchConnection,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueCommentsIssue {
    pub comments: Comments,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueCommentsRepository {
    pub issue: Option<IssueCommentsIssue>,
}

/// `Issues.IssueComments.Result`.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueCommentsResult {
    pub viewer: ViewerUser,
    pub repository: Option<IssueCommentsRepository>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateConnection<T> {
    pub page_info: NextPageInfo,
    pub nodes: Option<Vec<Option<T>>>,
}

/// `Issues.IssueCandidates.Result["repository"]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCandidatesRepository {
    pub labels: Option<CandidateConnection<IssueLabelCandidate>>,
    pub assignable_users: CandidateConnection<Actor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TemplateLabel {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawIssueTemplate {
    pub filename: String,
    pub name: String,
    pub about: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub assignees: Nodes<ViewerUser>,
    pub labels: Option<Nodes<TemplateLabel>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "__typename")]
pub enum TemplateObject {
    #[serde(rename_all = "camelCase")]
    Blob {
        is_truncated: bool,
        text: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TemplateEntry {
    pub name: String,
    pub object: Option<TemplateObject>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "__typename")]
pub enum TemplateDirectory {
    Tree {
        entries: Option<Vec<TemplateEntry>>,
    },
    #[serde(other)]
    Other,
}

/// `Issues.IssueTemplates.Result["repository"]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTemplatesRepository {
    pub issue_templates: Option<Vec<Option<RawIssueTemplate>>>,
    pub template_directory: Option<TemplateDirectory>,
}

fn link_key(link: &IssueLinkedPullRequest) -> String {
    format!("{}#{}", link.repository.to_lowercase(), link.number)
}

fn event_head(item: &TimelineItem) -> Option<&super::EventHead> {
    match item {
        TimelineItem::ClosedEvent { head }
        | TimelineItem::ReopenedEvent { head }
        | TimelineItem::LabeledEvent { head, .. }
        | TimelineItem::UnlabeledEvent { head, .. }
        | TimelineItem::AssignedEvent { head, .. }
        | TimelineItem::UnassignedEvent { head, .. }
        | TimelineItem::RenamedTitleEvent { head, .. }
        | TimelineItem::CrossReferencedEvent { head, .. } => Some(head),
        TimelineItem::Other => None,
    }
}

/// The pull request a cross-reference came from.
fn referencing_pull_request(item: &TimelineItem) -> Option<IssueLinkedPullRequest> {
    let TimelineItem::CrossReferencedEvent { source, .. } = item else {
        return None;
    };
    if source.typename != "PullRequest" {
        return None;
    }
    let reference = Reference {
        number: source.number?,
        title: source.title.clone()?,
        url: source.url.clone()?,
        state: source.state.clone(),
        is_draft: source.is_draft,
        repository: source.repository.clone()?,
    };
    to_linked_pull_request(Some(&reference), false)
}

/// `None` for a number that names no issue the viewer can see.
pub fn to_issue_detail(
    result: &IssueDetailResult,
    status_read: Option<&IssueStatusRead>,
) -> Option<GitHubIssueDetail> {
    let repository = result.repository.as_ref()?;
    let issue = repository.issue.as_ref()?;
    let read_issue = status_read.and_then(|read| read.issue.as_ref());
    let row = IssueSearchSearchNodesIssue {
        status: read_issue.and_then(|issue| issue.status.clone()),
        ..issue.row.clone()
    };
    let viewer = trimmed(result.viewer.as_ref().map(|viewer| &*viewer.login));
    let statuses =
        planning_statuses_of(status_read.and_then(|read| read.planning_statuses.as_ref()));

    // Closing references lead; a cross-reference seen twice is filed under the stronger relation.
    let mut links: IndexMap<String, IssueLinkedPullRequest> = issue
        .closed_by_pull_requests_references
        .iter()
        .flat_map(|references| references.nodes.as_deref().unwrap_or_default())
        .filter_map(|node| to_linked_pull_request(node.as_ref(), true))
        .map(|link| (link_key(&link), link))
        .collect();
    let mut events = Vec::new();
    let timeline = issue
        .timeline_items
        .as_ref()
        .and_then(|items| items.nodes.as_deref())
        .unwrap_or_default();
    for item in timeline.iter().flatten() {
        if let Some(link) = referencing_pull_request(item) {
            links.entry(link_key(&link)).or_insert(link);
        }
        let head = event_head(item);
        let (Some(fields), Some(id), Some(created_at)) = (
            to_event_fields(item),
            trimmed(head.and_then(|head| head.id.as_deref())),
            trimmed(head.and_then(|head| head.created_at.as_deref())),
        ) else {
            continue;
        };
        events.push(IssueEvent {
            id,
            kind: fields.kind,
            actor: to_actor(head.and_then(|head| head.actor.as_ref())),
            created_at,
            detail: fields.detail,
            reference: fields.reference,
        });
    }
    let comments = row.comments.as_ref();
    Some(GitHubIssueDetail {
        summary: to_summary(&row),
        body: issue.body.clone().unwrap_or_default(),
        viewer_permissions: to_viewer_permissions(
            repository.viewer_permission.as_deref(),
            Some(&ViewerIssue {
                state: row.state.as_deref().unwrap_or_default(),
                viewer_can_update: issue.viewer_can_update,
                viewer_can_close: issue.viewer_can_close,
                viewer_can_reopen: issue.viewer_can_reopen,
                viewer_can_set_status: read_issue.map(|issue| issue.viewer_can_set_status),
            }),
            !statuses.is_empty(),
        ),
        states: if statuses.is_empty() {
            issue_states()
        } else {
            statuses.iter().map(to_planning_state).collect()
        },
        reactions: Some(issue_reactions(
            issue.reaction_groups.as_deref().unwrap_or_default(),
            viewer.as_deref(),
        )),
        comments: to_comments(comments, viewer.as_deref()),
        comments_cursor: previous_cursor_of(
            comments.and_then(|comments| comments.page_info.as_ref()),
        ),
        events,
        linked_pull_requests: links.into_values().collect(),
        viewer,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct IssueSearchPage {
    pub items: Vec<TrackerIssueSummary>,
    pub next_cursor: Option<String>,
}

pub fn to_issue_search(result: &IssueSearchResult) -> IssueSearchPage {
    let search = &result.search;
    IssueSearchPage {
        items: search
            .nodes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(|node| match node {
                Some(IssueSearchNode::Issue(issue)) => Some(to_summary(issue)),
                _ => None,
            })
            .collect(),
        next_cursor: search
            .page_info
            .end_cursor
            .clone()
            .filter(|_| search.page_info.has_next_page),
    }
}

pub fn to_issue_comments(result: &IssueCommentsResult) -> IssueCommentsPage {
    let comments = result
        .repository
        .as_ref()
        .and_then(|repository| repository.issue.as_ref())
        .map(|issue| &issue.comments);
    IssueCommentsPage {
        comments: to_comments(comments, Some(&result.viewer.login)),
        next_cursor: previous_cursor_of(comments.and_then(|comments| comments.page_info.as_ref())),
    }
}

pub fn to_issue_candidates(repository: &IssueCandidatesRepository) -> IssueCandidates {
    let labels = repository.labels.as_ref();
    let assignable_users = &repository.assignable_users;
    IssueCandidates {
        labels: labels
            .and_then(|labels| labels.nodes.as_deref())
            .unwrap_or_default()
            .iter()
            .flatten()
            .cloned()
            .collect(),
        assignees: to_actors(assignable_users.nodes.as_deref())
            .into_iter()
            .map(|actor| IssueAssigneeCandidate {
                id: actor.login.clone(),
                actor,
            })
            .collect(),
        truncated: labels.is_some_and(|labels| labels.page_info.has_next_page)
            || assignable_users.page_info.has_next_page,
    }
}

pub fn to_issue_templates(repository: &IssueTemplatesRepository) -> Vec<IssueTemplate> {
    repository
        .issue_templates
        .as_deref()
        .unwrap_or_default()
        .iter()
        .flatten()
        .filter(|template| !js_trim(&template.filename).is_empty())
        .map(|template| IssueTemplate {
            key: template.filename.clone(),
            name: template.name.clone(),
            about: template.about.clone().unwrap_or_default(),
            title: template.title.clone().unwrap_or_default(),
            body: template.body.clone().unwrap_or_default(),
            labels: template
                .labels
                .as_ref()
                .and_then(|labels| labels.nodes.as_deref())
                .unwrap_or_default()
                .iter()
                .flatten()
                .map(|label| label.name.clone())
                .collect(),
            assignees: template
                .assignees
                .nodes
                .as_deref()
                .unwrap_or_default()
                .iter()
                .flatten()
                .map(|assignee| assignee.login.clone())
                .collect(),
        })
        .collect()
}

fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    trimmed(Some(&value)).ok_or_else(|| serde::de::Error::custom("trimmed string is empty"))
}

#[derive(Deserialize)]
struct RawCreatedIssue {
    number: u32,
    #[serde(deserialize_with = "trimmed_non_empty")]
    html_url: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawMetadataLabel {
    Name(String),
    Label { name: String },
}

#[derive(Deserialize)]
struct RawIssueMetadata {
    labels: Vec<RawMetadataLabel>,
    assignees: Vec<ViewerUser>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueMetadata {
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    pub number: u32,
    pub url: String,
}

fn decode_created_issue(raw: &str) -> Result<RawCreatedIssue, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

fn decode_issue_metadata(raw: &str) -> Result<RawIssueMetadata, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

/// The labels and assignees a REST issue answer reports, lower case for comparison.
pub fn decode_issue_metadata_json(raw: &str) -> Result<IssueMetadata, String> {
    let issue = decode_issue_metadata(raw)?;
    Ok(IssueMetadata {
        labels: issue
            .labels
            .iter()
            .map(|label| match label {
                RawMetadataLabel::Name(name) | RawMetadataLabel::Label { name } => {
                    js_trim(name).to_lowercase()
                }
            })
            .collect(),
        assignees: issue
            .assignees
            .iter()
            .map(|assignee| js_trim(&assignee.login).to_lowercase())
            .collect(),
    })
}

pub fn decode_created_issue_json(raw: &str) -> Result<CreatedIssue, String> {
    let issue = decode_created_issue(raw)?;
    Ok(CreatedIssue {
        number: issue.number,
        url: issue.html_url,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::*;
    use crate::server_issue_tracker::IssueEventKind;

    fn read<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    fn pull_request(repository: &str, number: u32) -> Value {
        json!({
            "number": number, "title": "P", "url": "p", "state": "OPEN", "isDraft": false,
            "repository": { "nameWithOwner": repository },
        })
    }

    fn cross_reference(id: &str, mut source: Value) -> Value {
        source["__typename"] = json!("PullRequest");
        json!({
            "__typename": "CrossReferencedEvent", "id": id, "createdAt": "t",
            "actor": { "login": "ada", "avatarUrl": null }, "source": source,
        })
    }

    fn row(number: u32) -> Value {
        json!({
            "__typename": "Issue",
            "number": number, "title": "T", "url": "u", "state": "OPEN", "stateReason": null,
            "createdAt": "c", "updatedAt": "d", "closedAt": null, "author": null,
            "assignees": { "nodes": [] }, "labels": { "nodes": [] },
            "comments": { "totalCount": 2 },
        })
    }

    fn detail() -> Value {
        let mut issue = row(7);
        for (key, value) in [
            ("body", Value::Null),
            (
                "reactionGroups",
                json!([{
                    "content": "THUMBS_UP", "viewerHasReacted": true,
                    "reactors": { "totalCount": 1, "nodes": [] },
                }]),
            ),
            ("viewerCanUpdate", json!(false)),
            ("viewerCanClose", json!(true)),
            ("viewerCanReopen", json!(false)),
            (
                "comments",
                json!({
                    "totalCount": 2,
                    "pageInfo": { "hasPreviousPage": true, "startCursor": "older" },
                    "nodes": [null, {
                        "id": "c1", "author": null, "body": "hi", "createdAt": "e", "url": "v",
                        "reactionGroups": null,
                    }],
                }),
            ),
            (
                "closedByPullRequestsReferences",
                json!({ "nodes": [null, pull_request("Acme/Web", 1)] }),
            ),
            (
                "timelineItems",
                json!({ "nodes": [
                    null,
                    cross_reference("e1", pull_request("acme/web", 1)),
                    cross_reference("e2", pull_request("acme/web", 2)),
                    { "__typename": "ClosedEvent", "id": " ", "createdAt": "t", "actor": null },
                    { "__typename": "ClosedEvent", "id": "e3", "createdAt": "", "actor": null },
                    { "__typename": "PinnedEvent" },
                    { "__typename": "ReopenedEvent", "id": "e4", "createdAt": "t", "actor": null },
                ] }),
            ),
        ] {
            issue[key] = value;
        }
        json!({
            "viewer": { "login": " me " },
            "repository": { "viewerPermission": "READ", "issue": issue },
        })
    }

    #[test]
    fn detail_is_none_without_a_visible_issue() {
        for repository in [
            Value::Null,
            json!({ "viewerPermission": null, "issue": null }),
        ] {
            let result = read(json!({ "viewer": { "login": "me" }, "repository": repository }));
            assert_eq!(to_issue_detail(&result, None), None);
        }
    }

    #[test]
    fn detail_files_a_repeated_link_under_the_closing_relation() {
        let detail = to_issue_detail(&read(detail()), None).unwrap();
        let links: Vec<_> = detail
            .linked_pull_requests
            .iter()
            .map(|link| (link.repository.as_str(), link.number, link.closes_issue))
            .collect();
        assert_eq!(links, [("Acme/Web", 1, true), ("acme/web", 2, false)]);
        let events: Vec<_> = detail
            .events
            .iter()
            .map(|event| (event.id.as_str(), event.kind))
            .collect();
        assert_eq!(
            events,
            [
                ("e1", IssueEventKind::Referenced),
                ("e2", IssueEventKind::Referenced),
                ("e4", IssueEventKind::Reopened),
            ]
        );
        assert_eq!(detail.events[0].actor.as_ref().unwrap().login, "ada");
        assert_eq!(detail.viewer.as_deref(), Some("me"));
        assert_eq!(detail.body, "");
        assert_eq!(detail.comments.len(), 1);
        assert_eq!(detail.comments_cursor.as_deref(), Some("older"));
        assert_eq!(detail.reactions.unwrap().len(), 1);
        assert_eq!(detail.states, issue_states());
        assert!(detail.viewer_permissions.set_state);
        assert_eq!(detail.summary.comment_count, 2);
    }

    #[test]
    fn detail_reads_planning_statuses_from_the_second_query() {
        let planned = json!({
            "id": "s", "name": "Planned", "category": { "state": "OPEN", "stateReason": null },
        });
        let status = read(json!({
            "planningStatuses": { "nodes": [planned] },
            "issue": { "status": planned, "viewerCanSetStatus": false },
        }));
        let detail = to_issue_detail(&read(detail()), Some(&status)).unwrap();
        assert_eq!(detail.summary.state.name, "Planned");
        assert_eq!(detail.states.len(), 1);
        assert!(!detail.viewer_permissions.set_state);
    }

    #[test]
    fn search_keeps_issues_and_a_cursor_only_when_more_follow() {
        let page = |has_next_page: bool, nodes: Value| {
            to_issue_search(&read(json!({ "search": {
                "pageInfo": { "hasNextPage": has_next_page, "endCursor": "next" },
                "nodes": nodes,
            } })))
        };
        let first = page(true, json!([null, { "__typename": "PullRequest" }, row(3)]));
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].key, "3");
        assert_eq!(first.next_cursor.as_deref(), Some("next"));
        let last = page(false, Value::Null);
        assert_eq!(last.items, []);
        assert_eq!(last.next_cursor, None);
    }

    #[test]
    fn comments_page_reads_a_missing_issue_as_empty() {
        let viewer = json!({ "login": "me" });
        let missing = read(json!({ "viewer": viewer, "repository": { "issue": null } }));
        assert_eq!(
            to_issue_comments(&missing),
            IssueCommentsPage {
                comments: vec![],
                next_cursor: None,
            }
        );
        let page = to_issue_comments(&read(json!({
            "viewer": viewer,
            "repository": { "issue": { "comments": {
                "pageInfo": { "hasPreviousPage": true, "startCursor": "x" },
                "nodes": [{
                    "id": "c1", "author": null, "body": "hi", "createdAt": "e", "url": "v",
                    "reactionGroups": null,
                }],
            } } },
        })));
        assert_eq!(page.comments.len(), 1);
        assert_eq!(page.next_cursor.as_deref(), Some("x"));
    }

    #[test]
    fn candidates_are_truncated_when_either_list_has_more() {
        for (labels_more, users_more) in [(false, false), (true, false), (false, true)] {
            let candidates = to_issue_candidates(&read(json!({
                "labels": {
                    "pageInfo": { "hasNextPage": labels_more },
                    "nodes": [null, { "name": "bug", "color": "f00", "description": null }],
                },
                "assignableUsers": {
                    "pageInfo": { "hasNextPage": users_more },
                    "nodes": [null, { "login": "ada", "name": "Ada", "avatarUrl": "a" }],
                },
            })));
            assert_eq!(candidates.labels.len(), 1);
            assert_eq!(candidates.labels[0].color.as_deref(), Some("f00"));
            assert_eq!(candidates.assignees.len(), 1);
            assert_eq!(candidates.assignees[0].id, "ada");
            assert_eq!(candidates.truncated, labels_more || users_more);
        }
        let without_labels = to_issue_candidates(&read(json!({
            "labels": null,
            "assignableUsers": { "pageInfo": { "hasNextPage": false }, "nodes": null },
        })));
        assert_eq!(without_labels.labels, []);
        assert!(!without_labels.truncated);
    }

    #[test]
    fn templates_skip_a_blank_filename_and_fill_missing_text() {
        let templates = to_issue_templates(&read(json!({ "issueTemplates": [
            null,
            {
                "filename": " ", "name": "Blank", "about": null, "title": null, "body": null,
                "assignees": { "nodes": null }, "labels": null,
            },
            {
                "filename": "bug.md", "name": "Bug", "about": null, "title": null, "body": "b",
                "assignees": { "nodes": [null, { "login": "ada" }] },
                "labels": { "nodes": [null, { "name": "bug" }] },
            },
        ] })));
        assert_eq!(
            templates,
            [IssueTemplate {
                key: "bug.md".into(),
                name: "Bug".into(),
                about: String::new(),
                title: String::new(),
                body: "b".into(),
                labels: vec!["bug".into()],
                assignees: vec!["ada".into()],
            }]
        );
        assert_eq!(
            to_issue_templates(&read(json!({ "issueTemplates": null }))),
            []
        );
    }

    #[test]
    fn metadata_reads_both_label_shapes_in_lower_case() {
        assert_eq!(
            decode_issue_metadata_json(
                r#"{"labels":[" Bug ",{"name":"UI"}],"assignees":[{"login":" Ada "}]}"#
            ),
            Ok(IssueMetadata {
                labels: vec!["bug".into(), "ui".into()],
                assignees: vec!["ada".into()],
            })
        );
        assert!(decode_issue_metadata_json(r#"{"labels":[]}"#).is_err());
    }

    #[test]
    fn created_issue_needs_a_number_and_a_url() {
        assert_eq!(
            decode_created_issue_json(
                r#"{"number":4,"html_url":" https://github.com/a/b/issues/4 "}"#
            ),
            Ok(CreatedIssue {
                number: 4,
                url: "https://github.com/a/b/issues/4".into(),
            })
        );
        assert!(decode_created_issue_json(r#"{"number":4,"html_url":" "}"#).is_err());
        assert!(decode_created_issue_json("{").is_err());
    }
}

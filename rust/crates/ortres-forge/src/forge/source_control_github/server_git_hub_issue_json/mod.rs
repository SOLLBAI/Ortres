//! Port of `packages/source-control-github/src/server/gitHubIssueJson.ts`, lines 1-300.
#![allow(dead_code)]

use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::Value;

use crate::server_git_hub_pull_request_json::{ReactionGroup, to_reactions};
use crate::server_issue_tracker::{
    IssueActor, IssueComment, IssueEventKind, IssueEventReference, IssueEventReferenceKind,
    IssueLabel, IssueLinkedPullRequest, IssueReaction, IssueState, IssueStateCategory,
    IssueViewerPermissions, PullRequestState, TrackerIssueDetail, TrackerIssueSummary,
};

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Actor {
    #[serde(default)]
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Label {
    #[serde(default)]
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Nodes<T> {
    pub nodes: Option<Vec<Option<T>>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub has_previous_page: bool,
    pub start_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentNode {
    pub id: String,
    pub author: Option<Actor>,
    pub body: Option<String>,
    pub created_at: String,
    pub url: Option<String>,
    #[serde(default)]
    pub is_minimized: bool,
    pub reaction_groups: Option<Vec<ReactionGroup>>,
}

/// `IssueDetail`'s comment connection; a search row carries only the count.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comments {
    #[serde(default)]
    pub total_count: u32,
    pub page_info: Option<PageInfo>,
    pub nodes: Option<Vec<Option<CommentNode>>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub name_with_owner: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub number: u32,
    pub title: String,
    pub url: String,
    pub state: Option<String>,
    pub is_draft: Option<bool>,
    pub repository: Repository,
}

/// `PlanningStatusFields.category`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningStatusCategory {
    pub state: String,
    pub state_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PlanningStatusFields {
    pub id: String,
    pub name: String,
    pub category: PlanningStatusCategory,
}

/// An `IssueSearch` row plus the optional planning status.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSearchSearchNodesIssue {
    pub number: u32,
    pub title: String,
    pub url: String,
    pub state: Option<String>,
    pub state_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub author: Option<Actor>,
    pub assignees: Option<Nodes<Actor>>,
    pub labels: Option<Nodes<Label>>,
    pub comments: Option<Comments>,
    pub status: Option<PlanningStatusFields>,
}

/// `IssueDetail.Result["repository"]["issue"]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailIssue {
    #[serde(flatten)]
    pub row: IssueSearchSearchNodesIssue,
    pub body: Option<String>,
    pub reaction_groups: Option<Vec<ReactionGroup>>,
    pub viewer_can_update: bool,
    pub viewer_can_close: bool,
    pub viewer_can_reopen: bool,
    pub closed_by_pull_requests_references: Option<Nodes<Reference>>,
    pub timeline_items: Option<Nodes<TimelineItem>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Assignee {
    pub login: Option<String>,
}

/// The `source` of a `CrossReferencedEvent`: a `PullRequest` or an `Issue`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSource {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub number: Option<u32>,
    pub title: Option<String>,
    pub url: Option<String>,
    pub state: Option<String>,
    pub is_draft: Option<bool>,
    pub repository: Option<Repository>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHead {
    pub id: Option<String>,
    pub created_at: Option<String>,
    pub actor: Option<Actor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "__typename")]
pub enum TimelineItem {
    ClosedEvent {
        #[serde(flatten)]
        head: EventHead,
    },
    ReopenedEvent {
        #[serde(flatten)]
        head: EventHead,
    },
    LabeledEvent {
        #[serde(flatten)]
        head: EventHead,
        label: Option<Label>,
    },
    UnlabeledEvent {
        #[serde(flatten)]
        head: EventHead,
        label: Option<Label>,
    },
    AssignedEvent {
        #[serde(flatten)]
        head: EventHead,
        assignee: Option<Assignee>,
    },
    UnassignedEvent {
        #[serde(flatten)]
        head: EventHead,
        assignee: Option<Assignee>,
    },
    RenamedTitleEvent {
        #[serde(flatten)]
        head: EventHead,
        #[serde(rename = "currentTitle")]
        current_title: Option<String>,
    },
    CrossReferencedEvent {
        #[serde(flatten)]
        head: EventHead,
        source: EventSource,
    },
    #[serde(other)]
    Other,
}

pub fn trimmed(value: Option<&str>) -> Option<String> {
    let text = js_trim(value.unwrap_or(""));
    (!text.is_empty()).then(|| text.to_string())
}

pub fn to_actor(raw: Option<&Actor>) -> Option<IssueActor> {
    let raw = raw?;
    let login = trimmed(Some(&raw.login))?;
    Some(IssueActor {
        is_bot: None,
        login,
        name: trimmed(raw.name.as_deref()),
        avatar_url: trimmed(raw.avatar_url.as_deref()),
    })
}

pub fn to_actors(raw: Option<&[Option<Actor>]>) -> Vec<IssueActor> {
    raw.unwrap_or_default()
        .iter()
        .filter_map(|entry| to_actor(entry.as_ref()))
        .collect()
}

pub fn to_labels(raw: Option<&[Option<Label>]>) -> Vec<IssueLabel> {
    raw.unwrap_or_default()
        .iter()
        .filter_map(|label| {
            let label = label.as_ref()?;
            Some(IssueLabel {
                name: trimmed(Some(&label.name))?,
                color: trimmed(label.color.as_deref()),
                description: None,
            })
        })
        .collect()
}

fn state(category: IssueStateCategory, name: &str, close_reason: Option<&str>) -> IssueState {
    IssueState {
        category,
        name: name.to_string(),
        close_reason: close_reason.map(str::to_string),
    }
}

fn open() -> IssueState {
    state(IssueStateCategory::Open, "Open", None)
}

fn completed() -> IssueState {
    state(IssueStateCategory::Closed, "Completed", Some("completed"))
}

fn not_planned() -> IssueState {
    state(
        IssueStateCategory::Closed,
        "Not planned",
        Some("not-planned"),
    )
}

fn duplicate() -> IssueState {
    state(IssueStateCategory::Closed, "Duplicate", Some("duplicate"))
}

/// `ISSUE_STATES`: what an issue can be moved to in a repository without issue statuses.
pub fn issue_states() -> Vec<IssueState> {
    vec![open(), completed(), not_planned(), duplicate()]
}

/// A status's category decides whether it opens or closes the issue, and why it closed.
pub fn to_planning_state(status: &PlanningStatusFields) -> IssueState {
    if status.category.state != "CLOSED" {
        return state(IssueStateCategory::Open, &status.name, None);
    }
    let close_reason = status
        .category
        .state_reason
        .as_deref()
        .filter(|reason| *reason != "REOPENED")
        .map(|reason| reason.to_lowercase().replacen('_', "-", 1));
    IssueState {
        category: IssueStateCategory::Closed,
        name: status.name.clone(),
        close_reason,
    }
}

/// The repository's issue statuses in display order, or none where it has none.
pub fn planning_statuses_of(
    connection: Option<&Nodes<PlanningStatusFields>>,
) -> Vec<PlanningStatusFields> {
    connection
        .and_then(|connection| connection.nodes.as_deref())
        .unwrap_or_default()
        .iter()
        .flatten()
        .cloned()
        .collect()
}

/// GitHub uses uppercase close reasons; an open issue has `""` or `REOPENED`.
pub fn to_issue_state(
    state_name: Option<&str>,
    state_reason: Option<&str>,
    status: Option<&PlanningStatusFields>,
) -> IssueState {
    if let Some(status) = status {
        return to_planning_state(status);
    }
    if state_name
        .map(|value| js_trim(value).to_uppercase())
        .as_deref()
        != Some("CLOSED")
    {
        return open();
    }
    match state_reason
        .map(|value| js_trim(value).to_uppercase())
        .as_deref()
    {
        Some("COMPLETED") => completed(),
        Some("NOT_PLANNED") => not_planned(),
        Some("DUPLICATE") => duplicate(),
        _ => state(IssueStateCategory::Closed, "Closed", None),
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueStatusReadIssue {
    pub status: Option<PlanningStatusFields>,
    pub viewer_can_set_status: bool,
}

/// `IssueStatuses.Result["repository"]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueStatusRead {
    pub planning_statuses: Option<Nodes<PlanningStatusFields>>,
    pub issue: Option<IssueStatusReadIssue>,
}

pub fn to_summary(raw: &IssueSearchSearchNodesIssue) -> TrackerIssueSummary {
    TrackerIssueSummary {
        key: raw.number.to_string(),
        display_key: format!("#{}", raw.number),
        title: raw.title.clone(),
        url: raw.url.clone(),
        author: to_actor(raw.author.as_ref()),
        state: to_issue_state(
            raw.state.as_deref(),
            raw.state_reason.as_deref(),
            raw.status.as_ref(),
        ),
        created_at: raw.created_at.clone(),
        updated_at: raw.updated_at.clone(),
        closed_at: trimmed(raw.closed_at.as_deref()),
        assignees: to_actors(
            raw.assignees
                .as_ref()
                .and_then(|list| list.nodes.as_deref()),
        ),
        labels: to_labels(raw.labels.as_ref().and_then(|list| list.nodes.as_deref())),
        comment_count: raw
            .comments
            .as_ref()
            .map_or(0, |comments| comments.total_count),
    }
}

pub fn to_pull_request_state(value: Option<&str>) -> PullRequestState {
    match value.map(|value| js_trim(value).to_uppercase()).as_deref() {
        Some("MERGED") => PullRequestState::Merged,
        Some("CLOSED") => PullRequestState::Closed,
        _ => PullRequestState::Open,
    }
}

pub fn to_linked_pull_request(
    raw: Option<&Reference>,
    closes_issue: bool,
) -> Option<IssueLinkedPullRequest> {
    let raw = raw?;
    Some(IssueLinkedPullRequest {
        repository: raw.repository.name_with_owner.clone(),
        number: raw.number,
        title: raw.title.clone(),
        url: raw.url.clone(),
        state: to_pull_request_state(raw.state.as_deref()),
        is_draft: raw.is_draft.unwrap_or(false),
        closes_issue,
    })
}

/// The `Pick<IssueEvent, "kind" | "detail" | "reference">` that `toEventFields` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct EventFields {
    pub kind: IssueEventKind,
    pub detail: Option<String>,
    pub reference: Option<IssueEventReference>,
}

/// The change GitHub recorded, or `None` for a kind this page has no vocabulary for.
pub fn to_event_fields(raw: &TimelineItem) -> Option<EventFields> {
    let fields = |kind, detail| {
        Some(EventFields {
            kind,
            detail,
            reference: None,
        })
    };
    let label_name = |label: &Option<Label>| trimmed(label.as_ref().map(|label| &*label.name));
    let login = |assignee: &Option<Assignee>| {
        trimmed(assignee.as_ref().and_then(|entry| entry.login.as_deref()))
    };
    match raw {
        TimelineItem::ClosedEvent { .. } => fields(IssueEventKind::Closed, None),
        TimelineItem::ReopenedEvent { .. } => fields(IssueEventKind::Reopened, None),
        TimelineItem::LabeledEvent { label, .. } => {
            fields(IssueEventKind::Labeled, label_name(label))
        }
        TimelineItem::UnlabeledEvent { label, .. } => {
            fields(IssueEventKind::Unlabeled, label_name(label))
        }
        TimelineItem::AssignedEvent { assignee, .. } => {
            fields(IssueEventKind::Assigned, login(assignee))
        }
        TimelineItem::UnassignedEvent { assignee, .. } => {
            fields(IssueEventKind::Unassigned, login(assignee))
        }
        TimelineItem::RenamedTitleEvent { current_title, .. } => {
            fields(IssueEventKind::Renamed, trimmed(current_title.as_deref()))
        }
        TimelineItem::CrossReferencedEvent { source, .. } => {
            let source = Some(source)
                .filter(|source| matches!(source.typename.as_str(), "PullRequest" | "Issue"));
            let repository = trimmed(
                source
                    .and_then(|source| source.repository.as_ref())
                    .map(|repository| &*repository.name_with_owner),
            );
            let url = trimmed(source.and_then(|source| source.url.as_deref()));
            let number = source.and_then(|source| source.number).unwrap_or(0);
            let (Some(source), Some(repository), true) = (source, repository, number > 0) else {
                return fields(IssueEventKind::Referenced, None);
            };
            Some(EventFields {
                kind: IssueEventKind::Referenced,
                detail: Some(format!("{repository}#{number}")),
                reference: url.map(|url| IssueEventReference {
                    repository,
                    number,
                    kind: if source.typename == "PullRequest" {
                        IssueEventReferenceKind::PullRequest
                    } else {
                        IssueEventReferenceKind::Issue
                    },
                    url,
                }),
            })
        }
        TimelineItem::Other => None,
    }
}

pub fn previous_cursor_of(page_info: Option<&PageInfo>) -> Option<String> {
    page_info
        .filter(|page| page.has_previous_page)
        .and_then(|page| page.start_cursor.clone())
}

pub fn to_comments(raw: Option<&Comments>, viewer: Option<&str>) -> Vec<IssueComment> {
    raw.and_then(|comments| comments.nodes.as_deref())
        .unwrap_or_default()
        .iter()
        .flatten()
        .filter_map(|comment| {
            // Hidden comments are left out; a maintainer marked them spam, off-topic or outdated.
            if comment.is_minimized {
                return None;
            }
            Some(IssueComment {
                id: trimmed(Some(&comment.id))?,
                author: to_actor(comment.author.as_ref()),
                body: comment.body.clone().unwrap_or_default(),
                created_at: comment.created_at.clone(),
                url: trimmed(comment.url.as_deref()),
                reactions: Some(issue_reactions(
                    comment.reaction_groups.as_deref().unwrap_or_default(),
                    viewer,
                )),
            })
        })
        .collect()
}

fn issue_reactions(groups: &[ReactionGroup], viewer: Option<&str>) -> Vec<IssueReaction> {
    to_reactions(groups, viewer)
        .into_iter()
        .filter_map(|reaction| {
            Some(IssueReaction {
                content: serde_json::from_value(Value::String(reaction.content)).ok()?,
                count: u32::try_from(reaction.count).unwrap_or(u32::MAX),
                actors: reaction.actors,
                viewer_has_reacted: reaction.viewer_has_reacted,
            })
        })
        .collect()
}

/// The `issue` argument of `toViewerPermissions`.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerIssue<'a> {
    pub state: &'a str,
    pub viewer_can_update: bool,
    pub viewer_can_close: bool,
    pub viewer_can_reopen: bool,
    pub viewer_can_set_status: Option<bool>,
}

pub fn to_viewer_permissions(
    viewer_permission: Option<&str>,
    issue: Option<&ViewerIssue<'_>>,
    has_statuses: bool,
) -> IssueViewerPermissions {
    let can_update = issue.is_none_or(|issue| issue.viewer_can_update);
    let permission = js_trim(viewer_permission.unwrap_or("")).to_uppercase();
    let can_triage = ["ADMIN", "MAINTAIN", "WRITE", "TRIAGE"].contains(&permission.as_str());
    IssueViewerPermissions {
        // Triage may close and reopen an issue it may not edit, so this is not `viewerCanUpdate`.
        set_state: issue.is_none_or(|issue| match issue.viewer_can_set_status {
            Some(can_set) if has_statuses => can_set,
            _ if issue.state == "CLOSED" => issue.viewer_can_reopen,
            _ => issue.viewer_can_close,
        }),
        comment: true,
        edit: can_update,
        labels: can_triage,
        assignees: can_triage,
    }
}

/// `GitHubIssueDetail` adds the same fields to a summary as the tracker contract does.
pub type GitHubIssueDetail = TrackerIssueDetail;

pub mod to_issue_detail;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(state: &str, reason: Option<&str>) -> PlanningStatusFields {
        PlanningStatusFields {
            id: "s".into(),
            name: "Planned".into(),
            category: PlanningStatusCategory {
                state: state.into(),
                state_reason: reason.map(str::to_string),
            },
        }
    }

    fn event(value: serde_json::Value) -> Option<EventFields> {
        to_event_fields(&serde_json::from_value(value).unwrap())
    }

    #[test]
    fn issue_state_follows_reason_and_status() {
        assert_eq!(to_issue_state(Some("OPEN"), Some(""), None), open());
        assert_eq!(
            to_issue_state(Some(" closed "), Some("completed"), None),
            completed()
        );
        assert_eq!(
            to_issue_state(Some("CLOSED"), Some("NOT_PLANNED"), None),
            not_planned()
        );
        assert_eq!(
            to_issue_state(Some("CLOSED"), Some("DUPLICATE"), None),
            duplicate()
        );
        assert_eq!(to_issue_state(Some("CLOSED"), None, None).name, "Closed");
        let closed = status("CLOSED", Some("NOT_PLANNED"));
        assert_eq!(
            to_issue_state(Some("OPEN"), None, Some(&closed))
                .close_reason
                .as_deref(),
            Some("not-planned")
        );
        assert_eq!(
            to_planning_state(&status("CLOSED", Some("REOPENED"))).close_reason,
            None
        );
        assert_eq!(
            to_planning_state(&status("OPEN", None)).category,
            IssueStateCategory::Open
        );
    }

    #[test]
    fn summary_keeps_trimmed_actors_and_labels() {
        let raw: IssueSearchSearchNodesIssue = serde_json::from_value(json!({
            "number": 7, "title": "T", "url": "u", "state": "OPEN", "stateReason": null,
            "createdAt": "c", "updatedAt": "d", "closedAt": " ",
            "author": { "login": " ada ", "avatarUrl": "" },
            "assignees": { "nodes": [null, { "login": " ", "avatarUrl": null }] },
            "labels": { "nodes": [{ "name": "bug", "color": "f00" }, { "name": " " }] },
            "comments": { "totalCount": 3 }
        }))
        .unwrap();
        let summary = to_summary(&raw);
        assert_eq!(summary.key, "7");
        assert_eq!(summary.display_key, "#7");
        assert_eq!(summary.author.unwrap().login, "ada");
        assert!(summary.assignees.is_empty());
        assert_eq!(summary.labels.len(), 1);
        assert_eq!(summary.closed_at, None);
        assert_eq!(summary.comment_count, 3);
    }

    #[test]
    fn events_map_each_kind() {
        let labeled = event(json!({ "__typename": "LabeledEvent", "label": { "name": "bug" } }));
        assert_eq!(labeled.unwrap().detail.as_deref(), Some("bug"));
        let team = event(json!({ "__typename": "AssignedEvent", "assignee": {} }));
        assert_eq!(team.unwrap().detail, None);
        let cross = event(json!({
            "__typename": "CrossReferencedEvent",
            "source": { "__typename": "PullRequest", "number": 2, "url": "u",
                        "repository": { "nameWithOwner": "o/r" } }
        }))
        .unwrap();
        assert_eq!(cross.detail.as_deref(), Some("o/r#2"));
        assert_eq!(
            cross.reference.unwrap().kind,
            IssueEventReferenceKind::PullRequest
        );
        let unknown_source = event(json!({
            "__typename": "CrossReferencedEvent", "source": { "__typename": "Other" }
        }));
        assert_eq!(unknown_source.unwrap().detail, None);
        assert_eq!(event(json!({ "__typename": "PinnedEvent" })), None);
    }

    #[test]
    fn triage_may_close_without_editing() {
        let issue = ViewerIssue {
            state: "OPEN",
            viewer_can_update: false,
            viewer_can_close: true,
            viewer_can_reopen: false,
            viewer_can_set_status: Some(false),
        };
        let permissions = to_viewer_permissions(Some("triage"), Some(&issue), false);
        assert!(permissions.set_state && permissions.labels && !permissions.edit);
        assert!(!to_viewer_permissions(None, Some(&issue), true).set_state);
        assert!(to_viewer_permissions(None, None, true).edit);
    }

    #[test]
    fn cursor_and_pull_request_state() {
        let page = PageInfo {
            has_previous_page: true,
            start_cursor: Some("x".into()),
        };
        assert_eq!(previous_cursor_of(Some(&page)).as_deref(), Some("x"));
        assert_eq!(previous_cursor_of(None), None);
        assert_eq!(
            to_pull_request_state(Some("merged")),
            PullRequestState::Merged
        );
        assert_eq!(to_pull_request_state(None), PullRequestState::Open);
    }
}

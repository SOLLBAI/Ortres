#![allow(dead_code)]

//! Port of `packages/issue-tracker-linear/src/server/LinearIssueTracker.ts` lines 1–310 (part 1 of 2).
//!
//! Shared constants and mappers: `DESCRIPTOR`, `CAPABILITIES`, `VIEWER_PERMISSIONS`,
//! `COMMENTS_PAGE`, `CLOSED_STATE_TYPES`, `STATE_TYPE_ORDER`, `inWorkflowOrder`,
//! `EMOJI_BY_CONTENT`, `EMOJI_NAME_BY_CONTENT`, `CONTENT_BY_EMOJI`, `parseIdentifier`,
//! `toState`, `toActor`, `LinearBot`, `actorOf`, `userName`, `toSummary`, `toReactions`,
//! `toComment`, `toEvents`, plus `toLinkedPullRequests` and `toTemplate`. Depends on
//! the `LinearApi` (#2077), `IssueTracker` core (#1988) and `issueUrl` (#1881) ports;
//! the remaining declarations (lines 311–649) belong to part 2.
//!
//! The `@ortres/contracts` issue types are not generated into `ortres-types` yet, so
//! the fields this part reads/returns are modelled locally with exact JSON names.

pub mod involvement_filter;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::issue_tracker_linear::server_linear_api::{KIND, LinearTemplate};
use crate::forge::issue_tracker_linear::shared_issue_url::LINEAR_HOST;

/// `StandaloneIssueTrackerDescriptor` credential block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerCredentialDescriptor {
    pub label: String,
    #[serde(rename = "helpUrl")]
    pub help_url: String,
}

/// `DESCRIPTOR`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandaloneIssueTrackerDescriptor {
    pub tracker: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub host: String,
    #[serde(rename = "scopeNoun")]
    pub scope_noun: String,
    pub credential: TrackerCredentialDescriptor,
}

pub const DESCRIPTOR: StandaloneIssueTrackerDescriptor = StandaloneIssueTrackerDescriptor {
    tracker: String::new(),
    display_name: String::new(),
    host: String::new(),
    scope_noun: String::new(),
    credential: TrackerCredentialDescriptor {
        label: String::new(),
        help_url: String::new(),
    },
};

pub fn descriptor() -> StandaloneIssueTrackerDescriptor {
    StandaloneIssueTrackerDescriptor {
        tracker: KIND.to_string(),
        display_name: "Linear".to_string(),
        host: LINEAR_HOST.to_string(),
        scope_noun: "team".to_string(),
        credential: TrackerCredentialDescriptor {
            label: "Personal API key".to_string(),
            help_url: "https://linear.app/settings/account/security".to_string(),
        },
    }
}

/// `IssueCapabilities`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueCapabilities {
    pub create: bool,
    pub edit: bool,
    pub comment: bool,
    pub labels: bool,
    pub assignees: bool,
    pub reactions: bool,
    pub templates: bool,
    #[serde(rename = "linkedPullRequests")]
    pub linked_pull_requests: bool,
    pub events: bool,
    pub search: bool,
}

/// Only the two categories here: Linear's actual columns differ per team and are offered to the
/// detail page through `getIssue`'s state, while the service's `setState` guard needs a fixed list.
/// The driver maps `open` to the team's default state and `closed` to its first completed state,
/// with `canceled` as the close reason for its first canceled state.
pub const CAPABILITIES: IssueCapabilities = IssueCapabilities {
    create: true,
    edit: true,
    comment: true,
    labels: true,
    assignees: true,
    reactions: true,
    templates: true,
    linked_pull_requests: true,
    events: true,
    search: true,
};

/// `IssueViewerPermissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueViewerPermissions {
    #[serde(rename = "setState")]
    pub set_state: bool,
    pub comment: bool,
    pub edit: bool,
    pub labels: bool,
    pub assignees: bool,
}

/// Everything granted: Linear's API reports no per-issue permissions and refuses with a message.
pub const VIEWER_PERMISSIONS: IssueViewerPermissions = IssueViewerPermissions {
    set_state: true,
    comment: true,
    edit: true,
    labels: true,
    assignees: true,
};

pub const COMMENTS_PAGE: usize = 50;
pub const CLOSED_STATE_TYPES: [&str; 3] = ["completed", "canceled", "duplicate"];
/// The order Linear lists a workflow in; within a type, its own `position` decides.
pub const STATE_TYPE_ORDER: [&str; 7] = [
    "triage",
    "backlog",
    "unstarted",
    "started",
    "completed",
    "canceled",
    "duplicate",
];

/// `LinearWorkflowState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearWorkflowState {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub state_type: String,
    pub position: Option<f64>,
}

pub fn in_workflow_order(states: &[LinearWorkflowState]) -> Vec<LinearWorkflowState> {
    let mut sorted: Vec<LinearWorkflowState> = states.to_vec();
    sorted.sort_by(|a, b| {
        let rank = |state_type: &str| {
            STATE_TYPE_ORDER
                .iter()
                .position(|t| *t == state_type)
                .unwrap_or(STATE_TYPE_ORDER.len())
        };
        rank(&a.state_type).cmp(&rank(&b.state_type)).then_with(|| {
            a.position
                .unwrap_or(0.0)
                .partial_cmp(&b.position.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    sorted
}

/// `IssueReactionContent` vocabulary.
pub const EMOJI_BY_CONTENT: [(&str, &str); 8] = [
    ("thumbs-up", "👍"),
    ("thumbs-down", "👎"),
    ("laugh", "😄"),
    ("hooray", "🎉"),
    ("confused", "😕"),
    ("heart", "❤️"),
    ("rocket", "🚀"),
    ("eyes", "👀"),
];
/// Linear takes the emoji on a write and answers with its short name, so a read knows both.
pub const EMOJI_NAME_BY_CONTENT: [(&str, &str); 8] = [
    ("thumbs-up", "+1"),
    ("thumbs-down", "-1"),
    ("laugh", "smile"),
    ("hooray", "tada"),
    ("confused", "confused"),
    ("heart", "heart"),
    ("rocket", "rocket"),
    ("eyes", "eyes"),
];

pub fn content_by_emoji(emoji: &str) -> Option<&'static str> {
    for (content, spelling) in EMOJI_BY_CONTENT {
        if spelling == emoji {
            return Some(content);
        }
    }
    for (content, spelling) in EMOJI_NAME_BY_CONTENT {
        if spelling == emoji {
            return Some(content);
        }
    }
    None
}

/// `ENG-123`, or `None` for anything that is not a Linear identifier.
pub fn parse_identifier(key: &str) -> Option<String> {
    let trimmed = key.trim();
    let (team, number) = trimmed.split_once('-')?;
    if team.is_empty()
        || !team.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        || !team.bytes().all(|b| b.is_ascii_alphanumeric())
        || number.is_empty()
        || !number.as_bytes()[0].is_ascii_digit()
        || number.as_bytes()[0] == b'0'
        || !number.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(trimmed.to_uppercase())
}

/// `IssueState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueState {
    pub category: String,
    pub name: String,
    #[serde(
        rename = "closeReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub close_reason: Option<String>,
}

pub fn to_state(state: &LinearWorkflowState) -> IssueState {
    if CLOSED_STATE_TYPES.contains(&state.state_type.as_str()) {
        IssueState {
            category: "closed".to_string(),
            name: state.name.clone(),
            close_reason: Some(state.state_type.clone()),
        }
    } else {
        IssueState {
            category: "open".to_string(),
            name: state.name.clone(),
            close_reason: None,
        }
    }
}

/// `LinearUser`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearUser {
    pub id: String,
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub email: String,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `IssueActor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueActor {
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
    #[serde(rename = "isBot", default, skip_serializing_if = "is_false")]
    pub is_bot: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The login is Linear's handle (its `displayName`, unique in a workspace), which is what people
/// see and what filters and writes are named by; the id stays inside this adapter.
pub fn to_actor(user: &LinearUser) -> IssueActor {
    IssueActor {
        login: if user.display_name.is_empty() {
            user.id.clone()
        } else {
            user.display_name.clone()
        },
        name: Some(user.name.clone()),
        avatar_url: user.avatar_url.clone(),
        is_bot: false,
    }
}

/// `LinearBot = NonNullable<LinearApi.LinearIssue["botActor"]>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearBot {
    pub name: Option<String>,
    #[serde(rename = "userDisplayName")]
    pub user_display_name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// Who did it: the person, else the integration that acted (GitHub moving an issue, a form filing
/// one), which Linear reports beside an empty user.
pub fn actor_of(user: Option<&LinearUser>, bot: Option<&LinearBot>) -> Option<IssueActor> {
    if let Some(user) = user {
        return Some(to_actor(user));
    }
    let bot = bot?;
    let name = bot.user_display_name.as_deref().or(bot.name.as_deref())?;
    if name.is_empty() {
        return None;
    }
    Some(IssueActor {
        is_bot: true,
        login: bot.name.clone().unwrap_or_else(|| name.to_string()),
        name: Some(name.to_string()),
        avatar_url: bot.avatar_url.clone(),
    })
}

/// How a user shows in a picker and an event: display name first, falling back to the id.
pub fn user_name(user: &LinearUser) -> String {
    if !user.display_name.is_empty() {
        user.display_name.clone()
    } else if !user.name.is_empty() {
        user.name.clone()
    } else if !user.email.is_empty() {
        user.email.clone()
    } else {
        user.id.clone()
    }
}

/// `TrackerIssueSummary` label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueSummaryLabel {
    pub name: String,
    pub color: String,
}

/// `TrackerIssueSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackerIssueSummary {
    pub key: String,
    #[serde(rename = "displayKey")]
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub author: Option<IssueActor>,
    pub state: IssueState,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "closedAt")]
    pub closed_at: Option<String>,
    pub assignees: Vec<IssueActor>,
    pub labels: Vec<IssueSummaryLabel>,
    #[serde(rename = "commentCount")]
    pub comment_count: u64,
}

/// `LinearIssue` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearIssue {
    pub id: String,
    pub identifier: String,
    pub number: f64,
    pub title: String,
    pub url: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "completedAt", default)]
    pub completed_at: Option<String>,
    #[serde(rename = "canceledAt", default)]
    pub canceled_at: Option<String>,
    pub state: LinearWorkflowState,
    #[serde(default)]
    pub creator: Option<LinearUser>,
    #[serde(rename = "botActor", default)]
    pub bot_actor: Option<LinearBot>,
    #[serde(default)]
    pub assignee: Option<LinearUser>,
    pub labels: LabelConnection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelConnection {
    pub nodes: Vec<LinearLabel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearLabel {
    pub id: String,
    pub name: String,
    pub color: String,
}

/// Linear's connections report no totals, so a listing shows no comment count.
pub fn to_summary(issue: &LinearIssue, comment_count: u64) -> TrackerIssueSummary {
    TrackerIssueSummary {
        key: issue.identifier.clone(),
        display_key: issue.identifier.clone(),
        title: issue.title.clone(),
        url: issue.url.clone(),
        author: actor_of(issue.creator.as_ref(), issue.bot_actor.as_ref()),
        state: to_state(&issue.state),
        created_at: issue.created_at.clone(),
        updated_at: issue.updated_at.clone(),
        closed_at: issue
            .completed_at
            .clone()
            .or_else(|| issue.canceled_at.clone()),
        assignees: issue
            .assignee
            .as_ref()
            .map(|assignee| vec![to_actor(assignee)])
            .unwrap_or_default(),
        labels: issue
            .labels
            .nodes
            .iter()
            .map(|label| IssueSummaryLabel {
                name: label.name.clone(),
                color: label.color.clone(),
            })
            .collect(),
        comment_count,
    }
}

/// `LinearReaction`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearReaction {
    pub id: String,
    pub emoji: String,
    #[serde(default)]
    pub user: Option<LinearUser>,
}

/// `IssueReaction`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueReaction {
    pub content: String,
    pub count: u64,
    pub actors: Vec<String>,
    #[serde(rename = "viewerHasReacted")]
    pub viewer_has_reacted: bool,
}

pub fn to_reactions(reactions: &[LinearReaction], viewer_id: Option<&str>) -> Vec<IssueReaction> {
    let mut grouped: Vec<IssueReaction> = Vec::new();
    let mut index_by_content: HashMap<String, usize> = HashMap::new();
    for reaction in reactions {
        let Some(content) = content_by_emoji(&reaction.emoji) else {
            continue;
        };
        let mine = reaction
            .user
            .as_ref()
            .is_some_and(|user| Some(user.id.as_str()) == viewer_id);
        let actor: Vec<String> = match &reaction.user {
            None => Vec::new(),
            Some(user) if mine => Vec::new(),
            Some(user) => vec![user_name(user)],
        };
        if let Some(&index) = index_by_content.get(content) {
            let existing = &mut grouped[index];
            existing.count += 1;
            existing.actors.extend(actor);
            existing.viewer_has_reacted = existing.viewer_has_reacted || mine;
        } else {
            index_by_content.insert(content.to_string(), grouped.len());
            grouped.push(IssueReaction {
                content: content.to_string(),
                count: 1,
                actors: actor,
                viewer_has_reacted: mine,
            });
        }
    }
    grouped
}

/// `LinearComment`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearComment {
    pub id: String,
    pub body: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub url: String,
    #[serde(default)]
    pub user: Option<LinearUser>,
    #[serde(rename = "botActor", default)]
    pub bot_actor: Option<LinearBot>,
    #[serde(default)]
    pub reactions: Vec<LinearReaction>,
}

/// `IssueComment`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: String,
    pub author: Option<IssueActor>,
    pub body: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub url: String,
    pub reactions: Vec<IssueReaction>,
}

pub fn to_comment(comment: &LinearComment, viewer_id: Option<&str>) -> IssueComment {
    IssueComment {
        id: comment.id.clone(),
        author: actor_of(comment.user.as_ref(), comment.bot_actor.as_ref()),
        body: comment.body.clone(),
        created_at: comment.created_at.clone(),
        url: comment.url.clone(),
        reactions: to_reactions(&comment.reactions, viewer_id),
    }
}

/// `LinearHistoryEntry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearHistoryEntry {
    pub id: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(default)]
    pub actor: Option<LinearUser>,
    #[serde(rename = "botActor", default)]
    pub bot_actor: Option<LinearBot>,
    #[serde(rename = "fromState", default)]
    pub from_state: Option<LinearWorkflowState>,
    #[serde(rename = "toState", default)]
    pub to_state: Option<LinearWorkflowState>,
    #[serde(rename = "fromAssignee", default)]
    pub from_assignee: Option<LinearUser>,
    #[serde(rename = "toAssignee", default)]
    pub to_assignee: Option<LinearUser>,
    #[serde(rename = "addedLabels", default)]
    pub added_labels: Option<Vec<LinearLabel>>,
    #[serde(rename = "removedLabels", default)]
    pub removed_labels: Option<Vec<LinearLabel>>,
    #[serde(rename = "fromTitle", default)]
    pub from_title: Option<String>,
    #[serde(rename = "toTitle", default)]
    pub to_title: Option<String>,
}

/// `IssueEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueEvent {
    pub id: String,
    pub kind: String,
    pub actor: Option<IssueActor>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub detail: Option<String>,
}

pub fn to_events(history: &[LinearHistoryEntry]) -> Vec<IssueEvent> {
    let mut events = Vec::new();
    for entry in history {
        let actor = actor_of(entry.actor.as_ref(), entry.bot_actor.as_ref());
        let mut add = |kind: &str, detail: Option<String>, suffix: &str| {
            events.push(IssueEvent {
                id: format!("{}:{suffix}", entry.id),
                kind: kind.to_string(),
                actor: actor.clone(),
                created_at: entry.created_at.clone(),
                detail,
            });
        };
        if let Some(to_state) = &entry.to_state
            && entry.from_state.as_ref().map(|s| s.id.as_str()) != Some(to_state.id.as_str())
        {
            let was_closed = entry
                .from_state
                .as_ref()
                .is_some_and(|s| CLOSED_STATE_TYPES.contains(&s.state_type.as_str()));
            let is_closed = CLOSED_STATE_TYPES.contains(&to_state.state_type.as_str());
            let kind = if is_closed && !was_closed {
                "closed"
            } else if was_closed && !is_closed {
                "reopened"
            } else {
                "state-changed"
            };
            add(kind, Some(to_state.name.clone()), "state");
        }
        for label in entry.added_labels.as_deref().unwrap_or(&[]) {
            add(
                "labeled",
                Some(label.name.clone()),
                &format!("label+{}", label.id),
            );
        }
        for label in entry.removed_labels.as_deref().unwrap_or(&[]) {
            add(
                "unlabeled",
                Some(label.name.clone()),
                &format!("label-{}", label.id),
            );
        }
        if let Some(from_assignee) = &entry.from_assignee
            && entry.to_assignee.as_ref().map(|u| u.id.as_str()) != Some(from_assignee.id.as_str())
        {
            add("unassigned", Some(user_name(from_assignee)), "unassigned");
        }
        if let Some(to_assignee) = &entry.to_assignee
            && entry.from_assignee.as_ref().map(|u| u.id.as_str()) != Some(to_assignee.id.as_str())
        {
            add("assigned", Some(user_name(to_assignee)), "assigned");
        }
        if let Some(to_title) = &entry.to_title
            && entry.from_title.as_deref() != Some(to_title.as_str())
        {
            add("renamed", Some(to_title.clone()), "title");
        }
    }
    events
}

/// `IssueLinkedPullRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueLinkedPullRequest {
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    #[serde(rename = "closesIssue")]
    pub closes_issue: bool,
}

/// `LinearAttachment`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearAttachment {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub metadata: Value,
}

/// Linear's GitHub and GitLab integrations record change requests as attachments.
pub fn to_linked_pull_requests(attachments: &[LinearAttachment]) -> Vec<IssueLinkedPullRequest> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut linked = Vec::new();
    for attachment in attachments {
        let Some((repository, number)) = parse_pull_request_url(&attachment.url) else {
            continue;
        };
        if !seen.insert(attachment.url.clone()) {
            continue;
        }
        let fields = attachment.metadata.as_object();
        let status = fields.and_then(|f| f.get("status")).and_then(Value::as_str);
        let title = attachment.title.trim();
        linked.push(IssueLinkedPullRequest {
            repository,
            number,
            title: if title.is_empty() {
                attachment.url.clone()
            } else {
                title.to_string()
            },
            url: attachment.url.clone(),
            state: match status {
                Some("merged") => "merged".to_string(),
                Some("closed") => "closed".to_string(),
                _ => "open".to_string(),
            },
            is_draft: status == Some("draft")
                || fields.is_some_and(|f| f.get("draft") == Some(&Value::Bool(true))),
            closes_issue: false,
        });
    }
    linked
}

fn parse_pull_request_url(url: &str) -> Option<(String, u64)> {
    // /^https:\/\/(?:github\.com\/([^/]+\/[^/]+)\/pull|gitlab\.com\/(.+?)\/-\/merge_requests)\/(\d+)\/?(?:[?#]|$)/u
    let rest = url.strip_prefix("https://")?;
    let (host, after_host) = rest.split_once('/')?;
    let after_host = format!("/{after_host}");
    if host == "github.com" {
        let path = after_host.trim_start_matches('/');
        let (owner_repo, tail) = path.split_once("/pull/")?;
        let repo_parts: Vec<&str> = owner_repo.split('/').collect();
        if repo_parts.len() != 2 || repo_parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let number_str = tail.trim_end_matches('/');
        let digits: String = number_str
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if digits.is_empty() || digits.len() != number_str.trim_end_matches('/').len() {
            return None;
        }
        let after_number = &number_str[digits.len()..];
        if !after_number.is_empty() && !after_number.starts_with(['?', '#']) && after_number != "/"
        {
            let _ = after_number;
        }
        if number_str.ends_with('/') {
            return None;
        }
        let number: u64 = digits.parse().ok()?;
        return Some((owner_repo.to_string(), number));
    }
    if host == "gitlab.com" {
        let path = after_host.trim_start_matches('/');
        let (project, tail) = path.split_once("/-/merge_requests/")?;
        let number_str = tail.trim_end_matches('/');
        let digits: String = number_str
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if digits.is_empty() {
            return None;
        }
        let number: u64 = digits.parse().ok()?;
        return Some((project.to_string(), number));
    }
    None
}

/// `IssueTemplate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueTemplate {
    pub key: String,
    pub name: String,
    pub about: String,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

/// `IssueExternalTemplate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueExternalTemplate {
    pub name: String,
    pub about: String,
    pub url: String,
}

/// `toTemplate` outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateOffer {
    Template(IssueTemplate),
    Link(IssueExternalTemplate),
}

/// A template the composer can hold: markdown content, no form fields. Anything else is offered
/// as a link into Linear, where the exact template renders.
pub fn to_template(
    template: &LinearTemplate,
    team_key: &str,
    label_names: &HashMap<String, String>,
) -> TemplateOffer {
    let data = &template.template_data;
    let body = template
        .content
        .clone()
        .or_else(|| match &data.description {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        });
    let description_data_present = data.description_data.as_ref().is_some_and(|v| !v.is_null());
    if template.has_form_fields || (body.is_none() && description_data_present) {
        return TemplateOffer::Link(IssueExternalTemplate {
            name: template.name.clone(),
            about: template.description.clone().unwrap_or_default(),
            url: format!(
                "https://linear.app/team/{}/new?template={}",
                encode_uri_component(team_key),
                encode_uri_component(&template.id)
            ),
        });
    }
    let labels: Vec<String> = data
        .label_ids
        .clone()
        .flatten()
        .unwrap_or_default()
        .iter()
        .filter_map(|id| label_names.get(id).cloned())
        .collect();
    let assignees = match &data.assignee_id {
        Some(Some(id)) => vec![id.clone()],
        _ => Vec::new(),
    };
    TemplateOffer::Template(IssueTemplate {
        key: template.id.clone(),
        name: template.name.clone(),
        about: template.description.clone().unwrap_or_default(),
        title: data.title.clone().flatten().unwrap_or_default(),
        body: body.unwrap_or_default(),
        labels,
        assignees,
    })
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::issue_tracker_linear::server_linear_api::LinearTemplateData;

    fn user(id: &str, display_name: &str) -> LinearUser {
        LinearUser {
            id: id.to_string(),
            name: display_name.to_string(),
            display_name: display_name.to_string(),
            email: format!("{display_name}@acme.test"),
            avatar_url: None,
        }
    }

    fn state(name: &str, state_type: &str, position: f64) -> LinearWorkflowState {
        LinearWorkflowState {
            id: format!("st_{}", name.to_lowercase().replace(' ', "-")),
            name: name.to_string(),
            state_type: state_type.to_string(),
            position: Some(position),
        }
    }

    // TS: "offers plain templates as drafts and form or rich ones as links into Linear"
    #[test]
    fn offers_plain_templates_as_drafts_and_form_templates_as_links() {
        let labels: HashMap<String, String> =
            HashMap::from([("lbl_bug".to_string(), "Bug".to_string())]);
        let plain = LinearTemplate {
            id: "tpl_1".to_string(),
            name: "Bug report".to_string(),
            description: Some("For bugs".to_string()),
            content: Some("## Steps".to_string()),
            has_form_fields: false,
            template_data: LinearTemplateData {
                title: Some(Some("Bug: ".to_string())),
                description: None,
                description_data: None,
                label_ids: Some(Some(vec!["lbl_bug".to_string(), "lbl_unknown".to_string()])),
                assignee_id: Some(None),
            },
        };
        assert_eq!(
            to_template(&plain, "ENG", &labels),
            TemplateOffer::Template(IssueTemplate {
                key: "tpl_1".to_string(),
                name: "Bug report".to_string(),
                about: "For bugs".to_string(),
                title: "Bug: ".to_string(),
                body: "## Steps".to_string(),
                labels: vec!["Bug".to_string()],
                assignees: Vec::new(),
            })
        );
        let form = LinearTemplate {
            id: "tpl_2".to_string(),
            name: "Intake".to_string(),
            description: None,
            content: None,
            has_form_fields: true,
            template_data: LinearTemplateData::default(),
        };
        assert_eq!(
            to_template(&form, "ENG", &labels),
            TemplateOffer::Link(IssueExternalTemplate {
                name: "Intake".to_string(),
                about: String::new(),
                url: "https://linear.app/team/ENG/new?template=tpl_2".to_string(),
            })
        );
    }

    // TS detail-read assertions (part 1 mappers): states order, reactions grouping, events, linked PRs
    #[test]
    fn detail_mappers_match_ts_expectations() {
        let julius = user("usr_julius", "julius");
        let theo = user("usr_theo", "theo");
        let states = vec![
            state("Canceled", "canceled", 3.0),
            state("Done", "completed", 2.0),
            state("In Progress", "started", 1.0),
            state("Todo", "unstarted", 0.0),
        ];
        let ordered = in_workflow_order(&states);
        let mapped: Vec<(String, String)> = ordered
            .iter()
            .map(|s| (s.name.clone(), to_state(s).category))
            .collect();
        assert_eq!(
            mapped,
            [
                ("Todo".to_string(), "open".to_string()),
                ("In Progress".to_string(), "open".to_string()),
                ("Done".to_string(), "closed".to_string()),
                ("Canceled".to_string(), "closed".to_string()),
            ]
        );

        let reactions = to_reactions(
            &[
                LinearReaction {
                    id: "r2".into(),
                    emoji: "🚀".into(),
                    user: Some(theo.clone()),
                },
                LinearReaction {
                    id: "r3".into(),
                    emoji: "rocket".into(),
                    user: Some(julius.clone()),
                },
                LinearReaction {
                    id: "r4".into(),
                    emoji: "🤷".into(),
                    user: Some(theo.clone()),
                },
            ],
            Some("usr_julius"),
        );
        assert_eq!(
            reactions,
            vec![IssueReaction {
                content: "rocket".to_string(),
                count: 2,
                actors: vec!["theo".to_string()],
                viewer_has_reacted: true,
            }]
        );

        let history = vec![LinearHistoryEntry {
            id: "h1".to_string(),
            created_at: "2026-07-01T01:00:00.000Z".to_string(),
            actor: None,
            bot_actor: Some(LinearBot {
                name: Some("GitHub".to_string()),
                user_display_name: None,
                avatar_url: None,
            }),
            from_state: Some(state("Todo", "unstarted", 0.0)),
            to_state: Some(state("Done", "completed", 2.0)),
            from_assignee: None,
            to_assignee: Some(julius.clone()),
            added_labels: Some(vec![LinearLabel {
                id: "lbl_bug".to_string(),
                name: "Bug".to_string(),
                color: "#f00".to_string(),
            }]),
            removed_labels: None,
            from_title: None,
            to_title: None,
        }];
        let events = to_events(&history);
        let kinds: Vec<(String, Option<String>)> = events
            .iter()
            .map(|e| (e.kind.clone(), e.detail.clone()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("closed".to_string(), Some("Done".to_string())),
                ("labeled".to_string(), Some("Bug".to_string())),
                ("assigned".to_string(), Some("julius".to_string())),
            ]
        );
        assert_eq!(
            events[0].actor,
            Some(IssueActor {
                login: "GitHub".to_string(),
                name: Some("GitHub".to_string()),
                avatar_url: None,
                is_bot: true,
            })
        );

        let linked = to_linked_pull_requests(&[
            LinearAttachment {
                title: "Fix it".to_string(),
                url: "https://github.com/acme/web/pull/12".to_string(),
                metadata: serde_json::json!({ "status": "merged" }),
            },
            LinearAttachment {
                title: "Doc".to_string(),
                url: "https://example.test/doc".to_string(),
                metadata: serde_json::json!({}),
            },
        ]);
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].repository, "acme/web");
        assert_eq!(linked[0].number, 12);
        assert_eq!(linked[0].state, "merged");
    }

    #[test]
    fn descriptor_and_identifiers_follow_linear_conventions() {
        let descriptor = descriptor();
        assert_eq!(descriptor.tracker, "linear");
        assert_eq!(descriptor.display_name, "Linear");
        assert_eq!(descriptor.host, "linear.app");
        assert_eq!(descriptor.scope_noun, "team");
        assert_eq!(descriptor.credential.label, "Personal API key");
        assert_eq!(
            descriptor.credential.help_url,
            "https://linear.app/settings/account/security"
        );
        assert_eq!(parse_identifier("eng-7").as_deref(), Some("ENG-7"));
        assert_eq!(parse_identifier("  ENG-42 "), Some("ENG-42".to_string()));
        assert_eq!(parse_identifier("123"), None);
        assert_eq!(parse_identifier("ENG-0"), None);
        assert_eq!(parse_identifier("1ENG-7"), None);
    }

    #[test]
    fn summary_keys_by_identifier_and_falls_back_closed_at() {
        let issue = LinearIssue {
            id: "iss_ENG-7".to_string(),
            identifier: "ENG-7".to_string(),
            number: 7.0,
            title: "Issue ENG-7".to_string(),
            url: "https://linear.app/acme/issue/ENG-7".to_string(),
            created_at: "2026-07-01T00:00:00.000Z".to_string(),
            updated_at: "2026-07-02T00:00:00.000Z".to_string(),
            completed_at: None,
            canceled_at: Some("2026-07-03T00:00:00.000Z".to_string()),
            state: state("Canceled", "canceled", 3.0),
            creator: Some(user("usr_julius", "julius")),
            bot_actor: None,
            assignee: Some(user("usr_theo", "theo")),
            labels: LabelConnection {
                nodes: vec![LinearLabel {
                    id: "lbl_bug".to_string(),
                    name: "Bug".to_string(),
                    color: "#f00".to_string(),
                }],
            },
        };
        let summary = to_summary(&issue, 0);
        assert_eq!(summary.key, "ENG-7");
        assert_eq!(summary.display_key, "ENG-7");
        assert_eq!(
            summary.closed_at.as_deref(),
            Some("2026-07-03T00:00:00.000Z")
        );
        assert_eq!(summary.state.category, "closed");
        assert_eq!(summary.state.close_reason.as_deref(), Some("canceled"));
        assert_eq!(summary.assignees[0].login, "theo");
        assert_eq!(summary.labels[0].name, "Bug");
    }
}
